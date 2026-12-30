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

const STEPS: &[Code] = include!("../src/emit/by_hash/depth_steps.rs");

#[test]
fn the_words_add_a_64th_before_the_cut() {
    assert_eq!(STEPS.len(), 3);
    for (e, v) in STEPS.iter().zip(["v0", "v2", "v2"]) {
        assert_eq!(e.words[4], (1.0f32 / 64.0).to_bits());
        assert_eq!(
            text(e),
            [
                "s_mov_b64 s[2:3], exec".to_owned(),
                format!("v_mul_legacy_f32 {v}, lit(0x477fff00), {v}"),
                format!("v_add_f32 {v}, lit(0x3c800000), {v}"),
                format!("v_cvt_u32_f32 {v}, {v}"),
            ]
        );
    }
}

fn stored(v: u32) -> f32 {
    ((v as f32 / 65535.0) as f64 * 16_777_215.0).round() as f32 / 16_777_215.0
}

#[test]
fn every_depth_comes_back_with_the_step() {
    let mut low = 0;
    for v in 0..=65535u32 {
        let read = stored(v) * 65535.0;
        low += u32::from(read as u32 != v);
        assert_eq!((read + 1.0 / 64.0) as u32, v);
        assert_eq!((v as f32 + 1.0 / 64.0) as u32, v);
    }
    assert!(low > 0, "without it some come out one too low");
}
