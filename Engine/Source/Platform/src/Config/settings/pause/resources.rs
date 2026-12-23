use std::{ops::Range, sync::OnceLock};

pub(super) const PREFIX_LEN: usize = 4096;

pub(super) struct Resource {
    prefix: &'static str,
    original: &'static str,
    pub size: usize,
    edit: fn(&[u8]) -> Vec<u8>,
    pub patched: OnceLock<Vec<u8>>,
}

impl Resource {
    pub fn matches(&self, prefix: blake3::Hash) -> bool {
        prefix.to_hex().as_str() == self.prefix
    }

    pub fn patch(&self, original: &[u8]) -> Option<Vec<u8>> {
        (blake3::hash(original).to_hex().as_str() == self.original).then(|| (self.edit)(original))
    }
}

pub(super) static RESOURCES: [Resource; 2] = [
    Resource {
        prefix: "60a78c146b9d12f379a708de591e7bb83165c218541c32ced23c6c14438ceebd",
        original: "59c81740e002a54dceca862864511dc964e4be007b849cf9b01739eec336feb5",
        size: 106_766,
        edit: screen,
        patched: OnceLock::new(),
    },
    Resource {
        prefix: "0f78236c8ecf2d1c0c363416a0a29638e1fdd687cbba7749a5dd0f3f897875f0",
        original: "22339b366acc34cad6db56ebf0ce7b7a7be8a9aa7a6ee0f015c8555ae278a0d4",
        size: 10_614,
        edit: flow,
        patched: OnceLock::new(),
    },
];

fn clone_object(
    source: &[u8],
    span: Range<usize>,
    edits: &[(Range<usize>, &str, bool)],
) -> Vec<u8> {
    let mut result = Vec::new();
    let mut cursor = span.start;
    for (range, value, nul_terminated) in edits {
        result.extend_from_slice(&source[cursor..range.start]);
        if *nul_terminated {
            result.extend_from_slice(&((value.len() + 1) as u32).to_le_bytes());
            result.extend_from_slice(value.as_bytes());
            result.push(0);
        } else {
            result.extend_from_slice(&(value.len() as u16).to_le_bytes());
            result.extend_from_slice(value.as_bytes());
        }
        cursor = range.end;
    }
    result.extend_from_slice(&source[cursor..span.end]);
    result
}

pub(super) struct Row {
    pub link: &'static str,
    pub prefab: &'static str,
    pub label: &'static str,
    pub state: &'static str,
    pub event: &'static str,
}

pub(super) const ROWS: [Row; 2] = [
    Row {
        link: "to_larp_settings",
        prefab: "PREFAB_List_Item_LarpSettings",
        label: "LARP_PAUSE_SETTINGS",
        state: "larp_settings_event",
        event: "LARP_OPEN_SETTINGS",
    },
    Row {
        link: "to_leila_quit",
        prefab: "PREFAB_List_Item_LeilaQuit",
        label: "LEILA_PAUSE_QUIT",
        state: "leila_quit_event",
        event: "LEILA_QUIT_GAME",
    },
];

fn screen(source: &[u8]) -> Vec<u8> {
    let rows: Vec<u8> = ROWS
        .iter()
        .flat_map(|row| {
            clone_object(
                source,
                42_533..49_476,
                &[
                    (43_104..43_120, row.link, true),
                    (44_918..44_948, row.prefab, true),
                    (46_404..46_423, "index_game", true),
                    (46_897..46_922, "index_game_focus", true),
                    (48_906..48_922, row.label, true),
                ],
            )
        })
        .collect();
    let (before, after) = source.split_at(49_476);
    [before, &rows, after].concat()
}

