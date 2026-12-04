pub const LOD_SCALE_GLOBAL: usize = 0xa15e200;
pub const LOD_METRES_GLOBAL: usize = 0x6b520b0;
pub const SMALL_CULL_GLOBAL: usize = 0x684984c;

pub const LOD_SCALE_READ: (usize, &[u8]) = (
    0x224360a,
    &[0xc5, 0xfa, 0x10, 0x86, 0xd4, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x11, 0x05, 0xe6, 0xab, 0xf1, 0x07],
);
pub const SMALL_CULL_READ: (usize, &[u8]) = (
    0x2243651,
    &[0xc5, 0xfa, 0x10, 0x86, 0x0c, 0x01, 0x00, 0x00, 0xc5, 0xfa, 0x11, 0x05, 0xeb, 0x61, 0x60, 0x04],
);

pub fn parse(spec: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    spec.trim().parse::<f32>().ok().filter(|v| v.is_finite() && range.contains(v))
}

fn asked(var: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    parse(&std::env::var(var).ok()?, range)
}

pub fn metres(scale: f32) -> f32 {
    scale.clamp(0.0, 1.0) * 950.0 + 50.0
}

pub fn held(lod: Option<f32>, cull: Option<f32>) -> Vec<(usize, f32)> {
    let mut held = Vec::new();
    if let Some(s) = lod {
        held.push((LOD_SCALE_GLOBAL, s));
        held.push((LOD_METRES_GLOBAL, metres(s)));
    }
    if let Some(t) = cull {
        held.push((SMALL_CULL_GLOBAL, t));
    }
    held
}

fn matches(base: usize, size: usize, (at, bytes): (usize, &[u8])) -> bool {
    if at.checked_add(bytes.len()).is_none_or(|end| end > size) {
        return false;
    }
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes }
}

#[cfg(windows)]
#[allow(clippy::missing_safety_doc)]
pub unsafe fn hold_asked(base: usize, size: usize) -> usize {
    let lod = asked("LEILA_LOD_SCALE", 0.05..=1.0).filter(|_| matches(base, size, LOD_SCALE_READ));
    let cull = asked("LEILA_SMALL_CULL", 0.25..=16.0).filter(|_| matches(base, size, SMALL_CULL_READ));
    let held = held(lod, cull);
    if held.iter().any(|&(at, _)| at + 4 > size) {
        return 0;
    }
    let count = held.len();
    if count == 0 {
        return 0;
    }
    tracing::info!(lod = ?lod, cull = ?cull, "detail: the title's LOD scale and small-object cull kept at the asked values");
    let spawned = std::thread::Builder::new().name("leila-detail".into()).spawn(move || {
        let mut said = 0;
        loop {
            for &(offset, value) in &held {
                let at = (base + offset) as *mut u32;
                let was = unsafe { at.read_volatile() };
                if was != value.to_bits() {
                    unsafe { at.write_volatile(value.to_bits()) };
                    if said < 16 {
                        said += 1;
                        tracing::info!(global = format_args!("{offset:#x}"), was = f32::from_bits(was), now = value, "detail: put back to the asked value");
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
    if spawned.is_err() { 0 } else { count }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(at: usize, code: &[u8]) -> usize {
        let end = code.len();
        (at as i64 + end as i64 + i64::from(i32::from_le_bytes(code[end - 4..end].try_into().unwrap()))) as usize
    }

    #[test]
    fn the_reads_store_into_the_globals_held() {
        assert_eq!(target(LOD_SCALE_READ.0, LOD_SCALE_READ.1), LOD_SCALE_GLOBAL);
        assert_eq!(target(SMALL_CULL_READ.0, SMALL_CULL_READ.1), SMALL_CULL_GLOBAL);
    }

    #[test]
    fn the_scale_is_held_with_its_distance() {
        assert_eq!(metres(0.5), 525.0);
        assert_eq!(metres(1.0), 1000.0);
        assert_eq!(held(Some(0.5), Some(2.0)), vec![(LOD_SCALE_GLOBAL, 0.5), (LOD_METRES_GLOBAL, 525.0), (SMALL_CULL_GLOBAL, 2.0)]);
        assert!(held(None, None).is_empty());
    }

    #[test]
    fn out_of_range_values_are_not_taken() {
        assert_eq!(parse("0.5", 0.05..=1.0), Some(0.5));
        assert_eq!(parse("0", 0.05..=1.0), None);
        assert_eq!(parse("nan", 0.05..=1.0), None);
        assert_eq!(parse("20", 0.25..=16.0), None);
    }
}
