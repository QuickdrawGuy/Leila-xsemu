use std::sync::OnceLock;

use super::fft::{CFFT_HALF, CFFT_SIZE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum Level {
    Scalar,
    Sse2,
    Avx2,
    Avx512,
}

impl Level {
    pub(super) fn detect() -> Level {
        #[cfg(target_arch = "x86_64")]
        {
            static LEVEL: OnceLock<Level> = OnceLock::new();
            *LEVEL.get_or_init(|| {
                if leila_core::switch::off("LEILA_DSP_SIMD") {
                    tracing::info!("audio DSP: LEILA_DSP_SIMD=0, scalar convolution and FFT");
                    return Level::Scalar;
                }
                if std::arch::is_x86_feature_detected!("avx512f") {
                    Level::Avx512
                } else if std::arch::is_x86_feature_detected!("avx2") {
                    Level::Avx2
                } else {
                    Level::Sse2
                }
            })
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Level::Scalar
        }
    }

    pub(super) fn available(self) -> bool {
        match self {
            Level::Scalar => true,
            #[cfg(target_arch = "x86_64")]
            Level::Sse2 => true,
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => std::arch::is_x86_feature_detected!("avx2"),
            #[cfg(target_arch = "x86_64")]
            Level::Avx512 => std::arch::is_x86_feature_detected!("avx512f"),
            #[cfg(not(target_arch = "x86_64"))]
            _ => false,
        }
    }
}

macro_rules! define_butterfly {
    ($name:ident, $feature:literal, $width:expr, $load:ident, $store:ident, $mul:ident, $add:ident, $sub:ident) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feature)]
        unsafe fn $name(
            are: &mut [f32],
            aim: &mut [f32],
            bre: &mut [f32],
            bim: &mut [f32],
            wr: &[f32],
            wi: &[f32],
        ) {
            use std::arch::x86_64::*;
            let len = are
                .len()
                .min(aim.len())
                .min(bre.len())
                .min(bim.len())
                .min(wr.len())
                .min(wi.len());
            let mut k = 0usize;
            while k + $width <= len {
                unsafe {
                    let ar = $load(are.as_ptr().add(k));
                    let ai = $load(aim.as_ptr().add(k));
                    let br = $load(bre.as_ptr().add(k));
                    let bi = $load(bim.as_ptr().add(k));
                    let cr = $load(wr.as_ptr().add(k));
                    let ci = $load(wi.as_ptr().add(k));
                    let tr = $sub($mul(br, cr), $mul(bi, ci));
                    let ti = $add($mul(br, ci), $mul(bi, cr));
                    $store(are.as_mut_ptr().add(k), $add(ar, tr));
                    $store(aim.as_mut_ptr().add(k), $add(ai, ti));
                    $store(bre.as_mut_ptr().add(k), $sub(ar, tr));
                    $store(bim.as_mut_ptr().add(k), $sub(ai, ti));
                }
                k += $width;
            }
            while k < len {
                let (ar, ai) = (are[k], aim[k]);
                let (br, bi) = (bre[k], bim[k]);
                let (cr, ci) = (wr[k], wi[k]);
                let tr = br * cr - bi * ci;
                let ti = br * ci + bi * cr;
                are[k] = ar + tr;
                aim[k] = ai + ti;
                bre[k] = ar - tr;
                bim[k] = ai - ti;
                k += 1;
            }
        }
    };
}

define_butterfly!(
    butterfly_sse2,
    "sse2",
    4,
    _mm_loadu_ps,
    _mm_storeu_ps,
    _mm_mul_ps,
    _mm_add_ps,
    _mm_sub_ps
);
define_butterfly!(
    butterfly_avx2,
    "avx2",
    8,
    _mm256_loadu_ps,
    _mm256_storeu_ps,
    _mm256_mul_ps,
    _mm256_add_ps,
    _mm256_sub_ps
);
define_butterfly!(
    butterfly_avx512,
    "avx512f",
    16,
    _mm512_loadu_ps,
    _mm512_storeu_ps,
    _mm512_mul_ps,
    _mm512_add_ps,
    _mm512_sub_ps
);

#[allow(dead_code)]
fn butterfly_scalar(
    are: &mut [f32],
    aim: &mut [f32],
    bre: &mut [f32],
    bim: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    let len = are
        .len()
        .min(aim.len())
        .min(bre.len())
        .min(bim.len())
        .min(wr.len())
        .min(wi.len());
    for k in 0..len {
        let (ar, ai) = (are[k], aim[k]);
        let (br, bi) = (bre[k], bim[k]);
        let (cr, ci) = (wr[k], wi[k]);
        let tr = br * cr - bi * ci;
        let ti = br * ci + bi * cr;
        are[k] = ar + tr;
        aim[k] = ai + ti;
        bre[k] = ar - tr;
        bim[k] = ai - ti;
    }
}

