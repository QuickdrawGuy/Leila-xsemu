pub(crate) fn expand_rects<I>(src: &[u8], dst: &mut [u8], stride: usize, elements: I)
where
    I: Iterator<Item = (u32, u32)> + Clone,
{
    for (rect, out) in src
        .chunks_exact(3 * stride)
        .zip(dst.chunks_exact_mut(6 * stride))
    {
        let v = |i: usize| &rect[i * stride..(i + 1) * stride];
        out[..3 * stride].copy_from_slice(&rect[..3 * stride]);
        out[3 * stride..4 * stride].copy_from_slice(v(0));
        out[4 * stride..5 * stride].copy_from_slice(v(2));
        let fourth = &mut out[5 * stride..];
        fourth.copy_from_slice(v(0));
        for (offset, format) in elements.clone() {
            let at = offset as usize;
            let Some((n, kind)) = components(format) else {
                continue;
            };
            let inside = stride.saturating_sub(at) / kind.bytes();
            for c in 0..n.min(inside) {
                let get = |i: usize| kind.read(&v(i)[at..], c);
                let value = get(0) + get(2) - get(1);
                kind.write(&mut fourth[at..], c, value);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    F32,
    F16,
    Unorm8,
    Unorm16,
}

fn components(format: u32) -> Option<(usize, Kind)> {
    Some(match format {
        2 => (4, Kind::F32),
        6 => (3, Kind::F32),
        16 => (2, Kind::F32),
        41 => (1, Kind::F32),
        10 => (4, Kind::F16),
        34 => (2, Kind::F16),
        54 => (1, Kind::F16),
        11 => (4, Kind::Unorm16),
        35 => (2, Kind::Unorm16),
        28 | 29 | 87 | 91 => (4, Kind::Unorm8),
        _ => return None,
    })
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::F32 => 4,
            Kind::F16 | Kind::Unorm16 => 2,
            Kind::Unorm8 => 1,
        }
    }

    fn read(self, at: &[u8], c: usize) -> f32 {
        let b = &at[c * self.bytes()..];
        match self {
            Kind::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Kind::F16 => half_to_f32(u16::from_le_bytes([b[0], b[1]])),
            Kind::Unorm16 => f32::from(u16::from_le_bytes([b[0], b[1]])) / 65535.0,
            Kind::Unorm8 => f32::from(b[0]) / 255.0,
        }
    }

    fn write(self, at: &mut [u8], c: usize, v: f32) {
        let n = self.bytes();
        let b = &mut at[c * n..(c + 1) * n];
        match self {
            Kind::F32 => b.copy_from_slice(&v.to_le_bytes()),
            Kind::F16 => b.copy_from_slice(&f32_to_half(v).to_le_bytes()),
            Kind::Unorm16 => {
                b.copy_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes())
            }
            Kind::Unorm8 => b[0] = (v.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x3ff);
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, m) => {
            let v = m as f32 * 2f32.powi(-24);
            return if sign != 0 { -v } else { v };
        }
        (31, m) => sign | 0x7f80_0000 | m << 13,
        (e, m) => sign | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bits)
}

fn f32_to_half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let man = bits & 0x7f_ffff;
    if (bits >> 23) & 0xff == 0xff && man != 0 {
        return sign | 0x7e00;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let sig = (1u32 << 23) | man;
        let shift = (14 - exp) as u32;
        let halfway = 1u32 << (shift - 1);
        let q = sig >> shift;
        let r = sig & ((1u32 << shift) - 1);
        let m = q + u32::from(r > halfway || (r == halfway && (q & 1) != 0));
        return sign | m as u16;
    }
    let half = (exp as u32) << 10;
    let (q, r) = (man >> 13, man & 0x1fff);
    let up = u32::from(r > 0x1000 || (r == 0x1000 && q & 1 != 0));
    sign | (half + q + up) as u16
}

#[cfg(test)]
mod half_tests {
    use super::{f32_to_half, half_to_f32};

