#[allow(dead_code)]
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: &'static [u32],
    every_host: bool,
}

fn text(e: &Code) -> Vec<String> {
    assert_eq!(e.words.len() * 4, e.to - e.from);
    let mut bytes: Vec<u8> = e.words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xbf81_0000u32.to_le_bytes());
    let all = leila_shader::gfx10::decode(&bytes).unwrap();
    all[..all.len() - 1].iter().map(|i| i.text(true)).collect()
}

const KEYS: &[Code] = include!("../src/emit/by_hash/tile_keys.rs");

fn one(keys: &[Option<u32>; 64], first: impl Fn(usize) -> Option<u32>) -> bool {
    let held = keys.iter().flatten().count();
    held == keys.iter().enumerate().filter(|(l, k)| k.is_some() && **k == first(*l)).count()
}

fn console(k: &[Option<u32>; 64]) -> bool {
    let first = k.iter().flatten().next().copied();
    one(k, |_| first)
}

fn halves_alone(k: &[Option<u32>; 64]) -> bool {
    one(k, |l| k[l & 32..][..32].iter().flatten().next().copied())
}

fn halves_joined(k: &[Option<u32>; 64]) -> bool {
    let of = |h: usize| k[h * 32..][..32].iter().flatten().next().copied();
    one(k, |_| of(0).or(of(1)))
}

#[test]
fn the_edit_is_the_branch_alone() {
    let [e] = KEYS else { panic!() };
    assert_eq!((e.len, e.from, e.to, e.every_host), (768, 0x184, 0x188, false));
    assert_eq!(e.words, [0xbf80_0000]);
    assert_eq!(text(e).len(), 1);
}

#[test]
fn two_objects_in_a_tile_are_several() {
    let mut k = [Some(7); 64];
    k[32..].fill(Some(9));
    assert!(!console(&k) && !halves_joined(&k));
    assert!(halves_alone(&k), "the fault this repairs");

    let mut upper = [None; 64];
    upper[40] = Some(3);
    upper[50] = Some(3);
    for k in [[Some(7); 64], upper, [None; 64]] {
        assert_eq!(halves_joined(&k), console(&k));
        assert!(console(&k));
    }

    let mut x = 0x9e37_79b9u32;
    for _ in 0..20_000 {
        let mut k = [None; 64];
        for v in &mut k {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *v = (x & 3 != 0).then_some(x >> 8 & 1);
        }
        x = x.wrapping_add(1);
        assert_eq!(halves_joined(&k), console(&k));
    }
}