pub(super) fn butterfly_stage(
    re: &mut [f32],
    im: &mut [f32],
    wr: &[f32],
    wi: &[f32],
    half: usize,
    level: Level,
) {
    let step = half << 1;
    let width = match level {
        Level::Scalar => 0,
        #[cfg(target_arch = "x86_64")]
        Level::Avx512 if half >= 16 => 16,
        #[cfg(target_arch = "x86_64")]
        Level::Avx2 if half >= 8 => 8,
        #[cfg(target_arch = "x86_64")]
        _ => 4,
        #[cfg(not(target_arch = "x86_64"))]
        _ => 0,
    };
    for (rc, ic) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
        let (are, bre) = rc.split_at_mut(half);
        let (aim, bim) = ic.split_at_mut(half);
        match width {
            #[cfg(target_arch = "x86_64")]
            16 => unsafe { butterfly_avx512(are, aim, bre, bim, wr, wi) },
            #[cfg(target_arch = "x86_64")]
            8 => unsafe { butterfly_avx2(are, aim, bre, bim, wr, wi) },
            #[cfg(target_arch = "x86_64")]
            4 => unsafe { butterfly_sse2(are, aim, bre, bim, wr, wi) },
            _ => butterfly_scalar(are, aim, bre, bim, wr, wi),
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn reverse_sse2(v: std::arch::x86_64::__m128) -> std::arch::x86_64::__m128 {
    std::arch::x86_64::_mm_shuffle_ps::<0x1B>(v, v)
}
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn reverse_avx2(v: std::arch::x86_64::__m256) -> std::arch::x86_64::__m256 {
    use std::arch::x86_64::*;
    _mm256_permutevar8x32_ps(v, _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0))
}
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn reverse_avx512(v: std::arch::x86_64::__m512) -> std::arch::x86_64::__m512 {
    use std::arch::x86_64::*;
    let idx = _mm512_set_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    _mm512_permutexvar_ps(idx, v)
}

macro_rules! define_r2c {
    ($name:ident, $feature:literal, $width:expr, $load:ident, $store:ident, $mul:ident, $add:ident, $sub:ident, $set1:ident, $rev:ident) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feature)]
        unsafe fn $name(
            sre: &[f32],
            sim: &[f32],
            dre: &mut [f32],
            dim: &mut [f32],
            twr: &[f32],
            twi: &[f32],
        ) {
            use std::arch::x86_64::*;
            const _: () = assert!(CFFT_HALF.is_multiple_of($width));
            let (sre, sim, twr, twi) = (sre.as_ptr(), sim.as_ptr(), twr.as_ptr(), twi.as_ptr());
            let (dre, dim) = (dre.as_mut_ptr(), dim.as_mut_ptr());
            let half = $set1(0.5);
            let mut k = 1usize;
            while k + $width <= CFFT_HALF {
                let nk_base = CFFT_SIZE - (k + $width - 1);
                unsafe {
                    let ar = $load(sre.add(k));
                    let ai = $load(sim.add(k));
                    let br = $rev($load(sre.add(nk_base)));
                    let bi = $rev($load(sim.add(nk_base)));
                    let er = $mul(half, $add(ar, br));
                    let ei = $mul(half, $sub(ai, bi));
                    let dr = $mul(half, $sub(ar, br));
                    let di = $mul(half, $add(ai, bi));
                    let tr = $load(twr.add(k));
                    let ti = $load(twi.add(k));
                    let pr = $sub($mul(tr, dr), $mul(ti, di));
                    let pi = $add($mul(tr, di), $mul(ti, dr));
                    $store(dre.add(k), $add(er, pr));
                    $store(dim.add(k), $add(ei, pi));
                    $store(dre.add(nk_base), $rev($sub(er, pr)));
                    $store(dim.add(nk_base), $rev($sub(pi, ei)));
                }
                k += $width;
            }
            while k < CFFT_HALF {
                let nk = CFFT_SIZE - k;
                unsafe {
                    let ar = *sre.add(k);
                    let ai = *sim.add(k);
                    let br = *sre.add(nk);
                    let bi = *sim.add(nk);
                    let er = 0.5 * (ar + br);
                    let ei = 0.5 * (ai - bi);
                    let dr = 0.5 * (ar - br);
                    let di = 0.5 * (ai + bi);
                    let (tr, ti) = (*twr.add(k), *twi.add(k));
                    let pr = tr * dr - ti * di;
                    let pi = tr * di + ti * dr;
                    *dre.add(k) = er + pr;
                    *dim.add(k) = ei + pi;
                    *dre.add(nk) = er - pr;
                    *dim.add(nk) = pi - ei;
                }
                k += 1;
            }
        }
    };
}