fn flow(source: &[u8]) -> Vec<u8> {
    let mut links = Vec::new();
    let mut states = Vec::new();
    for row in &ROWS {
        links.extend(clone_object(
            source,
            3_909..3_983,
            &[
                (3_919..3_932, row.link, false),
                (3_958..3_975, row.state, true),
            ],
        ));
        states.extend(clone_object(
            source,
            8_026..8_187,
            &[
                (8_044..8_063, row.state, true),
                (8_111..8_125, row.event, true),
            ],
        ));
        states.extend(clone_object(source, 5_436..5_540, &[(5_454..5_460, "next", false)]));
        states.extend([0xff; 4]);
    }
    [
        &source[..3_983],
        &links,
        &source[3_983..10_323],
        &states,
        &source[10_323..],
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(size: usize, fields: &[(Range<usize>, bool)]) -> Vec<u8> {
        let mut state = 0x1234_5678u32;
        let mut bytes: Vec<u8> = (0..size)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        for (span, nul_terminated) in fields {
            let field = &mut bytes[span.clone()];
            field.fill(b'x');
            if *nul_terminated {
                let len = (field.len() - 4) as u32;
                field[..4].copy_from_slice(&len.to_le_bytes());
                *field.last_mut().unwrap() = 0;
            } else {
                let len = (field.len() - 2) as u16;
                field[..2].copy_from_slice(&len.to_le_bytes());
            }
        }
        bytes
    }

    fn screen_fixture() -> Vec<u8> {
        fixture(
            106_766,
            &[
                (43_104..43_120, true),
                (44_918..44_948, true),
                (46_404..46_423, true),
                (46_897..46_922, true),
                (48_906..48_922, true),
            ],
        )
    }

    fn flow_fixture() -> Vec<u8> {
        fixture(
            10_614,
            &[
                (3_919..3_932, false),
                (3_958..3_975, true),
                (8_044..8_063, true),
                (8_111..8_125, true),
                (5_454..5_460, false),
            ],
        )
    }

    fn count(haystack: &[u8], needle: &[u8]) -> usize {
        haystack.windows(needle.len()).filter(|w| *w == needle).count()
    }

    #[test]
    fn screen_clones_two_rows_and_preserves_surrounding_bytes() {
        let source = screen_fixture();
        let expected = [
            &source[..49_476],
            &source[42_533..43_104],
            b"\x11\0\0\0to_larp_settings\0",
            &source[43_120..44_918],
            b"\x1e\0\0\0PREFAB_List_Item_LarpSettings\0",
            &source[44_948..46_404],
            b"\x0b\0\0\0index_game\0",
            &source[46_423..46_897],
            b"\x11\0\0\0index_game_focus\0",
            &source[46_922..48_906],
            b"\x14\0\0\0LARP_PAUSE_SETTINGS\0",
            &source[48_922..49_476],
            &source[42_533..43_104],
            b"\x0e\0\0\0to_leila_quit\0",
            &source[43_120..44_918],
            b"\x1b\0\0\0PREFAB_List_Item_LeilaQuit\0",
            &source[44_948..46_404],
            b"\x0b\0\0\0index_game\0",
            &source[46_423..46_897],
            b"\x11\0\0\0index_game_focus\0",
            &source[46_922..48_906],
            b"\x11\0\0\0LEILA_PAUSE_QUIT\0",
            &source[48_922..49_476],
            &source[49_476..],
        ]
        .concat();
        assert_eq!(screen(&source).as_slice(), expected.as_slice());
    }

    #[test]
    fn flow_inserts_links_and_events_and_preserves_surrounding_bytes() {
        let source = flow_fixture();
        let expected = [
            &source[..3_983],
            &source[3_909..3_919],
            b"\x10\0to_larp_settings",
            &source[3_932..3_958],
            b"\x14\0\0\0larp_settings_event\0",
            &source[3_975..3_983],
            &source[3_909..3_919],
            b"\x0d\0to_leila_quit",
            &source[3_932..3_958],
            b"\x11\0\0\0leila_quit_event\0",
            &source[3_975..3_983],
            &source[3_983..10_323],
            &source[8_026..8_044],
            b"\x14\0\0\0larp_settings_event\0",
            &source[8_063..8_111],
            b"\x13\0\0\0LARP_OPEN_SETTINGS\0",
            &source[8_125..8_187],
            &source[5_436..5_454],
            b"\x04\0next",
            &source[5_460..5_540],
            &[0xff; 4],
            &source[8_026..8_044],
            b"\x11\0\0\0leila_quit_event\0",
            &source[8_063..8_111],
            b"\x10\0\0\0LEILA_QUIT_GAME\0",
            &source[8_125..8_187],
            &source[5_436..5_454],
            b"\x04\0next",
            &source[5_460..5_540],
            &[0xff; 4],
            &source[10_323..],
        ]
        .concat();
        assert_eq!(flow(&source).as_slice(), expected.as_slice());
    }

    #[test]
    fn every_row_has_one_link_state_and_event() {
        let screen = screen(&screen_fixture());
        let flow = flow(&flow_fixture());
        let (mut link_at, mut state_at) = (0, 0);
        for row in &ROWS {
            let nul = |s: &str| [&((s.len() + 1) as u32).to_le_bytes()[..], s.as_bytes(), b"\0"].concat();
            let short = [&(row.link.len() as u16).to_le_bytes()[..], row.link.as_bytes()].concat();
            assert_eq!(count(&screen, &nul(row.link)), 1, "{}", row.link);
            assert_eq!(count(&screen, &nul(row.prefab)), 1, "{}", row.prefab);
            assert_eq!(count(&screen, &nul(row.label)), 1, "{}", row.label);
            assert_eq!(count(&flow, &short), 1, "{}", row.link);
            assert_eq!(count(&flow, &nul(row.state)), 2, "{}", row.state);
            assert_eq!(count(&flow, &nul(row.event)), 1, "{}", row.event);
            let link = flow.windows(short.len()).position(|w| w == short).unwrap();
            let state = flow.windows(row.event.len()).rposition(|w| w == row.event.as_bytes()).unwrap();
            assert!(link > link_at && state > state_at, "{} out of order", row.link);
            (link_at, state_at) = (link, state);
        }
    }

    #[test]
    fn patching_twice_is_refused() {
        for (source, edit) in [(screen_fixture(), screen as fn(&[u8]) -> Vec<u8>), (flow_fixture(), flow)] {
            let resource = Resource {
                prefix: Box::leak(blake3::hash(&source[..PREFIX_LEN]).to_hex().to_string().into_boxed_str()),
                original: Box::leak(blake3::hash(&source).to_hex().to_string().into_boxed_str()),
                size: source.len(),
                edit,
                patched: OnceLock::new(),
            };
            let patched = resource.patch(&source).expect("the original is patched");
            assert_eq!(resource.patch(&patched), None);
        }
    }

    #[test]
    fn matching_prefix_does_not_bypass_the_full_hash() {
        let mut source = fixture(10_614, &[]);
        let prefix = blake3::hash(&source[..PREFIX_LEN]);
        let resource = Resource {
            prefix: Box::leak(prefix.to_hex().to_string().into_boxed_str()),
            original: Box::leak(blake3::hash(&source).to_hex().to_string().into_boxed_str()),
            size: source.len(),
            edit: |_| vec![1],
            patched: OnceLock::new(),
        };
        assert!(resource.matches(prefix));
        assert_eq!(resource.patch(&source), Some(vec![1]));

        *source.last_mut().unwrap() ^= 1;
        assert_eq!(source.len(), resource.size);
        assert!(resource.matches(blake3::hash(&source[..PREFIX_LEN])));
        assert_eq!(resource.patch(&source), None);
    }
}
