#[allow(dead_code)]
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    every_host: bool,
    words: &'static [u32],
}

const ALPHA_RESOLVE_GRID: &[Code] = include!("../src/emit/by_hash/alpha_resolve_grid.rs");

const ALPHA: (usize, u64) = (9728, 0x4a91_3b36_d8c4_f41d);

#[test]
fn rules_patch_the_three_sparse_tile_decisions_of_the_alpha_resolve() {
    let offsets: Vec<usize> = ALPHA_RESOLVE_GRID.iter().map(|r| r.from).collect();
    assert_eq!(offsets, [0x180, 0x904, 0x928]);
    for rule in ALPHA_RESOLVE_GRID {
        assert_eq!((rule.len, rule.fnv), ALPHA, "{:#x}", rule.from);
        assert!(rule.every_host, "{:#x}: applies on 64-lane hosts too", rule.from);
        assert!(rule.to > rule.from, "{:#x}", rule.from);
        let patched = rule.words.len() * 4;
        assert!(patched <= rule.to - rule.from, "{:#x}: words overrun the stretch", rule.from);
        assert_eq!((rule.to - rule.from - patched) % 4, 0, "{:#x}: nops are whole words", rule.from);
    }
}

#[test]
fn nonempty_sparse_tiles_keep_every_marked_block_in_every_phase() {
    let word = |at: usize| {
        let rule = ALPHA_RESOLVE_GRID.iter().find(|r| r.from == at).expect("rule");
        rule.words.last().unwrap() & 0xff
    };
    let stride_threshold = word(0x180) - 0x80;
    let start = word(0x904) - 0xc0;
    let span = word(0x928) - 0x80;
    assert_eq!(stride_threshold, 1);
    assert_eq!((start, span), (1, 7));
    let mut recovered = 0;
    for mask in 0u32..=0xffff {
        let n = mask.count_ones();
        let coarse = n < stride_threshold;
        let wide = n.wrapping_sub(start) <= span;
        assert_eq!(coarse, n == 0, "only an empty tile takes the stride-2 path (mask {mask:#06x})");
        assert_eq!(wide, (1..=8).contains(&n), "the dense path covers 1..=8 (mask {mask:#06x})");
        for phase in [0x0505, 0x0a0a, 0x5050, 0xa0a0] {
            let original = if n < 5 { mask & phase } else { mask };
            let sampled = if coarse { mask & phase } else { mask };
            assert_eq!(sampled, mask, "every marked block sampled (mask {mask:#06x})");
            if original == 0 && sampled != 0 {
                recovered += 1;
            }
        }
    }
    assert_eq!(recovered, 4 * (12 + 66 + 220 + 495));
}