macro_rules! define_c2r {
    ($name:ident, $feature:literal, $width:expr, $load:ident, $store:ident, $mul:ident, $add:ident, $sub:ident, $rev:ident) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feature)]
        unsafe fn $name(re: &mut [f32], im: &mut [f32], twr: &[f32], twi: &[f32]) {
            use std::arch::x86_64::*;
            const _: () = assert!(CFFT_HALF.is_multiple_of($width));
            let (re, im, twr, twi) = (
                re.as_mut_ptr(),
                im.as_mut_ptr(),
                twr.as_ptr(),
                twi.as_ptr(),
            );
            let mut k = 1usize;
            while k + $width <= CFFT_HALF {
                let nk_base = CFFT_SIZE - (k + $width - 1);
                unsafe {
                    let ar = $load(re.add(k));
                    let ai = $load(im.add(k));
                    let br = $rev($load(re.add(nk_base)));
                    let bi = $rev($load(im.add(nk_base)));
                    let er = $add(ar, br);
                    let ei = $sub(ai, bi);
                    let dr = $sub(ar, br);
                    let di = $add(ai, bi);
                    let tr = $load(twr.add(k));
                    let ti = $load(twi.add(k));
                    let pr = $add($mul(tr, dr), $mul(ti, di));
                    let pi = $sub($mul(tr, di), $mul(ti, dr));
                    $store(re.add(k), $add(er, pr));
                    $store(im.add(k), $add(ei, pi));
                    $store(re.add(nk_base), $rev($sub(er, pr)));
                    $store(im.add(nk_base), $rev($sub(pi, ei)));
                }
                k += $width;
            }
            while k < CFFT_HALF {
                let nk = CFFT_SIZE - k;
                unsafe {
                    let ar = *re.add(k);
                    let ai = *im.add(k);
                    let br = *re.add(nk);
                    let bi = *im.add(nk);
                    let er = ar + br;
                    let ei = ai - bi;
                    let dr = ar - br;
                    let di = ai + bi;
                    let (tr, ti) = (*twr.add(k), *twi.add(k));
                    let pr = tr * dr + ti * di;
                    let pi = tr * di - ti * dr;
                    *re.add(k) = er + pr;
                    *im.add(k) = ei + pi;
                    *re.add(nk) = er - pr;
                    *im.add(nk) = pi - ei;
                }
                k += 1;
            }
        }
    };
}

define_r2c!(
    r2c_sse2,
    "sse2",
    4,
    _mm_loadu_ps,
    _mm_storeu_ps,
    _mm_mul_ps,
    _mm_add_ps,
    _mm_sub_ps,
    _mm_set1_ps,
    reverse_sse2
);
define_r2c!(
    r2c_avx2,
    "avx2",
    8,
    _mm256_loadu_ps,
    _mm256_storeu_ps,
    _mm256_mul_ps,
    _mm256_add_ps,
    _mm256_sub_ps,
    _mm256_set1_ps,
    reverse_avx2
);
define_r2c!(
    r2c_avx512,
    "avx512f",
    16,
    _mm512_loadu_ps,
    _mm512_storeu_ps,
    _mm512_mul_ps,
    _mm512_add_ps,
    _mm512_sub_ps,
    _mm512_set1_ps,
    reverse_avx512
);
define_c2r!(
    c2r_sse2,
    "sse2",
    4,
    _mm_loadu_ps,
    _mm_storeu_ps,
    _mm_mul_ps,
    _mm_add_ps,
    _mm_sub_ps,
    reverse_sse2
);
define_c2r!(
    c2r_avx2,
    "avx2",
    8,
    _mm256_loadu_ps,
    _mm256_storeu_ps,
    _mm256_mul_ps,
    _mm256_add_ps,
    _mm256_sub_ps,
    reverse_avx2
);
define_c2r!(
    c2r_avx512,
    "avx512f",
    16,
    _mm512_loadu_ps,
    _mm512_storeu_ps,
    _mm512_mul_ps,
    _mm512_add_ps,
    _mm512_sub_ps,
    reverse_avx512
);

