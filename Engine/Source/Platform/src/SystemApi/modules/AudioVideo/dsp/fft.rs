#![forbid(unsafe_code)]

use std::sync::OnceLock;

pub(super) const FFT_SIZE: usize = 2048;
pub(super) const HALF_BINS: usize = FFT_SIZE / 2;
pub(super) const CFFT_SIZE: usize = FFT_SIZE / 2;
pub(super) const CFFT_HALF: usize = CFFT_SIZE / 2;
pub(super) const CFFT_LOG2: u32 = CFFT_SIZE.trailing_zeros();
pub(super) const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

const SWAP_PAIR_COUNT: usize = (CFFT_SIZE - (1 << (CFFT_LOG2 / 2))) / 2;

const _: () = assert!(FFT_SIZE.is_power_of_two() && CFFT_SIZE >= 8);
const _: () = assert!(HALF_BINS == CFFT_SIZE);
const _: () = assert!(super::BLOCK_SIZE == CFFT_SIZE);

#[repr(C, align(32))]
#[derive(Clone)]
pub(super) struct Spectrum {
    pub(super) re: [f32; HALF_BINS],
    pub(super) im: [f32; HALF_BINS],
}

impl Spectrum {
    pub(super) const ZERO: Self = Self {
        re: [0.0; HALF_BINS],
        im: [0.0; HALF_BINS],
    };
}

pub(super) struct FftPlan {
    bit_rev_9: [u16; CFFT_HALF],
    swap_pairs: [(u16, u16); SWAP_PAIR_COUNT],
    fwd_twiddles: Spectrum,
    inv_twiddles: Spectrum,
    r2c_re: [f32; CFFT_HALF],
    r2c_im: [f32; CFFT_HALF],
}

static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

pub(super) fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev_9 = [0u16; CFFT_HALF];
        let shift9 = u16::BITS - (CFFT_LOG2 - 1);
        for (q, slot) in bit_rev_9.iter_mut().enumerate() {
            *slot = (q as u16).reverse_bits() >> shift9;
        }

        let mut swap_pairs = [(0u16, 0u16); SWAP_PAIR_COUNT];
        let mut pair_idx = 0usize;
        let shift10 = u16::BITS - CFFT_LOG2;
        for i in 0..CFFT_SIZE {
            let j = ((i as u16).reverse_bits() >> shift10) as usize;
            if i < j {
                swap_pairs[pair_idx] = (i as u16, j as u16);
                pair_idx += 1;
            }
        }
        assert_eq!(pair_idx, SWAP_PAIR_COUNT);

        let mut fwd_twiddles = Spectrum::ZERO;
        let mut inv_twiddles = Spectrum::ZERO;
        for stage in 2..CFFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in 0..half {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                fwd_twiddles.re[half + k] = c;
                fwd_twiddles.im[half + k] = -s;
                inv_twiddles.re[half + k] = c;
                inv_twiddles.im[half + k] = s;
            }
        }

        let mut r2c_re = [0.0f32; CFFT_HALF];
        let mut r2c_im = [0.0f32; CFFT_HALF];
        for k in 0..CFFT_HALF {
            let angle = std::f64::consts::PI * (k as f64) / (CFFT_SIZE as f64);
            let (sin, cos) = angle.sin_cos();
            r2c_re[k] = (-sin) as f32;
            r2c_im[k] = (-cos) as f32;
        }

        FftPlan {
            bit_rev_9,
            swap_pairs,
            fwd_twiddles,
            inv_twiddles,
            r2c_re,
            r2c_im,
        }
    })
}

#[inline]
pub(super) fn pack_zero_padded_input(
    input: &[f32; super::BLOCK_SIZE],
    dst: &mut Spectrum,
    plan: &FftPlan,
) {
    for q in 0..CFFT_HALF {
        let j = plan.bit_rev_9[q] as usize;
        let even = input[2 * j];
        let odd = input[2 * j + 1];
        dst.re[2 * q] = even;
        dst.re[2 * q + 1] = even;
        dst.im[2 * q] = odd;
        dst.im[2 * q + 1] = odd;
    }
}

