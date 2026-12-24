struct Site {
    at: usize,
    old: &'static str,
    new: &'static str,
}

const SITES: [Site; 6] = [
    Site {
        at: 0x158_1320,
        old: "488b1511525c09488d0c49448b4704488b4cca084b8d14800fb74cd110",
        new: "448b47046bc0430fb70d02525c0981f9b50000007605b9b50000006690",
    },
    Site { at: 0x158_13dd, old: "488b44d008428b0480", new: "4489c0660f1f440000" },
    Site {
        at: 0x237_0f00,
        old: "8b11488b052f567d08448b4104488d14524f8d0480488b54d0088b41084e8b4cc208420fb74cc210ffc831d2f7f1418b0491488d048048c1e004480305e7557d08c3",
        new: "8b41080fb70d26567d0881f9b50000007605b9b50000006bd14301d083e84331d2f7f189d0488d048048c1e004480305f4557d08c3cccccccccccccccccccccccccc",
    },
    Site {
        at: 0x5ea_b53a,
        old: "448b050fb0c904488b44d008428b0480",
        new: "8b0510b0c904662e0f1f840000000000",
    },
    Site { at: 0x237_1eec, old: "488b44d0088b0488", new: "89c8660f1f440000" },
    Site { at: 0x237_1f50, old: "488b44d0088b0c88", new: "89c9660f1f440000" },
];

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex")).collect()
}

pub(crate) fn matches(base: usize, size: usize, at: usize, want: &[u8]) -> bool {
    if at.checked_add(want.len()).is_none_or(|end| end > size) {
        return false;
    }
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, want.len()) == want }
}

pub fn install(hash: &str, base: usize, size: usize) {
    let Ok(mode) = std::env::var("LEILA_WEATHER") else { return };
    match mode.trim().to_ascii_lowercase().as_str() {
        "" | "off" | "0" => tracing::info!("title patch: weather fix left out (LEILA_WEATHER=off)"),
        "classic" | "1" | "on" => tracing::info!("title patch: {}", classic(base, size)),
        "chapters" => {
            tracing::info!("title patch: {}", classic(base, size));
            match crate::weather_chapters::install(base, size) {
                Ok(done) => tracing::info!("title patch: {done}"),
                Err(why) => tracing::warn!("title patch: LEILA_WEATHER=chapters left out ({why}); Classic alone"),
            }
        }
        "seasons" if hash != leila_game::SERIES_MASTER_HASH => {
            tracing::info!("title patch: LEILA_WEATHER=seasons left out (made for 1.0.2.1 only)");
        }
        "seasons" => match crate::weather_seasons::install(base, size) {
            Ok(done) => tracing::info!("title patch: {done}"),
            Err(why) => tracing::warn!("title patch: LEILA_WEATHER=seasons: {why}"),
        },
        other => tracing::warn!("title patch: LEILA_WEATHER={other} is not known (off, classic, chapters, seasons)"),
    }
}

fn classic(base: usize, size: usize) -> String {
    if !SITES.iter().all(|s| matches(base, size, s.at, &bytes(s.old))) {
        return "LEILA_WEATHER=classic left out: the title's bytes are not the ones expected (another build?)".into();
    }
    for site in &SITES {
        if let Err(e) = unsafe { leila_loader::patch(base + site.at, &bytes(site.old), &bytes(site.new)) } {
            return format!("LEILA_WEATHER=classic: title+{:#x} not patched: {e}", site.at);
        }
    }
    "weather walks every weather type, not the stuck cycle (LEILA_WEATHER=classic; after ZiZc3's VI-Patch)".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_rewrite_is_as_long_as_what_it_replaces() {
        for s in &SITES {
            assert_eq!(s.old.len(), s.new.len(), "title+{:#x}", s.at);
            assert_eq!(bytes(s.old).len() * 2, s.old.len());
        }
    }

    #[test]
    fn the_rip_relative_operands_reach_the_weather_globals() {
        let rel = |site: usize, from: usize, next: usize| {
            let b = bytes(SITES[site].new);
            let d = i32::from_le_bytes(b[from..from + 4].try_into().unwrap());
            (SITES[site].at + next) as i64 + i64::from(d)
        };
        assert_eq!(rel(0, 10, 14), 0xab4_6530);
        assert_eq!(rel(2, 6, 10), 0xab4_6530);
        assert_eq!(rel(2, 0x30, 0x34), 0xab4_6528);
        assert_eq!(rel(3, 2, 6), 0xab4_6550);
    }

    #[test]
    fn the_previous_entry_is_the_last_tick_s() {
        for n in [5u32, 100, 181] {
            for t in 1..2000u32 {
                let entry = t * 67 % n;
                assert_eq!((entry + 67 * n - 67) % n, (t - 1) * 67 % n);
            }
        }
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let image = vec![0xccu8; 0x600_0000];
        let base = image.as_ptr() as usize;
        assert!(classic(base, image.len()).contains("left out"));
        assert!(classic(base, 16).contains("left out"));
    }
}