pub(super) fn r2c_unpack(
    sre: &[f32],
    sim: &[f32],
    dre: &mut [f32],
    dim: &mut [f32],
    twr: &[f32],
    twi: &[f32],
    level: Level,
) {
    dre[0] = sre[0] + sim[0];
    dim[0] = 0.0;
    dre[CFFT_HALF] = sre[CFFT_HALF];
    dim[CFFT_HALF] = -sim[CFFT_HALF];
    match level {
        #[cfg(target_arch = "x86_64")]
        Level::Avx512 => unsafe { r2c_avx512(sre, sim, dre, dim, twr, twi) },
        #[cfg(target_arch = "x86_64")]
        Level::Avx2 => unsafe { r2c_avx2(sre, sim, dre, dim, twr, twi) },
        #[cfg(target_arch = "x86_64")]
        Level::Sse2 => unsafe { r2c_sse2(sre, sim, dre, dim, twr, twi) },
        _ => r2c_scalar(sre, sim, dre, dim, twr, twi),
    }
}

fn r2c_scalar(
    sre: &[f32],
    sim: &[f32],
    dre: &mut [f32],
    dim: &mut [f32],
    twr: &[f32],
    twi: &[f32],
) {
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (sre[k], sim[k]);
        let (br, bi) = (sre[nk], sim[nk]);
        let er = 0.5 * (ar + br);
        let ei = 0.5 * (ai - bi);
        let dr = 0.5 * (ar - br);
        let di = 0.5 * (ai + bi);
        let (tr, ti) = (twr[k], twi[k]);
        let pr = tr * dr - ti * di;
        let pi = tr * di + ti * dr;
        dre[k] = er + pr;
        dim[k] = ei + pi;
        dre[nk] = er - pr;
        dim[nk] = pi - ei;
    }
}

pub(super) fn c2r_pack(
    re: &mut [f32],
    im: &mut [f32],
    twr: &[f32],
    twi: &[f32],
    level: Level,
) {
    im[0] = re[0];
    re[CFFT_HALF] *= 2.0;
    im[CFFT_HALF] *= -2.0;
    match level {
        #[cfg(target_arch = "x86_64")]
        Level::Avx512 => unsafe { c2r_avx512(re, im, twr, twi) },
        #[cfg(target_arch = "x86_64")]
        Level::Avx2 => unsafe { c2r_avx2(re, im, twr, twi) },
        #[cfg(target_arch = "x86_64")]
        Level::Sse2 => unsafe { c2r_sse2(re, im, twr, twi) },
        _ => c2r_scalar(re, im, twr, twi),
    }
}

fn c2r_scalar(re: &mut [f32], im: &mut [f32], twr: &[f32], twi: &[f32]) {
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (re[k], im[k]);
        let (br, bi) = (re[nk], im[nk]);
        let er = ar + br;
        let ei = ai - bi;
        let dr = ar - br;
        let di = ai + bi;
        let (tr, ti) = (twr[k], twi[k]);
        let pr = tr * dr + ti * di;
        let pi = tr * di - ti * dr;
        re[k] = er + pr;
        im[k] = ei + pi;
        re[nk] = er - pr;
        im[nk] = pi - ei;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_f32(state: &mut u64) -> f32 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        ((*state >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0
    }

    #[test]
    fn simd_butterflies_are_bit_exact_with_scalar() {
        let mut rng = 0x0123_4567_89AB_CDEF_u64;
        for &half in &[4usize, 8, 16, 32, 64, 128, 256, 512] {
            for _ in 0..4 {
                let a: Vec<f32> = (0..2 * half).map(|_| next_f32(&mut rng)).collect();
                let wr: Vec<f32> = (0..half).map(|_| next_f32(&mut rng)).collect();
                let wi: Vec<f32> = (0..half).map(|_| next_f32(&mut rng)).collect();
                let mut scalar_re = [0.0f32; 1024];
                let mut scalar_im = [0.0f32; 1024];
                scalar_re[..2 * half].copy_from_slice(&a);
                scalar_im[..2 * half].copy_from_slice(&a);
                butterfly_stage(
                    &mut scalar_re[..2 * half],
                    &mut scalar_im[..2 * half],
                    &wr,
                    &wi,
                    half,
                    Level::Scalar,
                );
                for level in [Level::Sse2, Level::Avx2, Level::Avx512] {
                    if !level.available() {
                        continue;
                    }
                    let mut re = [0.0f32; 1024];
                    let mut im = [0.0f32; 1024];
                    re[..2 * half].copy_from_slice(&a);
                    im[..2 * half].copy_from_slice(&a);
                    butterfly_stage(
                        &mut re[..2 * half],
                        &mut im[..2 * half],
                        &wr,
                        &wi,
                        half,
                        level,
                    );
                    assert_eq!(
                        re[..2 * half].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        scalar_re[..2 * half].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "re bits differ at half={half} level={level:?}"
                    );
                    assert_eq!(
                        im[..2 * half].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        scalar_im[..2 * half].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                        "im bits differ at half={half} level={level:?}"
                    );
                }
            }
        }
    }
}