#[inline]
pub(super) fn bit_reverse_swap(buf: &mut Spectrum, plan: &FftPlan) {
    for &(i, j) in &plan.swap_pairs {
        buf.re.swap(i as usize, j as usize);
        buf.im.swap(i as usize, j as usize);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn fft1024<const INVERSE: bool, const SKIP_STAGE0: bool>(
    buf: &mut Spectrum,
    plan: &FftPlan,
) {
    fft1024_at_level::<INVERSE, SKIP_STAGE0>(buf, plan, super::fft_simd::Level::detect());
}

pub(super) fn fft1024_at_level<const INVERSE: bool, const SKIP_STAGE0: bool>(
    buf: &mut Spectrum,
    plan: &FftPlan,
    level: super::fft_simd::Level,
) {
    if !SKIP_STAGE0 {
        for (rc, ic) in buf.re.chunks_exact_mut(2).zip(buf.im.chunks_exact_mut(2)) {
            let (ur, tr) = (rc[0], rc[1]);
            let (ui, ti) = (ic[0], ic[1]);
            rc[0] = ur + tr;
            ic[0] = ui + ti;
            rc[1] = ur - tr;
            ic[1] = ui - ti;
        }
    }

    for (rc, ic) in buf.re.chunks_exact_mut(4).zip(buf.im.chunks_exact_mut(4)) {
        let (u0r, u0i) = (rc[0], ic[0]);
        let (t0r, t0i) = (rc[2], ic[2]);
        rc[0] = u0r + t0r;
        ic[0] = u0i + t0i;
        rc[2] = u0r - t0r;
        ic[2] = u0i - t0i;

        let (u1r, u1i) = (rc[1], ic[1]);
        let (v1r, v1i) = (rc[3], ic[3]);
        let (t1r, t1i) = if INVERSE { (-v1i, v1r) } else { (v1i, -v1r) };
        rc[1] = u1r + t1r;
        ic[1] = u1i + t1i;
        rc[3] = u1r - t1r;
        ic[3] = u1i - t1i;
    }

    let tw = if INVERSE {
        &plan.inv_twiddles
    } else {
        &plan.fwd_twiddles
    };
    for stage in 2..CFFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let wr = &tw.re[half..step];
        let wi = &tw.im[half..step];
        super::fft_simd::butterfly_stage(&mut buf.re, &mut buf.im, wr, wi, half, level);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn r2c_unpack(src: &Spectrum, dst: &mut Spectrum, plan: &FftPlan) {
    r2c_unpack_at_level(src, dst, plan, super::fft_simd::Level::detect());
}

pub(super) fn r2c_unpack_at_level(
    src: &Spectrum,
    dst: &mut Spectrum,
    plan: &FftPlan,
    level: super::fft_simd::Level,
) {
    super::fft_simd::r2c_unpack(
        &src.re,
        &src.im,
        &mut dst.re,
        &mut dst.im,
        &plan.r2c_re,
        &plan.r2c_im,
        level,
    );
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn c2r_pack(buf: &mut Spectrum, plan: &FftPlan) {
    c2r_pack_at_level(buf, plan, super::fft_simd::Level::detect());
}

pub(super) fn c2r_pack_at_level(
    buf: &mut Spectrum,
    plan: &FftPlan,
    level: super::fft_simd::Level,
) {
    super::fft_simd::c2r_pack(
        &mut buf.re,
        &mut buf.im,
        &plan.r2c_re,
        &plan.r2c_im,
        level,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft1024_roundtrip_and_skip_stage0_packing_match() {
        let plan = fft_plan();
        let orig_re: [f32; CFFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; CFFT_SIZE] =
            std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        let inv_cfft = 1.0 / (CFFT_SIZE as f32);

        let mut buf = Box::new(Spectrum {
            re: orig_re,
            im: orig_im,
        });
        bit_reverse_swap(&mut buf, plan);
        fft1024::<false, false>(&mut buf, plan);
        bit_reverse_swap(&mut buf, plan);
        fft1024::<true, false>(&mut buf, plan);
        for i in 0..CFFT_SIZE {
            let err_re = (buf.re[i] * inv_cfft - orig_re[i]).abs();
            let err_im = (buf.im[i] * inv_cfft - orig_im[i]).abs();
            assert!(
                err_re < 1e-4 && err_im < 1e-4,
                "fft1024 roundtrip mismatch at {i}: {err_re}, {err_im}"
            );
        }

        let samples: [f32; super::super::BLOCK_SIZE] =
            std::array::from_fn(|i| ((i * 23) as f32 * 0.013).sin());
        let mut fast = Box::new(Spectrum::ZERO);
        pack_zero_padded_input(&samples, &mut fast, plan);
        fft1024::<false, true>(&mut fast, plan);

        let mut full = Box::new(Spectrum::ZERO);
        for j in 0..CFFT_HALF {
            full.re[j] = samples[2 * j];
            full.im[j] = samples[2 * j + 1];
        }
        bit_reverse_swap(&mut full, plan);
        fft1024::<false, false>(&mut full, plan);

        assert_eq!(fast.re, full.re);
        assert_eq!(fast.im, full.im);
    }

    #[test]
    fn simd_unpack_and_pack_are_bit_exact_with_scalar() {
        let plan = fft_plan();
        let mut rng = 0xDEAD_BEEF_1234_5678_u64;
        for round in 0..4 {
            let mut src = Spectrum::ZERO;
            let edge = [0.0f32, -0.0, 1.0, -1.0, f32::MAX, -f32::MAX, f32::INFINITY,
                f32::NEG_INFINITY, f32::MIN_POSITIVE, f32::from_bits(1),
                f32::from_bits(0x7fc0_1234)];
            for b in 0..CFFT_SIZE {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let v = ((rng >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0;
                if round == 0 {
                    src.re[b] = edge[b % edge.len()];
                    src.im[b] = edge[(b * 5 + 1) % edge.len()];
                } else {
                    src.re[b] = v;
                    src.im[b] = -v * 0.5;
                }
            }
            let mut expected = Spectrum::ZERO;
            r2c_unpack_at_level(&src, &mut expected, plan, super::super::fft_simd::Level::Scalar);
            for level in [
                super::super::fft_simd::Level::Sse2,
                super::super::fft_simd::Level::Avx2,
                super::super::fft_simd::Level::Avx512,
            ] {
                if !level.available() {
                    continue;
                }
                let mut got = Spectrum::ZERO;
                r2c_unpack_at_level(&src, &mut got, plan, level);
                assert_eq!(
                    got.re.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected.re.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "r2c re differs at round {round} level {level:?}"
                );
                assert_eq!(
                    got.im.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected.im.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "r2c im differs at round {round} level {level:?}"
                );
            }
            let mut expected_pack = expected.clone();
            c2r_pack_at_level(&mut expected_pack, plan, super::super::fft_simd::Level::Scalar);
            for level in [
                super::super::fft_simd::Level::Sse2,
                super::super::fft_simd::Level::Avx2,
                super::super::fft_simd::Level::Avx512,
            ] {
                if !level.available() {
                    continue;
                }
                let mut packed = expected.clone();
                c2r_pack_at_level(&mut packed, plan, level);
                assert_eq!(
                    packed.re.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected_pack.re.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "c2r re differs at round {round} level {level:?}"
                );
                assert_eq!(
                    packed.im.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected_pack.im.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "c2r im differs at round {round} level {level:?}"
                );
            }
        }
    }

    #[test]
    fn simd_fft_is_bit_exact_with_scalar() {
        let plan = fft_plan();
        let mut rng = 0xCAFE_1234_5678_9ABC_u64;
        let mut orig = Spectrum::ZERO;
        for b in 0..CFFT_SIZE {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            orig.re[b] = ((rng >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            orig.im[b] = ((rng >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0;
        }
        for (inverse, skip0) in [(false, false), (false, true), (true, false), (true, true)] {
            let run = |level: super::super::fft_simd::Level| -> (Vec<u32>, Vec<u32>) {
                let mut buf = Box::new(orig.clone());
                if skip0 {
                    if inverse {
                        fft1024_at_level::<true, true>(&mut buf, plan, level);
                    } else {
                        fft1024_at_level::<false, true>(&mut buf, plan, level);
                    }
                } else if inverse {
                    fft1024_at_level::<true, false>(&mut buf, plan, level);
                } else {
                    fft1024_at_level::<false, false>(&mut buf, plan, level);
                }
                (
                    buf.re.iter().map(|v| v.to_bits()).collect(),
                    buf.im.iter().map(|v| v.to_bits()).collect(),
                )
            };
            let expected = run(super::super::fft_simd::Level::Scalar);
            for level in [
                super::super::fft_simd::Level::Sse2,
                super::super::fft_simd::Level::Avx2,
                super::super::fft_simd::Level::Avx512,
            ] {
                if !level.available() {
                    continue;
                }
                assert_eq!(
                    run(level),
                    expected,
                    "fft bits differ inverse={inverse} skip0={skip0} level={level:?}"
                );
            }
        }
    }
}
