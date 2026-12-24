use super::*;
use leila_shader::emit::promote;

pub(super) fn directory() -> &'static str {
    if promote::gi_raw_enabled() { "gi-raw-v1" } else { "gi-v1" }
}

pub(super) const TEMPORAL: ReplacementHash = ReplacementHash(0x34fb_51b8_a031_2e82);

pub(super) const STEADY: &str = "gi-steady";

pub(super) fn steady() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| env_on("LEILA_GI_STEADY"))
}

pub(super) fn steady_folders(on: bool) -> &'static [&'static str] {
    if on { &[STEADY, "gi-steady/gi-v1", "gi-steady/gi-raw-v1"] } else { &[] }
}

pub(crate) const WORD: u32 = 0x170;
const FIRST: u8 = 176;

pub(crate) fn register(slot: u8) -> bool {
    (FIRST..224).contains(&slot)
}

pub(super) fn enabled() -> bool {
    promote::gi_raw_enabled() || std::env::var_os("LEILA_PROMOTE_GI").is_some_and(|v| v == "1")
}

struct Layout {
    views: &'static [(u32, u32, bool)],
    words: &'static [(u32, u32)],
}

fn layout(hash: &str) -> Option<Layout> {
    Some(match hash {
        "2dc364df5d3278b8" => Layout {
            views: &[
                (5, 32, false),
                (4, 2752, false),
                (4, 1792, false),
                (5, 480, true),
                (5, 448, true),
                (4, 3008, false),
                (5, 160, false),
                (4, 1856, false),
                (4, 1536, false),
                (4, 1664, false),
                (4, 3424, false),
                (4, 3200, false),
                (4, 2944, false),
                (4, 1472, false),
                (5, 352, true),
                (5, 256, false),
                (5, 384, true),
                (4, 2528, false),
                (5, 320, false),
                (5, 416, true),
                (5, 0, false),
                (5, 512, true),
            ],
            words: &[
                (5, 576),
                (4, 3936),
                (5, 96),
                (5, 544),
                (4, 992),
                (4, 896),
                (4, 1120),
                (4, 1056),
                (4, 736),
            ],
        },
        "34fb51b8a0312e82" => Layout {
            views: &[
                (4, 2752, false),
                (4, 1792, false),
                (5, 736, true),
                (5, 640, true),
                (5, 704, true),
                (5, 672, true),
                (5, 512, true),
                (5, 576, true),
                (5, 64, false),
                (5, 192, false),
                (5, 480, false),
                (4, 1856, false),
                (4, 2080, false),
                (5, 32, false),
                (5, 448, false),
                (5, 128, false),
                (5, 288, false),
                (5, 224, false),
                (5, 256, false),
                (5, 544, true),
                (4, 2560, false),
                (5, 352, false),
                (5, 160, false),
                (5, 608, true),
                (5, 800, true),
                (5, 768, true),
                (5, 96, false),
                (5, 416, false),
                (5, 384, false),
                (5, 320, false),
                (5, 832, true),
            ],
            words: &[
                (5, 896),
                (5, 0),
                (4, 3936),
                (4, 736),
                (5, 864),
                (4, 1216),
                (4, 3840),
            ],
        },
        "940c2635dc1312f4" => Layout {
            views: &[
                (5, 32, false),
                (4, 2752, false),
                (4, 1792, false),
                (5, 480, true),
                (5, 448, true),
                (4, 3008, false),
                (4, 1856, false),
                (4, 2240, false),
                (4, 2496, false),
                (4, 3616, false),
                (4, 3040, false),
                (5, 160, false),
                (4, 1664, false),
                (4, 3424, false),
                (4, 1536, false),
                (4, 3200, false),
                (5, 128, false),
                (4, 2944, false),
                (4, 1472, false),
                (5, 352, true),
                (5, 256, false),
                (5, 384, true),
                (4, 2528, false),
                (5, 320, false),
                (5, 416, true),
                (5, 0, false),
                (5, 512, true),
            ],
            words: &[
                (5, 96),
                (5, 576),
                (4, 3936),
                (5, 544),
                (4, 896),
                (4, 992),
                (4, 1632),
                (4, 1120),
                (4, 1056),
                (4, 736),
            ],
        },
        "f0c91b4d2578f5bf" => Layout {
            views: &[
                (4, 3520, false),
                (4, 1664, false),
                (5, 64, true),
                (5, 192, true),
                (5, 224, true),
                (5, 128, true),
                (4, 2336, false),
                (4, 3488, false),
                (4, 1952, false),
                (4, 3968, false),
                (4, 4672, false),
                (4, 3008, false),
                (4, 1728, false),
                (4, 4000, false),
                (4, 5056, false),
                (4, 5248, false),
                (4, 2656, false),
                (4, 416, false),
                (4, 1472, false),
                (5, 32, true),
                (4, 4064, false),
                (5, 96, true),
                (5, 160, true),
            ],
            words: &[
                (4, 5664),
                (5, 0),
                (4, 704),
                (4, 768),
                (4, 5504),
                (4, 5696),
                (5, 256),
                (4, 5568),
                (4, 992),
                (4, 1344),
                (4, 64),
                (4, 480),
            ],
        },
        _ => return None,
    })
}

