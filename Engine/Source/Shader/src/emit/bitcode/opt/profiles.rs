use std::collections::HashMap;

use super::{HOIST, LICM};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Profile {
    Standard,
    NoHoist,
    NoFixed,
    LoopOnlyDesc,
}

impl Profile {
    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "standard" | "std" | "baseline" | "auto" | "default" => Some(Self::Standard),
            "nohoist" | "no_hoist" | "nohoistwide" | "no_hoist_wide" => Some(Self::NoHoist),
            "nofixed" | "no_fixed" => Some(Self::NoFixed),
            "looponlydesc" | "loop_only_desc" | "looponlydescwide" | "loop_only_desc_wide" => {
                Some(Self::LoopOnlyDesc)
            }
            "widelloads" | "wide_loads" | "load4" | "wideloads" => Some(Self::Standard),
            _ => None,
        }
    }

    fn apply(self, passes: u32) -> u32 {
        match self {
            Self::Standard => passes,
            Self::NoHoist => passes & !(HOIST | LICM),
            Self::NoFixed | Self::LoopOnlyDesc => passes & !HOIST,
        }
    }
}

const PROFILES: &[(u64, Profile)] = &[
    (0x922e_1d0e_e1e1_9a85, Profile::NoHoist),
    (0x919b_afe0_17d5_9512, Profile::NoHoist),
    (0xa3d1_a26a_d0c8_c2cd, Profile::NoFixed),
    (0x1c81_6562_6a58_1de4, Profile::NoHoist),
    (0xcf7a_9d32_8289_d2a8, Profile::LoopOnlyDesc),
    (0x348e_1e8c_414c_7eca, Profile::NoFixed),
    (0x9938_c251_a313_fe28, Profile::LoopOnlyDesc),
    (0xab54_55fc_6abb_804f, Profile::NoFixed),
    (0xb6df_66af_105d_8b2d, Profile::LoopOnlyDesc),
    (0xbba9_0b2f_0ff2_eada, Profile::LoopOnlyDesc),
    (0x5b6e_ed17_c131_f881, Profile::NoHoist),
    (0x231d_2daa_6678_9312, Profile::LoopOnlyDesc),
    (0x9a6e_b0b3_5e95_6927, Profile::LoopOnlyDesc),
    (0xe5a6_ec76_5799_0b89, Profile::NoHoist),
    (0x21e7_1a82_55a2_3fba, Profile::NoHoist),
    (0x94d2_8115_1ca5_8b4f, Profile::LoopOnlyDesc),
    (0xef54_0905_3e14_aa82, Profile::LoopOnlyDesc),
    (0xa0f0_a3c9_7bd2_074d, Profile::NoHoist),
    (0x4ee6_e34d_8e00_8c63, Profile::NoHoist),
];

struct Config {
    on: bool,
    entries: HashMap<u64, Profile>,
    wildcard: Option<Profile>,
}

fn parse_hash(s: &str) -> Option<u64> {
    let key = s.trim();
    let hex = key.strip_prefix("0x").or_else(|| key.strip_prefix("0X")).unwrap_or(key);
    (!hex.is_empty() && hex.len() <= 16)
        .then(|| u64::from_str_radix(hex, 16).ok())
        .flatten()
}

fn parse_spec(text: &str) -> (HashMap<u64, Profile>, Option<Profile>) {
    let mut map = HashMap::new();
    let mut wildcard = None;
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        for token in line.split([',', ';']) {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            let Some((lhs, rhs)) = token.split_once('=') else {
                continue;
            };
            let Some(prof) = Profile::parse(rhs) else {
                continue;
            };
            let key = lhs.trim();
            if key == "*" {
                wildcard = Some(prof);
            } else if let Some(h) = parse_hash(key) {
                map.insert(h, prof);
            }
        }
    }
    (map, wildcard)
}

fn parse_config(value: Option<&str>) -> Config {
    let Some(raw) = value.map(str::trim) else {
        return Config { on: false, entries: HashMap::new(), wildcard: None };
    };
    let lower = raw.to_ascii_lowercase();
    if raw.is_empty()
        || matches!(lower.as_str(), "0" | "off" | "false" | "no" | "none" | "disabled")
    {
        return Config { on: false, entries: HashMap::new(), wildcard: None };
    }
    let (entries, wildcard) = if matches!(lower.as_str(), "1" | "on" | "true" | "yes" | "builtin" | "table") {
        (HashMap::new(), None)
    } else {
        parse_spec(raw)
    };
    Config { on: true, entries, wildcard }
}

fn config() -> &'static Config {
    static CONFIG: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| parse_config(std::env::var("LEILA_SHADER_PROFILES").ok().as_deref()))
}

