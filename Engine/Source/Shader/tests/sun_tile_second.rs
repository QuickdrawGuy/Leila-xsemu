#[allow(dead_code)]
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: &'static [u32],
    every_host: bool,
}

const SECOND: &[Code] = include!("../src/emit/by_hash/sun_tile_second.rs");

fn packed(words: &[u32], upper: u32, lower: u32) -> u32 {
    let mut s = [0u32; 128];
    (s[16], s[10]) = (upper, lower);
    for &w in words {
        let read = |x: u32, s: &[u32; 128]| if x < 128 { s[x as usize] } else { x - 128 };
        let (a, b) = (read(w & 255, &s), read(w >> 8 & 255, &s));
        s[(w >> 16 & 127) as usize] = match w >> 23 & 127 {
            0x0e => a & b,
            0x10 => a | b,
            0x1e => a << b,
            0x31 => (a << 4) + b,
            op => panic!("operation {op:#x}"),
        };
    }
    s[44]
}

#[test]
fn the_edits_are_two_scalar_words() {
    assert_eq!(SECOND.len(), 2);
    for (e, at) in SECOND.iter().zip([0xc6c, 0xca4]) {
        assert_eq!((e.len, e.fnv, e.every_host), (5376, 0xef59_5edc_73bc_edba, true));
        assert_eq!((e.from, e.to, e.words.len()), (at, at + 4, 1));
    }
    let mut bytes: Vec<u8> = SECOND.iter().flat_map(|e| e.words[0].to_le_bytes()).collect();
    bytes.extend(0xbf81_0000u32.to_le_bytes());
    let text: Vec<String> = leila_shader::gfx10::decode(&bytes).unwrap()[..2].iter().map(|i| i.text(true)).collect();
    assert_eq!(text, ["s_and_b32 s11, s16, 15", "s_lshl4_add_u32 s44, s11, s10"]);
}

#[test]
fn every_pair_of_fields_packs_to_its_byte() {
    let ours: Vec<u32> = SECOND.iter().map(|e| e.words[0]).collect();
    let title = [0x8f0b_8410, 0x882c_0b0a];
    let mut past = 0;
    for above in 0..16 {
        for upper in 0..16 {
            for lower in 0..16 {
                let any = above << 4 | upper;
                let (new, old) = (packed(&ours, any, lower), packed(&title, any, lower));
                assert_eq!(new, upper << 4 | lower);
                assert_eq!(new, old & 255);
                past += u32::from(old > 255);
            }
        }
    }
    assert_eq!(past, 15 * 256, "the title's words go past the byte with any bit above");
}