fn table(host: &HostShader, index: u32) -> Option<u8> {
    host.user_data.iter().find(|u| {
        u.index == index && u.root == RootType::Table && u.dword == 0
    }).map(|u| u.slot)
}

pub(crate) fn location(hash: &str, host: &HostShader, reg: u8) -> Option<(u8, u32)> {
    let &(index, bytes, _) = layout(hash)?.views.get(usize::from(reg.checked_sub(FIRST)?))?;
    Some((table(host, index)?, bytes / 4))
}

pub(super) fn select<'a>(
    hash: &str,
    base: &'a File,
    host: &HostShader,
    used: &[leila_shader::UsedResource],
) -> Option<(&'a File, HostShader)> {
    let file = base.gi.as_deref()?;
    let layout = layout(hash)?;
    if leila_shader::emit::view_heap_limit() != 999_999 || host.user_data_dwords() != 8 || !host.root_srvs.contains(&SLOT_TABLES)
        || !host.root_uavs.is_empty() || host.root_srvs.iter().copied().any(register)
        || file.rays || file.native_16bit || file.heap || !file.views.is_empty()
        || file.bindings.iter().any(|b| b.kind == 4 && b.space == ROOT_CBV_SPACE
            && (b.lower..=b.upper).contains(&u32::from(SLOT_TABLES)))
    {
        return None;
    }
    let named = |index, bytes| {
        let slot = table(host, index)?;
        used.iter().any(|u| u.root == RootType::Table && u.slot == slot
            && u.table_offset_dwords == bytes / 4 && u.kind != ResourceType::Sampler).then_some(slot)
    };
    let mut with = host.clone();
    for (k, &(index, bytes, uav)) in layout.views.iter().enumerate() {
        named(index, bytes)?;
        let reg = FIRST + k as u8;
        let kind = if uav { 6 } else { 3 };
        if !file.bindings.iter().any(|b| b.kind == kind && b.space == ROOT_CBV_SPACE
            && b.lower == u32::from(reg) && b.upper == b.lower)
        {
            return None;
        }
        if uav {
            with.root_uavs.push(reg);
        } else {
            with.root_srvs.push(reg);
        }
    }
    let raw = promote::gi_raw_enabled();
    if raw && leila_shader::emit::heap_view_slot() != 606_783 {
        return None;
    }
    for (k, &(index, bytes)) in layout.words.iter().enumerate() {
        let root = if raw {
            let (reg, root) = promote::gi_raw_binding(k)?;
            if with.root_srvs.contains(&reg) || !file.bindings.iter().any(|b| {
                b.kind == 4 && !b.structure && b.space == ROOT_CBV_SPACE
                    && b.lower == u32::from(reg) && b.upper == b.lower
            }) {
                return None;
            }
            with.root_srvs.push(reg);
            root
        } else {
            RootType::Other(WORD)
        };
        with.user_data.push(UserData {
            index: 8 + k as u32,
            slot: named(index, bytes)?,
            root,
            dword: bytes / 4,
        });
    }
    if leila_shader::emit::root_srv::dwords(&with) > 64
        || file.bindings.iter().any(|b| b.upper != b.lower || !declared(&with, b, b.lower))
    {
        return None;
    }
    Some((file, with))
}
