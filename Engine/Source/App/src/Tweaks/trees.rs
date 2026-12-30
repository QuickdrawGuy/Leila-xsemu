use crate::title_guards::{Code, as_known};

const MULTIPLY: Code = (0xDC_576F, &[0xC5, 0xFA, 0x59, 0x05, 0xC1, 0x79, 0xAF, 0x05]);
const FACTOR: usize = 0x68B_D138;
const ONE: Code = (0x5FC_6ED8, &[0, 0, 0x80, 0x3F]);

pub(crate) fn pointed_at(instruction: &[u8], at: usize, to: usize) -> Option<[u8; 8]> {
    let mut new: [u8; 8] = instruction.try_into().ok()?;
    let reach = i32::try_from(to as i64 - (at + new.len()) as i64).ok()?;
    new[4..].copy_from_slice(&reach.to_le_bytes());
    Some(new)
}

pub fn install(hash: &str, base: usize) {
    if leila_core::switch::off("LEILA_TREES_STAY") || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    let Some(new) = pointed_at(MULTIPLY.1, MULTIPLY.0, ONE.0) else { return };
    unsafe {
        if !as_known("trees", base, &[MULTIPLY, ONE]) {
            return;
        }
        match leila_loader::patch(base + MULTIPLY.0, MULTIPLY.1, &new) {
            Ok(()) => tracing::info!("trees: kept to the distance of their meshes"),
            Err(e) => tracing::warn!("trees: left as the title has them ({e})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_multiply_reads_the_constant_and_no_longer_the_factor() {
        assert_eq!(pointed_at(MULTIPLY.1, MULTIPLY.0, FACTOR).unwrap(), MULTIPLY.1);
        assert_eq!(pointed_at(MULTIPLY.1, MULTIPLY.0, ONE.0), Some([0xC5, 0xFA, 0x59, 0x05, 0x61, 0x17, 0x20, 0x05]));
        assert_eq!(pointed_at(MULTIPLY.1, MULTIPLY.0, 1 << 33), None);
        assert_eq!(f32::from_le_bytes(ONE.1.try_into().unwrap()), 1.0);
    }
}
