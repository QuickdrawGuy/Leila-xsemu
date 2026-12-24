use super::bitcode::{Bin, Cast, Module, Ty, V};

const SAMPLES: [(u64, usize); 6] = [
    (0x55e5_2a40_b5d7_9b20, 0x1600),
    (0xa885_ba5d_98ce_46bf, 0x1720),
    (0x5d43_8990_2b7a_1230, 0x1844),
    (0x84d6_9062_8d0f_4d29, 0x195c),
    (0x3418_d12b_aef0_2f3c, 0x08cc),
    (0x9ef4_880c_6edb_2123, 0x0adc),
];

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LEILA_CUBE_ARRAYS").is_ok_and(|v| v.trim() == "0"))
}

fn listed(hash: u64, name: &str, offset: usize) -> bool {
    name == "image_sample_lz" && SAMPLES.contains(&(hash, offset))
}

pub(super) fn here(name: &str, offset: usize) -> bool {
    listed(super::by_hash::current_hash(), name, offset) && on()
}

pub(crate) fn keyed(digest: [u8; 32], hash: u64) -> [u8; 32] {
    if !on() || !SAMPLES.iter().any(|s| s.0 == hash) {
        return digest;
    }
    let mut h = blake3::Hasher::new();
    h.update(&digest).update(super::super::SCOPED_CUBE_ARRAY.as_bytes());
    *h.finalize().as_bytes()
}

pub(super) fn split(m: &mut Module, block: usize, face: V, i32t: Ty, f32t: Ty) -> (V, V) {
    let texel = m.cast(block, Cast::FpToUi, face, i32t);
    let (three, seven) = (m.i32(3), m.i32(7));
    let slice = m.bin(block, Bin::LShr, texel, three);
    let face = m.bin(block, Bin::And, texel, seven);
    (m.cast(block, Cast::UiToFp, face, f32t), m.cast(block, Cast::UiToFp, slice, f32t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_samples_are_cube_arrays() {
        for (hash, offset) in SAMPLES {
            assert!(listed(hash, "image_sample_lz", offset));
            assert!(!listed(hash, "image_sample_lz", offset + 8));
            assert!(!listed(hash, "image_sample_l", offset));
            assert!(!listed(hash ^ 1, "image_sample_lz", offset));
            assert_ne!(keyed([7; 32], hash), [7; 32]);
            assert_eq!(keyed([7; 32], hash ^ 1), [7; 32]);
        }
    }
}
