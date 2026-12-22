struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: &'static [u32],
    every_host: bool,
}

#[allow(dead_code)]
#[derive(Debug, PartialEq)]
enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

const DEFRAG_SCAN: &[u32] = include!("../src/emit/by_hash/defrag_scan.rs");
const CODE: &[Code] = include!("../src/emit/by_hash/code.rs");
const WHOLE: &[(u64, Rule)] = include!("../src/emit/by_hash/whole.rs");

const S_NOP: u32 = 0xbf80_0000;

fn rule_at(from: usize) -> &'static Code {
    let mut found = CODE.iter().filter(|r| r.len == 22592 && r.fnv == 0x8ea4_3934_218a_8a8f && r.from == from);
    let rule = found.next().expect("a rule of the program");
    assert!(found.next().is_none());
    rule
}

fn s_mov_b32(dst: u32, src: u32) -> u32 {
    0xbe80_0000 | dst << 16 | 3 << 8 | src
}

#[test]
fn light_loop_goes_round_on_the_waves_scalar() {
    let rule = rule_at(0x3030);
    assert!(!rule.every_host);
    assert_eq!(rule.to, 0x3044);
    assert_eq!(rule.words[0], s_mov_b32(88, 0));
    assert_eq!(rule.words[1], 0xbf82_0002);
    assert_eq!(rule.words[2], s_mov_b32(88, 6));
    assert!(rule.words[3..].iter().all(|&w| w == S_NOP));
}

#[test]
fn every_water_lane_writes_the_depth_range_start() {
    let rule = rule_at(0x238);
    assert!(rule.every_host);
    assert_eq!(rule.to, 0x23c);
    assert_eq!(rule.words, [S_NOP]);
}

#[test]
fn the_two_host_waves_run_as_one_console_wave() {
    let rules: Vec<_> = WHOLE.iter().filter(|r| r.0 == 0x6f22_5b64_1c5b_0708).map(|r| &r.1).collect();
    assert_eq!(rules, [&Rule::WaveWide]);
}
