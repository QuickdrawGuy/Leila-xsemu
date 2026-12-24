use leila_shader::{NAME_KEYED_SWITCHES, RULE_SWITCHES, SWITCHES};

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

#[test]
fn a_name_keyed_switch_is_a_switch_and_not_left_out_by_name() {
    assert_eq!(NAME_KEYED_SWITCHES, ["LEILA_ALPHA_RESOLVE_GRID", "LEILA_WATER_UNWRITTEN"]);
    for name in NAME_KEYED_SWITCHES {
        assert!(SWITCHES.contains(name), "{name}: its name has to stay in the build key");
        assert!(!RULE_SWITCHES.contains(name), "{name}: its name would leave the build key");
    }
}

#[test]
fn the_alpha_resolve_rules_are_of_one_program() {
    let first = (ALPHA_RESOLVE_GRID[0].len, ALPHA_RESOLVE_GRID[0].fnv);
    assert!(ALPHA_RESOLVE_GRID.iter().all(|r| (r.len, r.fnv) == first));
}