fn apply_config(hash: u64, passes: u32, cfg: &Config) -> u32 {
    if hash == 0 || !cfg.on {
        return passes;
    }
    let profile = cfg
        .entries
        .get(&hash)
        .copied()
        .or(cfg.wildcard)
        .or_else(|| PROFILES.iter().find(|e| e.0 == hash).map(|e| e.1));
    profile.map_or(passes, |p| p.apply(passes))
}

pub(crate) fn apply(hash: u64, passes: u32) -> u32 {
    apply_config(hash, passes, config())
}

pub(crate) fn try_mask(hash: u64) -> Option<u32> {
    static MASKS: std::sync::OnceLock<HashMap<u64, u32>> = std::sync::OnceLock::new();
    MASKS.get_or_init(|| parse_try(std::env::var("LEILA_SHADER_TRY").ok().as_deref())).get(&hash).copied()
}

fn parse_try(raw: Option<&str>) -> HashMap<u64, u32> {
    let mut out = HashMap::new();
    for entry in raw.unwrap_or_default().split([',', ';', ' ', '\n', '\r', '\t']) {
        let Some((h, m)) = entry.trim().split_once('=') else {
            continue;
        };
        let (h, m) = (h.trim(), m.trim());
        let Ok(hash) = u64::from_str_radix(h.trim_start_matches("0x"), 16) else {
            continue;
        };
        let mask = match m.strip_prefix("0x") {
            Some(x) => u32::from_str_radix(x, 16),
            None => m.parse::<u32>(),
        };
        if h.len() >= 16
            && let Ok(mask) = mask
        {
            out.insert(hash, mask);
        }
    }
    out
}

#[cfg(test)]
mod try_tests {
    use super::parse_try;

    #[test]
    fn try_masks_name_whole_hashes_only() {
        let m = parse_try(Some("6697dff15287e544=127, a5dcdb5ab74beaeb=0x7f;bad=1 1234=5 *=9"));
        assert_eq!(m.get(&0x6697_dff1_5287_e544), Some(&127));
        assert_eq!(m.get(&0xa5dc_db5a_b74b_eaeb), Some(&127));
        assert_eq!(m.len(), 2);
        assert!(parse_try(None).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_and_unset_leave_passes_unchanged() {
        for value in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            let cfg = parse_config(value);
            assert!(!cfg.on, "{value:?}");
            assert_eq!(apply_config(0x922e_1d0e_e1e1_9a85, 127 | HOIST | LICM, &cfg), 127 | HOIST | LICM);
        }
    }

    #[test]
    fn builtin_table_clears_only_opt_in_bits() {
        let cfg = parse_config(Some("on"));
        assert!(cfg.on);
        let all = 127 | HOIST | LICM;
        assert_eq!(apply_config(0x922e_1d0e_e1e1_9a85, all, &cfg), 127);
        assert_eq!(apply_config(0xab54_55fc_6abb_804f, all, &cfg), 127 | LICM);
        assert_eq!(apply_config(0xcf7a_9d32_8289_d2a8, all, &cfg), 127 | LICM);
        assert_eq!(apply_config(0x1234_5678_9abc_def0, all, &cfg), all);
    }

    #[test]
    fn parses_profile_specs() {
        let cfg = parse_config(Some(
            "# comment\n922e1d0ee1e19a85=NoHoist\n0xbba90b2f00000001 = nofixed, *=standard\n",
        ));
        assert!(cfg.on);
        assert_eq!(cfg.entries.get(&0x922e_1d0e_e1e1_9a85), Some(&Profile::NoHoist));
        assert_eq!(cfg.entries.get(&0xbba9_0b2f_0000_0001), Some(&Profile::NoFixed));
        assert_eq!(cfg.wildcard, Some(Profile::Standard));
        let all = 127 | HOIST | LICM;
        assert_eq!(apply_config(0x922e_1d0e_e1e1_9a85, all, &cfg), 127);
        assert_eq!(apply_config(0xab54_55fc_6abb_804f, all, &cfg), all, "wildcard standard overrides table");
    }

    #[test]
    fn unsupported_profiles_are_ignored() {
        let cfg = parse_config(Some("123456789abcdef0=BalancedRemat,*=AggressiveSinkRemat"));
        assert!(cfg.entries.is_empty());
        assert_eq!(cfg.wildcard, None);
        let all = 127 | HOIST | LICM;
        assert_eq!(apply_config(0x1234_5678_9abc_def0, all, &cfg), all);
        assert_eq!(apply_config(0x922e_1d0e_e1e1_9a85, all, &cfg), 127);
    }

    #[test]
    fn table_names_each_program_once_and_never_clears_default_bits() {
        let mut seen = std::collections::HashSet::new();
        for &(h, p) in PROFILES {
            assert!(seen.insert(h), "{h:016x} appears twice");
            let default = super::super::DEFAULT;
            assert_eq!(p.apply(default), default, "{h:016x} changed a default pass bit");
        }
        assert!(PROFILES.iter().all(|e| !matches!(e.1, Profile::Standard)));
    }
}