    #[test]
    fn halves_round_to_nearest_even() {
        assert_eq!(f32_to_half(1.0 + 2f32.powi(-11)), 0x3c00);
        assert_eq!(f32_to_half(1.0 + 3.0 * 2f32.powi(-11)), 0x3c02);
        assert_eq!(f32_to_half(1.0 + 2f32.powi(-11) + 2f32.powi(-20)), 0x3c01);
        assert_eq!(f32_to_half(2.0 - 2f32.powi(-12)), 0x4000);
        assert_eq!(f32_to_half(65520.0), 0x7c00);
        assert_eq!(f32_to_half(65504.0), 0x7bff);
        assert_eq!(f32_to_half(-1.5), 0xbe00);
    }

    #[test]
    fn a_nan_stays_a_nan() {
        assert!(half_to_f32(f32_to_half(f32::NAN)).is_nan());
        assert_eq!(f32_to_half(f32::INFINITY), 0x7c00);
        assert_eq!(f32_to_half(f32::NEG_INFINITY), 0xfc00);
    }
}

#[cfg(test)]
mod tests {
    use super::expand_rects;

    #[test]
    fn expands_rects_from_a_reusable_input_iterator() {
        let src = [1.0f32, 2.0, 4.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut dst = [0u8; 6 * 4];

        expand_rects(&src, &mut dst, 4, std::iter::once((0, 41)));

        let values = dst
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(values, [1.0, 2.0, 4.0, 1.0, 4.0, 3.0]);
    }

    fn reference(src: &[u8], dst: &mut [u8], stride: usize, elements: &[(u32, u32)]) {
        use super::components;
        for (rect, out) in src
            .chunks_exact(3 * stride)
            .zip(dst.chunks_exact_mut(6 * stride))
        {
            let v = |i: usize| &rect[i * stride..(i + 1) * stride];
            for (slot, i) in [0, 1, 2, 0, 2].into_iter().enumerate() {
                out[slot * stride..(slot + 1) * stride].copy_from_slice(v(i));
            }
            let fourth = &mut out[5 * stride..];
            fourth.copy_from_slice(v(0));
            for &(offset, format) in elements {
                let at = offset as usize;
                let Some((n, kind)) = components(format) else {
                    continue;
                };
                let inside = stride.saturating_sub(at) / kind.bytes();
                for c in 0..n.min(inside) {
                    let get = |i: usize| kind.read(&v(i)[at..], c);
                    let value = get(0) + get(2) - get(1);
                    kind.write(&mut fourth[at..], c, value);
                }
            }
        }
    }

    #[test]
    fn expand_rects_matches_reference_bit_for_bit() {
        let layouts: &[&[(u32, u32)]] = &[
            &[(0, 16), (8, 16)],
            &[(0, 2)],
            &[(4, 6), (16, 10)],
            &[(0, 28), (4, 35)],
            &[(0, 11), (8, 54), (12, 41)],
            &[(0, 99)],
            &[],
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            state
        };
        for &stride in &[8usize, 12, 16, 20, 24, 32, 48, 64, 128] {
            for elements in layouts {
                for rects in [0usize, 1, 2, 7] {
                    let src: Vec<u8> = (0..rects * 3 * stride).map(|_| next() as u8).collect();
                    let mut got = vec![0xAAu8; rects * 6 * stride];
                    let mut want = vec![0xAAu8; rects * 6 * stride];
                    expand_rects(&src, &mut got, stride, elements.iter().copied());
                    reference(&src, &mut want, stride, elements);
                    assert_eq!(got, want, "stride {stride}, rects {rects}, elements {elements:?}");
                }
            }
        }
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let mut got = [0u8; 48];
        let mut want = [0u8; 48];
        expand_rects(&src, &mut got, 16, [(0, 999), (4, 6)].into_iter());
        reference(&src, &mut want, 16, &[(0, 999), (4, 6)]);
        assert_eq!(got, want);
    }
}
