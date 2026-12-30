use crate::gfx10::{self, Instruction};
use crate::native::{HwStage, NativeProgram};

const RADIUS: u32 = 23.0f32.to_bits();
const RADIUS_NEAR: u32 = (-23.0f32).to_bits();
const LITERAL: u32 = 255;
const INLINE_ZERO: u32 = 128;
const S_NOP: u32 = 0xBF80_0000;

const LENS: [u64; 3] = [0x4996_d173_208d_83eb, 0xc3ed_1564_a33b_2649, 0x2bfd_c19d_c1f2_5b3a];

fn asked(hash: u64) -> bool {
    static ASKED: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| hashes(&std::env::var("LEILA_STRICT").unwrap_or_default())).contains(&hash)
}

fn hashes(value: &str) -> Vec<u64> {
    value.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect()
}

thread_local! {
    static STRICT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct Entered(bool);

impl Drop for Entered {
    fn drop(&mut self) {
        STRICT.set(self.0);
    }
}

pub(super) fn enter(hash: u64, program: &NativeProgram) -> Entered {
    Entered(STRICT.replace(takes(hash, program)))
}

pub(super) fn strict() -> bool {
    STRICT.get()
}

fn takes(hash: u64, program: &NativeProgram) -> bool {
    LENS.contains(&hash) || asked(hash) || !bounds(program.stage, &program.code).is_empty()
}

fn off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("LEILA_DOF").is_ok_and(|v| v.trim() == "0"))
}

fn near_bound(i: &Instruction) -> Option<u32> {
    match *i.words.as_slice() {
        [w, RADIUS_NEAR] if i.name() == Some("s_mov_b32") => Some(w >> 16 & 0x7F),
        _ => None,
    }
}

fn bounded(i: &Instruction, near: &[u32]) -> Option<u32> {
    let &[head, sources, RADIUS] = i.words.as_slice() else { return None };
    let modifiers = head >> 8 & 0xFF != 0 || sources >> 27 != 0;
    if i.name() != Some("v_med3_f32") || modifiers || sources >> 18 & 0x1FF != LITERAL {
        return None;
    }
    let low = sources >> 9 & 0x1FF;
    (low == INLINE_ZERO || near.contains(&low)).then_some(head & 0xFF)
}

fn bounds(stage: HwStage, code: &[u8]) -> Vec<(usize, u32)> {
    let radius = RADIUS.to_le_bytes();
    if !matches!(stage, HwStage::Ps | HwStage::Cs) || !code.chunks_exact(4).any(|w| w == radius) {
        return Vec::new();
    }
    let Ok(insts) = gfx10::decode(code) else { return Vec::new() };
    let near: Vec<u32> = insts.iter().filter_map(near_bound).collect();
    insts.iter().filter_map(|i| Some((i.offset, bounded(i, &near)?))).collect()
}

fn sharpen(stage: HwStage, code: &mut [u8]) {
    for (at, vgpr) in bounds(stage, code) {
        let clear = 0x7E00_0200 | vgpr << 17 | INLINE_ZERO;
        for (n, word) in [clear, S_NOP, S_NOP].into_iter().enumerate() {
            code[at + 4 * n..at + 4 * n + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

pub(crate) fn apply(stage: HwStage, code: &mut [u8]) {
    if off() {
        sharpen(stage, code);
    }
}

pub(crate) fn keyed(digest: [u8; 32], hash: u64, program: Option<&NativeProgram>) -> [u8; 32] {
    match program {
        Some(p) if takes(hash, p) => moved(digest, off() && !bounds(p.stage, &p.code).is_empty()),
        _ => digest,
    }
}

fn moved(digest: [u8; 32], off: bool) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&digest).update(&[u8::from(off)]);
    crate::identity::FOCUS.feed(&mut hash);
    *hash.finalize().as_bytes()
}

pub fn blurs(container: &[u8]) -> usize {
    let Ok(c) = crate::dxbc::Container::parse(container) else { return 0 };
    super::translated_program(&c).map_or(0, |p| bounds(p.stage, &p.code).len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strict_list_is_read_by_hash() {
        assert!(hashes("").is_empty() && hashes("water").is_empty());
        assert_eq!(hashes(" 049459e0c78e0d50, x,11276d0c8bbe180a"), [0x0494_59e0_c78e_0d50, 0x1127_6d0c_8bbe_180a]);
    }

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    const PROGRAM: [u32; 9] = [
        0xBE84_03FF, RADIUS_NEAR,
        0xD557_0003, 1 << 8 | 1 | 4 << 9 | LITERAL << 18, RADIUS,
        0xD557_0005, 1 << 8 | 2 | INLINE_ZERO << 9 | LITERAL << 18, RADIUS,
        0xBF81_0000,
    ];

    #[test]
    fn a_radius_bound_becomes_zero_in_place() {
        let mut bytes = code(&PROGRAM);
        assert_eq!(bounds(HwStage::Cs, &bytes), [(8, 3), (20, 5)]);
        sharpen(HwStage::Cs, &mut bytes);
        assert_eq!(
            bytes,
            code(&[0xBE84_03FF, RADIUS_NEAR, 0x7E06_0280, S_NOP, S_NOP, 0x7E0A_0280, S_NOP, S_NOP, 0xBF81_0000])
        );
        let names: Vec<_> = gfx10::decode(&bytes).unwrap().iter().filter_map(Instruction::name).collect();
        assert_eq!(names, ["s_mov_b32", "v_mov_b32", "s_nop", "s_nop", "v_mov_b32", "s_nop", "s_nop", "s_endpgm"]);
    }

    #[test]
    fn other_bounds_and_stages_stay() {
        let mut other = PROGRAM;
        other[4] = 24.0f32.to_bits();
        other[6] = 1 << 8 | 2 | 6 << 9 | LITERAL << 18;
        assert!(bounds(HwStage::Cs, &code(&other)).is_empty());
        assert!(bounds(HwStage::Vs, &code(&PROGRAM)).is_empty());
    }

    #[test]
    fn the_default_moves_nothing() {
        let mut bytes = code(&PROGRAM);
        apply(HwStage::Cs, &mut bytes);
        assert_eq!(bytes, code(&PROGRAM));
        assert_eq!(keyed([7; 32], 1, None), [7; 32]);
        assert_ne!(moved([7; 32], false), [7; 32]);
        assert_ne!(moved([7; 32], false), moved([7; 32], true));
    }
}
