#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("../src/emit/by_hash/whole.rs");
const SSR_WAVEWIDE: &[u64] = include!("../src/emit/by_hash/ssr_wavewide.rs");

const PROGRAMS: [(u64, &str); 2] = [
    (0x7168dd781ca7efb9, "CS_RayPrePass_Opaque_SSR"),
    (0xd2b169b82f67ec5b, "CS_RayPrePass_Alpha"),
];

#[test]
fn ssr_ray_pre_passes_run_wave_wide_when_asked() {
    for (hash, name) in PROGRAMS {
        assert!(SSR_WAVEWIDE.contains(&hash), "{name} ({hash:016x})");
    }
}

#[test]
fn ssr_ray_pre_passes_keep_their_stripped_forms_by_default() {
    for (hash, name) in PROGRAMS {
        let rule = WHOLE.iter().find(|e| e.0 == hash).map(|e| e.1);
        assert_eq!(rule, None, "{name} ({hash:016x})");
    }
}

#[test]
fn ssr_wavewide_is_a_rule_scoped_switch() {
    assert!(leila_shader::SWITCHES.contains(&"LEILA_SSR_WAVEWIDE"));
    assert_eq!(leila_shader::RULE_SWITCHES, &["LEILA_SSR_WAVEWIDE", "LEILA_SHADER_TRY"]);
}
