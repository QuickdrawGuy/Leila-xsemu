#[allow(dead_code)]
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    every_host: bool,
    words: &'static [u32],
}

const SOFT: &[Code] = include!("../src/emit/by_hash/alpha_resolve_soft.rs");
const GRID: &[Code] = include!("../src/emit/by_hash/alpha_resolve_grid.rs");
const FULLRES: &[Code] = include!("../src/emit/by_hash/fullres_reflections.rs");

const ALPHA: (usize, u64) = (9728, 0x4a91_3b36_d8c4_f41d);

#[test]
fn every_rule_fills_its_stretch_of_the_alpha_resolve() {
    let offsets: Vec<usize> = SOFT.iter().map(|r| r.from).collect();
    assert_eq!(offsets, [0xadc, 0xbfc, 0xd2c, 0x104c, 0x12fc, 0x2288]);
    for rule in SOFT {
        assert_eq!((rule.len, rule.fnv), ALPHA, "{:#x}", rule.from);
        assert!(rule.every_host, "{:#x}", rule.from);
        assert_eq!(rule.words.len() * 4, rule.to - rule.from, "{:#x}: no word over or short", rule.from);
    }
}

#[test]
fn no_other_rule_of_the_program_meets_one() {
    let others = GRID.iter().chain(FULLRES).filter(|r| (r.len, r.fnv) == ALPHA);
    let mut met = 0;
    for other in others {
        met += 1;
        for rule in SOFT {
            assert!(rule.to <= other.from || other.to <= rule.from, "{:#x} and {:#x}", rule.from, other.from);
        }
    }
    assert!(met > GRID.len());
}

#[test]
fn the_weights_are_one_over_one_plus_k_d2_squared() {
    for (rule, (register, k)) in SOFT.iter().zip([(30, 240), (30, 240), (30, 240), (27, 248), (27, 248)]) {
        let &[fma, sources, rcp, mul] = rule.words else { panic!("{:#x}", rule.from) };
        let v = 256 + register;
        assert_eq!((fma >> 16, fma & 0xff), (0xd74b, register), "v_fma_f16");
        assert_eq!([sources & 0x1ff, sources >> 9 & 0x1ff, sources >> 18 & 0x1ff], [v, k, 242]);
        assert_eq!((rcp >> 25, rcp >> 17 & 0xff, rcp >> 9 & 0xff, rcp & 0x1ff), (0x3f, register, 0x54, v), "v_rcp_f16");
        assert_eq!((mul >> 25, mul >> 17 & 0xff, mul >> 9 & 0xff, mul & 0x1ff), (0x35, register, register, v), "v_mul_f16");
    }
    assert_eq!(f32::from_bits(SOFT[5].words[0]), 0.99);
}

#[test]
fn the_switch_is_rule_scoped() {
    assert!(leila_shader::SWITCHES.contains(&"LEILA_ALPHA_RESOLVE_SOFT"));
    assert!(leila_shader::RULE_SWITCHES.contains(&"LEILA_ALPHA_RESOLVE_SOFT"));
}
