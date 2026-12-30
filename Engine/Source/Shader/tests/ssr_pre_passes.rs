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

const PROGRAMS: [(u64, &str); 6] = [
    (0x7168dd781ca7efb9, "CS_RayPrePass_Opaque_SSR"),
    (0xd2b169b82f67ec5b, "CS_RayPrePass_Alpha"),
    (0xfd8393c7f4e0e3da, "CS_RayPrePass_Opaque"),
    (0xedb8e66237fc38e6, "CS_RayPrePass_Alpha_SSR"),
    (0x049459e0c78e0d50, "CS_RayPrePass_Water"),
    (0x11276d0c8bbe180a, "CS_RayPrePass_Water_SSR"),
];

#[test]
fn ssr_ray_pre_passes_run_wave_wide_when_asked() {
    for (hash, name) in PROGRAMS {
        assert!(SSR_WAVEWIDE.contains(&hash), "{name} ({hash:016x})");
    }
    assert_eq!(SSR_WAVEWIDE.len(), PROGRAMS.len());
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
    assert!(leila_shader::RULE_SWITCHES.contains(&"LEILA_SSR_WAVEWIDE"));
}
