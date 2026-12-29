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

const NOISE: &[Code] = include!("../src/emit/by_hash/reflection_noise.rs");

#[test]
fn every_place_takes_64_patterns() {
    assert_eq!(NOISE.len(), 9);
    for e in NOISE {
        let t = text(e);
        assert!(t.len() == 1 && t[0].starts_with("s_and_b32 s") && t[0].ends_with(", s48, 63"), "{t:?}");
        assert_eq!(e.words[0] >> 8 & 255, 128 + 63);
    }
    assert!(NOISE.windows(2).all(|p| p[0].to <= p[1].from));
}
