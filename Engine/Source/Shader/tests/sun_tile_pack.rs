#[allow(dead_code)]
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    words: &'static [u32],
    every_host: bool,
}

const DEFRAG_SCAN: &[u32] = include!("../src/emit/by_hash/defrag_scan.rs");
const CODE: &[Code] = include!("../src/emit/by_hash/code.rs");

const LEN: usize = 7424;
const FNV: u64 = 0x7c6d_ae8c_1b0c_607b;

fn sun_tile_entries() -> Vec<&'static Code> {
    CODE.iter().filter(|c| c.len == LEN && c.fnv == FNV).collect()
}

#[test]
fn sun_tile_pack_rule_is_two_scalar_word_edits() {
    let entries = sun_tile_entries();
    assert_eq!(entries.len(), 2, "expected two edits for 2f03a2df10503cef");
    let mut words = Vec::new();
    for (patch, offset) in entries.iter().zip([0x1330, 0x1354]) {
        assert!(patch.every_host, "the title's saturating byte is wrong on every host");
        assert_eq!(
            (patch.from, patch.to, patch.words.len()),
            (offset, offset + 4, 1),
            "edit at {offset:#x}"
        );
        assert!(patch.to <= patch.len && patch.from % 4 == 0);
        words.push(patch.words[0]);
    }
    let regs = |w: u32| ((w >> 16) & 127, w & 255, (w >> 8) & 255);
    assert_eq!(regs(words[0]), (9, 20, 128 + 15));
    assert_eq!(regs(words[1]), (46, 9, 8));
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xbf81_0000u32.to_le_bytes());
    let ins = leila_shader::gfx10::decode(&bytes).unwrap();
    let names: Vec<_> = ins.iter().map(|i| i.name()).collect();
    assert_eq!(
        names,
        [Some("s_and_b32"), Some("s_lshl4_add_u32"), Some("s_endpgm")]
    );
}

#[test]
fn masked_material_bits_pack_to_the_same_low_byte() {
    for any in 0..=255u32 {
        for all in 0..16u32 {
            let patched = ((any & 15) << 4) + all;
            let title_low_byte = ((any << 4) | all) & 255;
            assert_eq!(patched, title_low_byte, "s20 {any:#x}, s8 {all:#x}");
            assert!(patched <= 255, "the byte cannot saturate: {patched}");
            assert_eq!(patched & 2, all & 2, "bit 1 is the low field's alone");
        }
    }
}

#[test]
fn sun_tile_pack_edits_are_disjoint_and_unique() {
    let entries = sun_tile_entries();
    assert_eq!(entries.len(), 2);
    let (a, b) = (entries[0], entries[1]);
    assert!(a.to <= b.from || b.to <= a.from, "the edits overlap");
    for c in CODE.iter() {
        if c.len == LEN && c.fnv == FNV {
            assert_eq!(c.words.len(), 1);
        }
    }
}
