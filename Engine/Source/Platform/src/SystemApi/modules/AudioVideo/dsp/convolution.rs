use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::fft::{
    CFFT_HALF, FFT_SIZE, HALF_BINS, IFFT_SCALE, Spectrum, bit_reverse_swap, c2r_pack_at_level,
    fft_plan, fft1024_at_level, pack_zero_padded_input, r2c_unpack_at_level,
};
use super::fft_simd::{self, Level};
use super::{BLOCK_SIZE, CONVOLUTION, StreamDesc};
use crate::modules::soundlean::{self, DSP_BLOCKS, DSP_LEFT_OUT, DSP_PARTITIONS, DSP_SHARED, count};

const IR_SENTINEL: u32 = 0xFFFF_ACE1;

fn nan_silence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSP_NAN_SILENCE"))
}

const SILENCE: f32 = 1e-4;

fn skip_silence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSP_SKIP_SILENCE"))
}

static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[inline(always)]
fn ring_slot(head: usize, len: usize, delay: usize) -> usize {
    debug_assert!(head < len && delay < len);
    if head >= delay {
        head - delay
    } else {
        head + len - delay
    }
}

#[inline(always)]
fn ring_next(head: usize, len: usize) -> usize {
    debug_assert!(head < len);
    if head + 1 == len { 0 } else { head + 1 }
}

#[inline]
fn cmul_init_scalar(dst: &mut Spectrum, x: &Spectrum, h: &Spectrum) {
    for b in 0..HALF_BINS {
        dst.re[b] = x.re[b] * h.re[b] - x.im[b] * h.im[b];
        dst.im[b] = x.re[b] * h.im[b] + x.im[b] * h.re[b];
    }
}

#[inline]
fn cmac_accumulate_scalar(dst: &mut Spectrum, x: &Spectrum, h: &Spectrum) {
    for b in 0..HALF_BINS {
        dst.re[b] += x.re[b] * h.re[b] - x.im[b] * h.im[b];
        dst.im[b] += x.re[b] * h.im[b] + x.im[b] * h.re[b];
    }
}

macro_rules! define_complex_mac {
    ($init:ident, $accum:ident, $feature:literal, $width:expr, $load:ident, $store:ident, $mul:ident, $add:ident, $sub:ident) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feature)]
        unsafe fn $init(dst: &mut Spectrum, x: &Spectrum, h: &Spectrum) {
            use std::arch::x86_64::*;
            const _: () = assert!(HALF_BINS.is_multiple_of($width));
            let mut i = 0usize;
            while i < HALF_BINS {
                unsafe {
                    let xr = $load(x.re.as_ptr().add(i));
                    let xi = $load(x.im.as_ptr().add(i));
                    let hr = $load(h.re.as_ptr().add(i));
                    let hi = $load(h.im.as_ptr().add(i));
                    let re = $sub($mul(xr, hr), $mul(xi, hi));
                    let im = $add($mul(xr, hi), $mul(xi, hr));
                    $store(dst.re.as_mut_ptr().add(i), re);
                    $store(dst.im.as_mut_ptr().add(i), im);
                }
                i += $width;
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = $feature)]
        unsafe fn $accum(dst: &mut Spectrum, x: &Spectrum, h: &Spectrum) {
            use std::arch::x86_64::*;
            const _: () = assert!(HALF_BINS.is_multiple_of($width));
            let mut i = 0usize;
            while i < HALF_BINS {
                unsafe {
                    let ar = $load(dst.re.as_ptr().add(i));
                    let ai = $load(dst.im.as_ptr().add(i));
                    let xr = $load(x.re.as_ptr().add(i));
                    let xi = $load(x.im.as_ptr().add(i));
                    let hr = $load(h.re.as_ptr().add(i));
                    let hi = $load(h.im.as_ptr().add(i));
                    let dr = $sub($mul(xr, hr), $mul(xi, hi));
                    let di = $add($mul(xr, hi), $mul(xi, hr));
                    $store(dst.re.as_mut_ptr().add(i), $add(ar, dr));
                    $store(dst.im.as_mut_ptr().add(i), $add(ai, di));
                }
                i += $width;
            }
        }
    };
}

define_complex_mac!(
    cmul_init_sse2,
    cmac_accumulate_sse2,
    "sse2",
    4,
    _mm_loadu_ps,
    _mm_storeu_ps,
    _mm_mul_ps,
    _mm_add_ps,
    _mm_sub_ps
);
define_complex_mac!(
    cmul_init_avx2,
    cmac_accumulate_avx2,
    "avx2",
    8,
    _mm256_loadu_ps,
    _mm256_storeu_ps,
    _mm256_mul_ps,
    _mm256_add_ps,
    _mm256_sub_ps
);
define_complex_mac!(
    cmul_init_avx512,
    cmac_accumulate_avx512,
    "avx512f",
    16,
    _mm512_loadu_ps,
    _mm512_storeu_ps,
    _mm512_mul_ps,
    _mm512_add_ps,
    _mm512_sub_ps
);

struct Response {
    partitions: Vec<Spectrum>,
    finite: bool,
}

static RESPONSES: Mutex<Vec<Weak<Response>>> = Mutex::new(Vec::new());

impl Response {
    fn new(floats: &[f32]) -> Self {
        let partitions = floats
            .chunks_exact(FFT_SIZE)
            .map(|part| {
                let mut spec = Spectrum::ZERO;
                for b in 0..HALF_BINS {
                    spec.re[b] = part[2 * b];
                    spec.im[b] = part[2 * b + 1];
                }
                spec
            })
            .collect();
        Self { partitions, finite: floats.iter().all(|f| f.is_finite()) }
    }

    fn is(&self, floats: &[f32]) -> bool {
        self.partitions.len() * FFT_SIZE == floats.len()
            && self.partitions.iter().zip(floats.chunks_exact(FFT_SIZE)).all(|(spec, part)| {
                (0..HALF_BINS).all(|b| {
                    spec.re[b].to_bits() == part[2 * b].to_bits() && spec.im[b].to_bits() == part[2 * b + 1].to_bits()
                })
            })
    }

    fn shared(floats: &[f32]) -> Arc<Self> {
        let mut all = RESPONSES.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|r| r.strong_count() != 0);
        if let Some(same) = all.iter().filter_map(Weak::upgrade).find(|r| r.is(floats)) {
            count(&DSP_SHARED, 1);
            return same;
        }
        let new = Arc::new(Self::new(floats));
        all.push(Arc::downgrade(&new));
        new
    }
}

const ZERO_BINS: usize = 64;

fn zero_bins(spec: &Spectrum) -> Option<([u16; ZERO_BINS], usize)> {
    let (mut bins, mut n) = ([0u16; ZERO_BINS], 0);
    for at in (0..HALF_BINS).step_by(16) {
        let (re, im) = (&spec.re[at..at + 16], &spec.im[at..at + 16]);
        if !re.iter().zip(im).fold(false, |any, (&r, &i)| any | (r == 0.0) | (i == 0.0)) {
            continue;
        }
        for b in 0..16 {
            if re[b] == 0.0 || im[b] == 0.0 {
                if n == ZERO_BINS {
                    return None;
                }
                bins[n] = (at + b) as u16;
                n += 1;
            }
        }
    }
    Some((bins, n))
}

pub(super) struct ConvolutionState {
    own: Arc<Response>,
    lean: Arc<Response>,
    num_partitions: usize,
    quiet: Vec<bool>,
    still: usize,
    still_out: Option<Box<Spectrum>>,
    ring: Vec<Spectrum>,
    ring_head: usize,
    fft_buf: Box<Spectrum>,
    silent_blocks: usize,
}

impl ConvolutionState {
    pub(super) fn from_desc(desc: &StreamDesc) -> Option<Self> {
        let (kind, frames, channels, ir_floats, ir) = (
            desc.kind,
            desc.frames,
            desc.channels,
            desc.ir_floats,
            desc.ir,
        );
        if kind != CONVOLUTION || channels != 1 || frames != BLOCK_SIZE as u32 || ir.is_null() {
            return None;
        }
        let mut num_partitions = (ir_floats as usize) / FFT_SIZE;
        if num_partitions == 0 {
            return None;
        }
        debug_assert!(ir.is_aligned());
        let ir_slice = unsafe { std::slice::from_raw_parts(ir, num_partitions * FFT_SIZE) };
        if ir_slice[(num_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            num_partitions -= 1;
        }
        if num_partitions == 0 {
            return None;
        }
        let floats = &ir_slice[..num_partitions * FFT_SIZE];
        let (own, lean) = if soundlean::always() {
            let one = Response::shared(floats);
            (one.clone(), one)
        } else if soundlean::possible() {
            (Arc::new(Response::new(floats)), Response::shared(floats))
        } else {
            let one = Arc::new(Response::new(floats));
            (one.clone(), one)
        };
        Some(Self {
            own,
            lean,
            num_partitions,
            quiet: vec![true; num_partitions],
            still: 0,
            still_out: None,
            ring: vec![Spectrum::ZERO; num_partitions],
            ring_head: 0,
            fft_buf: Box::new(Spectrum::ZERO),
            silent_blocks: 0,
        })
    }

    pub(super) fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
        self.process_impl(
            input,
            output,
            gains,
            fft_simd::Level::detect(),
            nan_silence(),
            skip_silence(),
            soundlean::on(),
        );
    }

    #[cfg(test)]
    fn process_at_level(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        level: Level,
    ) {
        self.process_impl(input, output, gains, level, false, false, false);
    }

    #[cfg(test)]
    fn process_with_options(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        level: Level,
        sanitize: bool,
    ) {
        self.process_impl(input, output, gains, level, sanitize, false, false);
    }

    #[cfg(test)]
    fn process_with(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2], skip_quiet: bool) {
        self.process_impl(input, output, gains, Level::Scalar, false, skip_quiet, false);
    }

    fn process_impl(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        level: Level,
        sanitize: bool,
        skip_quiet: bool,
        lean: bool,
    ) {
        debug_assert!(level.available());
        let input: &[f32; BLOCK_SIZE] = input[..BLOCK_SIZE].try_into().unwrap();
        let output: &mut [f32; BLOCK_SIZE] = (&mut output[..BLOCK_SIZE]).try_into().unwrap();

        let clean = if sanitize {
            let mut clean = [0.0f32; BLOCK_SIZE];
            for (c, &s) in clean.iter_mut().zip(input) {
                *c = if s.is_finite() { s } else { 0.0 };
            }
            Some(clean)
        } else {
            None
        };
        let input: &[f32; BLOCK_SIZE] = match &clean {
            Some(clean) => clean,
            None => input,
        };

        if skip_quiet {
            let quiet = input.iter().all(|s| s.is_finite() && s.abs() < SILENCE);
            if quiet {
                self.silent_blocks += 1;
                if self.silent_blocks > self.num_partitions {
                    self.ring[self.ring_head] = Spectrum::ZERO;
                    self.quiet[self.ring_head] = true;
                    self.still = 0;
                    self.ring_head = ring_next(self.ring_head, self.num_partitions);
                    output.fill(0.0);
                    SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return;
                }
            } else {
                self.silent_blocks = 0;
            }
        } else {
            self.silent_blocks = 0;
        }

        let n = self.num_partitions;
        let head = self.ring_head;
        let quiet = input.iter().all(|s| s.to_bits() << 1 == 0);
        if quiet && input.iter().all(|s| s.to_bits() == 0) {
            self.still = (self.still + 1).min(n + 1);
        } else {
            self.still = 0;
            self.still_out = None;
        }
        if lean {
            count(&DSP_BLOCKS, 1);
            count(&DSP_PARTITIONS, n);
        }
        if lean && self.still > n
            && let Some(out) = &self.still_out
        {
            self.ring_head = ring_next(head, n);
            count(&DSP_LEFT_OUT, n);
            give(out, output, gains);
            return;
        }

        let plan = fft_plan();
        pack_zero_padded_input(input, &mut self.fft_buf, plan);
        fft1024_at_level::<false, true>(&mut self.fft_buf, plan, level);
        r2c_unpack_at_level(&self.fft_buf, &mut self.ring[head], plan, level);
        self.quiet[head] = quiet;

        if !(lean && self.sum_heard(level)) {
            let response = if lean { &self.lean } else { &self.own };
            sum(&mut self.fft_buf, &self.ring, &response.partitions, head, level);
        }
        self.ring_head = ring_next(head, n);

        c2r_pack_at_level(&mut self.fft_buf, plan, level);
        bit_reverse_swap(&mut self.fft_buf, plan);
        fft1024_at_level::<true, false>(&mut self.fft_buf, plan, level);

        if self.still >= n && self.still_out.is_none() {
            self.still_out = Some(self.fft_buf.clone());
        }
        give(&self.fft_buf, output, gains);
    }

    fn sum_heard(&mut self, level: Level) -> bool {
        let (n, head) = (self.num_partitions, self.ring_head);
        let left_out = self.quiet.iter().filter(|&&q| q).count();
        if left_out == 0 || left_out == n || !self.lean.finite {
            return false;
        }
        let (ring, ir) = (&self.ring, &self.lean.partitions);
        let mut first = true;
        for k in 0..n {
            let slot = ring_slot(head, n, k);
            if !self.quiet[slot] {
                term(&mut self.fft_buf, &ring[slot], &ir[k], first, level);
                first = false;
            }
        }
        let Some((bins, zeros)) = zero_bins(&self.fft_buf) else { return false };
        for &b in &bins[..zeros] {
            let b = usize::from(b);
            for k in 0..n {
                let (x, h) = (&ring[ring_slot(head, n, k)], &ir[k]);
                let re = x.re[b] * h.re[b] - x.im[b] * h.im[b];
                let im = x.re[b] * h.im[b] + x.im[b] * h.re[b];
                if k == 0 {
                    (self.fft_buf.re[b], self.fft_buf.im[b]) = (re, im);
                } else {
                    self.fft_buf.re[b] += re;
                    self.fft_buf.im[b] += im;
                }
            }
        }
        count(&DSP_LEFT_OUT, left_out);
        true
    }
}

#[inline(always)]
fn term(dst: &mut Spectrum, x: &Spectrum, h: &Spectrum, first: bool, level: Level) {
    match level {
        #[cfg(target_arch = "x86_64")]
        Level::Avx512 => unsafe { if first { cmul_init_avx512(dst, x, h) } else { cmac_accumulate_avx512(dst, x, h) } },
        #[cfg(target_arch = "x86_64")]
        Level::Avx2 => unsafe { if first { cmul_init_avx2(dst, x, h) } else { cmac_accumulate_avx2(dst, x, h) } },
        #[cfg(target_arch = "x86_64")]
        Level::Sse2 => unsafe { if first { cmul_init_sse2(dst, x, h) } else { cmac_accumulate_sse2(dst, x, h) } },
        _ => if first { cmul_init_scalar(dst, x, h) } else { cmac_accumulate_scalar(dst, x, h) },
    }
}

fn give(block: &Spectrum, output: &mut [f32; BLOCK_SIZE], gains: [f32; 2]) {
    let gain_start = gains[0];
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for j in 0..CFFT_HALF {
        let i0 = 2 * j;
        let i1 = i0 + 1;
        let g0 = gain_start + gain_step * (i0 as f32);
        let g1 = gain_start + gain_step * (i1 as f32);
        output[i0] = block.re[CFFT_HALF + j] * IFFT_SCALE * g0;
        output[i1] = block.im[CFFT_HALF + j] * IFFT_SCALE * g1;
    }
}

fn sum(dst: &mut Spectrum, ring: &[Spectrum], ir: &[Spectrum], head: usize, level: Level) {
    let n = ir.len();
    match level {
        #[cfg(target_arch = "x86_64")]
        Level::Avx512 => unsafe {
            cmul_init_avx512(dst, &ring[head], &ir[0]);
            for k in 1..n {
                let x_part = &ring[ring_slot(head, n, k)];
                let ir_part = &ir[k];
                cmac_accumulate_avx512(dst, x_part, ir_part);
            }
        },
        #[cfg(target_arch = "x86_64")]
        Level::Avx2 => unsafe {
            cmul_init_avx2(dst, &ring[head], &ir[0]);
            for k in 1..n {
                let x_part = &ring[ring_slot(head, n, k)];
                let ir_part = &ir[k];
                cmac_accumulate_avx2(dst, x_part, ir_part);
            }
        },
        #[cfg(target_arch = "x86_64")]
        Level::Sse2 => unsafe {
            cmul_init_sse2(dst, &ring[head], &ir[0]);
            for k in 1..n {
                let x_part = &ring[ring_slot(head, n, k)];
                let ir_part = &ir[k];
                cmac_accumulate_sse2(dst, x_part, ir_part);
            }
        },
        _ => {
            cmul_init_scalar(dst, &ring[head], &ir[0]);
            for k in 1..n {
                let x_part = &ring[ring_slot(head, n, k)];
                let ir_part = &ir[k];
                cmac_accumulate_scalar(dst, x_part, ir_part);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use crate::modules::dsp::test_desc;

    fn simd_levels() -> Vec<Level> {
        [Level::Scalar, Level::Sse2, Level::Avx2, Level::Avx512]
            .into_iter()
            .filter(|l| l.available())
            .collect()
    }

    #[test]
    fn simd_complex_mac_helpers_are_bit_exact_with_scalar() {
        let mut rng = 0x0F0E_0D0C_0B0A_0908_u64;
        let edge = [0.0f32, -0.0, 1.0, -1.0, 0.5, f32::MIN_POSITIVE, f32::from_bits(1),
            -f32::from_bits(1), f32::MAX, -f32::MAX, f32::INFINITY, f32::NEG_INFINITY,
            f32::from_bits(0x7fc0_1234), f32::from_bits(0x7f80_5678)];
        for round in 0..4 {
            let mut x = Spectrum::ZERO;
            let mut h = Spectrum::ZERO;
            let mut x2 = Spectrum::ZERO;
            let mut h2 = Spectrum::ZERO;
            for b in 0..HALF_BINS {
                if round == 0 {
                    let pick = |i: usize| edge[(i * 7 + b) % edge.len()];
                    x.re[b] = pick(0);
                    x.im[b] = pick(1);
                    h.re[b] = pick(2);
                    h.im[b] = pick(3);
                    x2.re[b] = pick(4);
                    x2.im[b] = pick(5);
                    h2.re[b] = pick(6);
                    h2.im[b] = pick(7);
                } else {
                    x.re[b] = next_rand_f32(&mut rng);
                    x.im[b] = next_rand_f32(&mut rng);
                    h.re[b] = next_rand_f32(&mut rng);
                    h.im[b] = next_rand_f32(&mut rng);
                    x2.re[b] = next_rand_f32(&mut rng);
                    x2.im[b] = next_rand_f32(&mut rng);
                    h2.re[b] = next_rand_f32(&mut rng);
                    h2.im[b] = next_rand_f32(&mut rng);
                }
            }
            let mut expected = Spectrum::ZERO;
            cmul_init_scalar(&mut expected, &x, &h);
            cmac_accumulate_scalar(&mut expected, &x2, &h2);
            for level in simd_levels() {
                let mut got = Spectrum::ZERO;
                unsafe {
                    match level {
                        Level::Sse2 => {
                            cmul_init_sse2(&mut got, &x, &h);
                            cmac_accumulate_sse2(&mut got, &x2, &h2);
                        }
                        Level::Avx2 => {
                            cmul_init_avx2(&mut got, &x, &h);
                            cmac_accumulate_avx2(&mut got, &x2, &h2);
                        }
                        Level::Avx512 => {
                            cmul_init_avx512(&mut got, &x, &h);
                            cmac_accumulate_avx512(&mut got, &x2, &h2);
                        }
                        Level::Scalar => {
                            cmul_init_scalar(&mut got, &x, &h);
                            cmac_accumulate_scalar(&mut got, &x2, &h2);
                        }
                    }
                }
                for b in 0..HALF_BINS {
                    assert_eq!(got.re[b].to_bits(), expected.re[b].to_bits(),
                        "re differs at round {round} bin {b} level {level:?}");
                    assert_eq!(got.im[b].to_bits(), expected.im[b].to_bits(),
                        "im differs at round {round} bin {b} level {level:?}");
                }
            }
        }
    }

    #[test]
    fn simd_convolution_is_bit_exact_with_scalar() {
        let mut rng = 0x1357_9BDF_2468_ACE0_u64;
        for &num_partitions in &[1usize, 2, 7, 32] {
            let ir = make_random_ir(num_partitions, 0xABCD_0000 + num_partitions as u64);
            let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut inputs = Vec::new();
            for block in 0..(num_partitions * 2 + 4) {
                let mut input = vec![0.0f32; BLOCK_SIZE];
                for s in &mut input {
                    *s = next_rand_f32(&mut rng);
                }
                if block == 3 {
                    input[17] = f32::NAN;
                    input[600] = f32::from_bits(0x7f80_0001);
                }
                inputs.push(input);
            }
            let mut expected = Vec::new();
            {
                let mut conv = ConvolutionState::from_desc(&desc).expect("convolution");
                let mut out = vec![0.0f32; BLOCK_SIZE];
                for (block, input) in inputs.iter().enumerate() {
                    let gains = [[1.0, 1.0], [0.25, 0.75], [-0.5, 1.25]][block % 3];
                    conv.process_at_level(input, &mut out, gains, Level::Scalar);
                    expected.extend(out.iter().map(|v| v.to_bits()));
                }
            }
            for level in simd_levels() {
                if level == Level::Scalar {
                    continue;
                }
                let mut conv = ConvolutionState::from_desc(&desc).expect("convolution");
                let mut out = vec![0.0f32; BLOCK_SIZE];
                for (block, input) in inputs.iter().enumerate() {
                    let gains = [[1.0, 1.0], [0.25, 0.75], [-0.5, 1.25]][block % 3];
                    conv.process_at_level(input, &mut out, gains, level);
                    let got: Vec<u32> = out.iter().map(|v| v.to_bits()).collect();
                    let want = &expected[block * BLOCK_SIZE..(block + 1) * BLOCK_SIZE];
                    assert!(got == want, "partitions={num_partitions} block={block} level={level:?} differs from scalar");
                }
            }
        }
    }

    #[test]
    fn non_finite_input_is_silence_when_enabled() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[2 * 4] = 1.0;
        ir[FFT_SIZE + 2 * 7] = 0.5;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut dirty = ConvolutionState::from_desc(&desc).unwrap();
        let mut clean = ConvolutionState::from_desc(&desc).unwrap();
        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        input[100] = 0.25;
        let mut bad = input.clone();
        bad[7] = f32::NAN;
        bad[8] = f32::INFINITY;
        bad[9] = f32::NEG_INFINITY;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let (mut a, mut b) = (vec![0.0f32; BLOCK_SIZE], vec![0.0f32; BLOCK_SIZE]);
        for block in 0..3 {
            let (d, c) = if block == 0 {
                (&bad, &input)
            } else {
                (&zeros, &zeros)
            };
            dirty.process_with_options(d, &mut a, [1.0, 1.0], Level::Scalar, true);
            clean.process_with_options(c, &mut b, [1.0, 1.0], Level::Scalar, false);
            assert!(a.iter().all(|s| s.is_finite()), "block {block}: not finite");
            assert!(
                a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()),
                "block {block}: sanitized differs from silence"
            );
        }
        let mut raw = ConvolutionState::from_desc(&desc).unwrap();
        raw.process_with_options(&bad, &mut a, [1.0, 1.0], Level::Scalar, false);
        assert!(a.iter().any(|s| !s.is_finite()));
    }

    #[test]
    fn silence_skip_matches_full_convolution_through_the_tail() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[2 * 4] = 1.0;
        ir[FFT_SIZE + 2 * 8] = 0.5;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut full = ConvolutionState::from_desc(&desc).expect("two partitions");
        let mut fast = ConvolutionState::from_desc(&desc).expect("two partitions");
        let mut loud = vec![0.0f32; BLOCK_SIZE];
        loud[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let (mut expected, mut got) = (vec![0.0f32; BLOCK_SIZE], vec![0.0f32; BLOCK_SIZE]);
        let before = SKIPPED.load(std::sync::atomic::Ordering::Relaxed);
        for block in 0..10 {
            let (input, skip) = if block == 0 { (&loud, false) } else { (&zeros, true) };
            full.process_with(input, &mut expected, [0.5, 1.0], false);
            fast.process_with(input, &mut got, [0.5, 1.0], skip);
            assert_eq!(expected, got, "block {block} must match the full convolution");
        }
        let skipped = SKIPPED.load(std::sync::atomic::Ordering::Relaxed) - before;
        assert_eq!(skipped, 7, "only blocks after the quiet ring may be skipped");
        assert!(got.iter().all(|&s| s == 0.0));
    }

    fn assert_lean_is_the_same(ir: &[f32], blocks: &[Vec<f32>], level: Level, what: &str) {
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, ir);
        let mut full = ConvolutionState::from_desc(&desc).unwrap();
        let mut lean = ConvolutionState::from_desc(&desc).unwrap();
        let mut turned = ConvolutionState::from_desc(&desc).unwrap();
        let mut rng = 0x5151_u64;
        for (at, input) in blocks.iter().enumerate() {
            let gains = [next_rand_f32(&mut rng), next_rand_f32(&mut rng)];
            let [mut a, mut b, mut c] = [const { [1.0f32; BLOCK_SIZE] }; 3];
            full.process_impl(input, &mut a, gains, level, false, false, false);
            lean.process_impl(input, &mut b, gains, level, false, false, true);
            turned.process_impl(input, &mut c, gains, level, false, false, at % 5 < 2);
            for i in 0..BLOCK_SIZE {
                assert_eq!(a[i].to_bits(), b[i].to_bits(), "{what}: block {at} sample {i} {level:?}");
                assert_eq!(a[i].to_bits(), c[i].to_bits(), "{what}, turned: block {at} sample {i} {level:?}");
            }
        }
    }

    #[test]
    fn passing_over_blocks_of_zeros_gives_the_same_bits() {
        let left_out = DSP_LEFT_OUT.load(std::sync::atomic::Ordering::Relaxed);
        for n in [1usize, 2, 3, 7, 20] {
            let random = make_random_ir(n, 77 + n as u64);
            let mut holes = random.clone();
            for (i, h) in holes.iter_mut().enumerate() {
                match i % 7 {
                    0 => *h = 0.0,
                    1 => *h = -0.0,
                    2 => *h *= 1e-38,
                    _ => {}
                }
            }
            holes[FFT_SIZE * (n - 1)..].fill(-0.0);
            let mut broken = random.clone();
            broken[5] = f32::INFINITY;
            broken[FFT_SIZE * n - 9] = f32::NAN;
            let mut rng = 0xC0FFEE_u64 + n as u64;
            let mut blocks = vec![vec![0.0f32; BLOCK_SIZE]; 2];
            for i in 0..6 * n + 12 {
                blocks.push(match i % 6 {
                    0 | 3 => (0..BLOCK_SIZE).map(|_| next_rand_f32(&mut rng)).collect(),
                    1 => vec![-0.0; BLOCK_SIZE],
                    2 => (0..BLOCK_SIZE).map(|j| if j == 700 { 1e-40 } else { 0.0 }).collect(),
                    _ => vec![0.0; BLOCK_SIZE],
                });
            }
            blocks.extend(vec![vec![0.0; BLOCK_SIZE]; 2 * n + 4]);
            blocks.push((0..BLOCK_SIZE).map(|_| next_rand_f32(&mut rng)).collect());
            blocks.extend(vec![vec![0.0; BLOCK_SIZE]; n + 3]);
            blocks.push((0..BLOCK_SIZE).map(|j| if j == 3 { f32::NAN } else { 0.0 }).collect());
            blocks.extend(vec![vec![0.0; BLOCK_SIZE]; n + 3]);
            for level in simd_levels() {
                for (ir, what) in [(&random, "random"), (&holes, "zeros"), (&broken, "not finite")] {
                    assert_lean_is_the_same(ir, &blocks, level, what);
                    std::thread::scope(|s| {
                        s.spawn(|| {
                            #[cfg(target_arch = "x86_64")]
                            #[allow(deprecated)]
                            unsafe {
                                use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
                                _mm_setcsr(_mm_getcsr() | 0x8040);
                            }
                            assert_lean_is_the_same(ir, &blocks, level, what);
                        });
                    });
                }
            }
        }
        assert!(DSP_LEFT_OUT.load(std::sync::atomic::Ordering::Relaxed) > left_out + 1000);
    }

    #[test]
    fn streams_of_one_response_share_it_and_no_other() {
        let ir = make_random_ir(5, 0xFEED_0001);
        let mut other = ir.clone();
        *other.last_mut().unwrap() += 1.0;
        let first = Response::shared(&ir);
        assert!(Arc::ptr_eq(&first, &Response::shared(&ir.clone())));
        let changed = Response::shared(&other);
        assert!(!Arc::ptr_eq(&first, &changed));
        assert!(!Arc::ptr_eq(&first, &Response::shared(&ir[..4 * FFT_SIZE])));
        let (plus, minus) = (Response::shared(&[0.0; FFT_SIZE]), Response::shared(&[-0.0; FFT_SIZE]));
        assert!(!Arc::ptr_eq(&plus, &minus));
        let gone = Arc::downgrade(&changed);
        drop(changed);
        assert!(gone.upgrade().is_none());
        assert!(Arc::ptr_eq(&first, &Response::shared(&ir)));
    }

    #[test]
    #[ignore = "a measurement"]
    fn sound_bench() {
        use std::hint::black_box;
        const N: usize = 77;
        const STREAMS: usize = 8;
        let level = Level::detect();
        let irs = [make_random_ir(N, 1), make_random_ir(N, 2)];
        let mut rng = 9u64;
        let input: Vec<f32> = (0..BLOCK_SIZE).map(|_| next_rand_f32(&mut rng)).collect();
        let mut other = vec![1u8; 64 << 20];
        for quiet in [false, true] {
            for shared in [false, true] {
                let mut streams: Vec<_> = (0..STREAMS)
                    .map(|s| {
                        let ir = &irs[s / 4];
                        let mut state =
                            ConvolutionState::from_desc(&test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, ir)).unwrap();
                        if shared {
                            state.lean = Response::shared(ir);
                            state.own = state.lean.clone();
                        }
                        state
                    })
                    .collect();
                let mut kept: Vec<_> = streams.iter().map(|s| Arc::as_ptr(&s.lean)).collect();
                kept.sort_unstable();
                kept.dedup();
                let bytes = (STREAMS + kept.len()) * N * size_of::<Spectrum>();
                let zeros = vec![0.0f32; BLOCK_SIZE];
                let mut out = vec![0.0f32; BLOCK_SIZE];
                let mut times = Vec::new();
                for round in 0..200 {
                    other.iter_mut().step_by(64).for_each(|b| *b = b.wrapping_add(1));
                    black_box(&other);
                    let since = std::time::Instant::now();
                    for (s, stream) in streams.iter_mut().enumerate() {
                        let x = if quiet && s % 2 == 1 { &zeros } else { &input };
                        stream.process_impl(x, &mut out, [1.0, 1.0], level, false, false, shared);
                        black_box(&out);
                    }
                    if round >= 100 {
                        times.push(since.elapsed().as_secs_f64() * 1e6);
                    }
                }
                times.sort_by(f64::total_cmp);
                println!(
                    "{STREAMS} streams of {N}, half without sound {quiet}, lean {shared}: {:.1} MB held, {:.0} us a tick",
                    bytes as f64 / 1e6,
                    times[times.len() / 2]
                );
            }
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("mono 1024 convolution");

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: got {sample}, expected {expected}"
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("1 valid partition remains");
        assert_eq!(conv.num_partitions, 1);

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; FFT_SIZE];
        only_sentinel[0] = f32::from_bits(IR_SENTINEL);
        let empty_desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &only_sentinel);
        assert!(ConvolutionState::from_desc(&empty_desc).is_none());
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("2-partition convolution");

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos() * IFFT_SCALE;
            assert!(
                (sample - expected).abs() < 1e-5,
                "delayed sample {i}: got {sample}, expected {expected}"
            );
        }

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));
    }

    struct RefFftPlan {
        bit_rev: [u16; FFT_SIZE],
        fwd_re: Vec<f32>,
        fwd_im: Vec<f32>,
        inv_re: Vec<f32>,
        inv_im: Vec<f32>,
    }

    fn ref_fft_plan() -> &'static RefFftPlan {
        static PLAN: OnceLock<RefFftPlan> = OnceLock::new();
        PLAN.get_or_init(|| {
            const REF_LOG2: u32 = FFT_SIZE.trailing_zeros();
            let mut bit_rev = [0u16; FFT_SIZE];
            let shift = u16::BITS - REF_LOG2;
            for (i, slot) in bit_rev.iter_mut().enumerate() {
                *slot = (i as u16).reverse_bits() >> shift;
            }
            let mut fwd_re = Vec::with_capacity(FFT_SIZE - 1);
            let mut fwd_im = Vec::with_capacity(FFT_SIZE - 1);
            let mut inv_re = Vec::with_capacity(FFT_SIZE - 1);
            let mut inv_im = Vec::with_capacity(FFT_SIZE - 1);
            for stage in 0..REF_LOG2 {
                let half = 1usize << stage;
                let len = (half << 1) as f64;
                for k in 0..half {
                    let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                    let (sin, cos) = angle.sin_cos();
                    let (c, s) = (cos as f32, sin as f32);
                    fwd_re.push(c);
                    fwd_im.push(-s);
                    inv_re.push(c);
                    inv_im.push(s);
                }
            }
            RefFftPlan {
                bit_rev,
                fwd_re,
                fwd_im,
                inv_re,
                inv_im,
            }
        })
    }

    #[inline(always)]
    fn ref_fft_butterfly_block(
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
        let are = &mut are[..len];
        let aim = &mut aim[..len];
        let bre = &mut bre[..len];
        let bim = &mut bim[..len];
        let wr = &wr[..len];
        let wi = &wi[..len];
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

    fn ref_fft(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool) {
        const REF_LOG2: u32 = FFT_SIZE.trailing_zeros();
        let plan = ref_fft_plan();
        for i in 0..FFT_SIZE {
            let j = plan.bit_rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let (tw_re, tw_im) = if inverse {
            (plan.inv_re.as_slice(), plan.inv_im.as_slice())
        } else {
            (plan.fwd_re.as_slice(), plan.fwd_im.as_slice())
        };
        for (rc, ic) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
            let (ar, br) = (rc[0], rc[1]);
            let (ai, bi) = (ic[0], ic[1]);
            rc[0] = ar + br;
            rc[1] = ar - br;
            ic[0] = ai + bi;
            ic[1] = ai - bi;
        }
        let (c0r, c0i, c1r, c1i) = (tw_re[1], tw_im[1], tw_re[2], tw_im[2]);
        for (rc, ic) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
            let (t0r, t0i) = (rc[2] * c0r - ic[2] * c0i, rc[2] * c0i + ic[2] * c0r);
            let (t1r, t1i) = (rc[3] * c1r - ic[3] * c1i, rc[3] * c1i + ic[3] * c1r);
            let (a0r, a0i, a1r, a1i) = (rc[0], ic[0], rc[1], ic[1]);
            rc[0] = a0r + t0r;
            ic[0] = a0i + t0i;
            rc[2] = a0r - t0r;
            ic[2] = a0i - t0i;
            rc[1] = a1r + t1r;
            ic[1] = a1i + t1i;
            rc[3] = a1r - t1r;
            ic[3] = a1i - t1i;
        }
        for stage in 2..REF_LOG2 {
            let half = 1usize << stage;
            let step = half << 1;
            let wr = &tw_re[(half - 1)..(half - 1 + half)];
            let wi = &tw_im[(half - 1)..(half - 1 + half)];
            for (rc, ic) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
                let (are, bre) = rc.split_at_mut(half);
                let (aim, bim) = ic.split_at_mut(half);
                ref_fft_butterfly_block(are, aim, bre, bim, wr, wi);
            }
        }
    }

    struct ReferenceConvolution {
        ir_re: Vec<f32>,
        ir_im: Vec<f32>,
        num_partitions: usize,
        ring_re: Vec<f32>,
        ring_im: Vec<f32>,
        ring_head: usize,
        fft_re: Box<[f32; FFT_SIZE]>,
        fft_im: Box<[f32; FFT_SIZE]>,
    }

    impl ReferenceConvolution {
        fn new(ir_slice: &[f32]) -> Self {
            let num_partitions = ir_slice.len() / FFT_SIZE;
            let mut ir_re = Vec::with_capacity(num_partitions * HALF_BINS);
            let mut ir_im = Vec::with_capacity(num_partitions * HALF_BINS);
            for p in 0..num_partitions {
                let part = &ir_slice[p * FFT_SIZE..(p + 1) * FFT_SIZE];
                for b in 0..HALF_BINS {
                    ir_re.push(part[2 * b]);
                    ir_im.push(part[2 * b + 1]);
                }
            }
            Self {
                ir_re,
                ir_im,
                num_partitions,
                ring_re: vec![0.0; num_partitions * HALF_BINS],
                ring_im: vec![0.0; num_partitions * HALF_BINS],
                ring_head: 0,
                fft_re: Box::new([0.0; FFT_SIZE]),
                fft_im: Box::new([0.0; FFT_SIZE]),
            }
        }

        fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
            self.fft_re[..BLOCK_SIZE].copy_from_slice(&input[..BLOCK_SIZE]);
            self.fft_re[BLOCK_SIZE..].fill(0.0);
            self.fft_im.fill(0.0);

            ref_fft(&mut self.fft_re, &mut self.fft_im, false);

            let head = self.ring_head;
            let head_offset = head * HALF_BINS;
            self.ring_re[head_offset..head_offset + HALF_BINS]
                .copy_from_slice(&self.fft_re[..HALF_BINS]);
            self.ring_im[head_offset..head_offset + HALF_BINS]
                .copy_from_slice(&self.fft_im[..HALF_BINS]);

            let split = head_offset + HALF_BINS;
            let (ring_re_first, ring_re_second) = self.ring_re.split_at(split);
            let (ring_im_first, ring_im_second) = self.ring_im.split_at(split);
            let (ir_re_first, ir_re_second) = self.ir_re.split_at(split);
            let (ir_im_first, ir_im_second) = self.ir_im.split_at(split);

            let acc_re = &mut self.fft_re[..HALF_BINS];
            let acc_im = &mut self.fft_im[..HALF_BINS];
            acc_re.fill(0.0);
            acc_im.fill(0.0);
            for (rr, ri, ir, ii) in [
                (ring_re_first, ring_im_first, ir_re_first, ir_im_first),
                (ring_re_second, ring_im_second, ir_re_second, ir_im_second),
            ] {
                for (((xr, xi), ir_p), ii_p) in rr
                    .chunks_exact(HALF_BINS)
                    .rev()
                    .zip(ri.chunks_exact(HALF_BINS).rev())
                    .zip(ir.chunks_exact(HALF_BINS))
                    .zip(ii.chunks_exact(HALF_BINS))
                {
                    for b in 0..HALF_BINS {
                        let (xr, xi, ir_v, ii_v) = (xr[b], xi[b], ir_p[b], ii_p[b]);
                        acc_re[b] += xr * ir_v - xi * ii_v;
                        acc_im[b] += xr * ii_v + xi * ir_v;
                    }
                }
            }

            self.ring_head = ring_next(head, self.num_partitions);

            self.fft_re[HALF_BINS] = 0.0;
            self.fft_im[HALF_BINS] = 0.0;
            for b in 1..HALF_BINS {
                self.fft_re[FFT_SIZE - b] = self.fft_re[b];
                self.fft_im[FFT_SIZE - b] = -self.fft_im[b];
            }

            ref_fft(&mut self.fft_re, &mut self.fft_im, true);

            let gain_start = gains[0];
            let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
            for (i, (dst, &re)) in output[..BLOCK_SIZE]
                .iter_mut()
                .zip(&self.fft_re[BLOCK_SIZE..FFT_SIZE])
                .enumerate()
            {
                let gain = gain_start + gain_step * (i as f32);
                *dst = re * IFFT_SCALE * gain;
            }
        }
    }

    fn next_rand_f32(state: &mut u64) -> f32 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        ((*state >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0
    }

    fn make_random_ir(num_partitions: usize, seed: u64) -> Vec<f32> {
        let mut rng = seed;
        let mut ir = vec![0.0f32; num_partitions * FFT_SIZE];
        let scale = 1.0 / (num_partitions as f32).sqrt();
        for x in &mut ir {
            *x = next_rand_f32(&mut rng) * scale;
        }
        if ir[(num_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            ir[(num_partitions - 1) * FFT_SIZE] = 0.0;
        }
        ir
    }

    #[test]
    fn real_fft_matches_reference_across_signals_and_partitions() {
        let gain_schedule = [
            [1.0f32, 1.0],
            [0.25, 0.75],
            [1.0, 0.0],
            [0.0, 1.0],
            [-0.5, 1.25],
        ];
        let mut rng = 0x1234_5678_9ABC_DEF0_u64;

        for &num_partitions in &[1usize, 2, 3, 5, 8, 13, 64, 257] {
            let ir = make_random_ir(num_partitions, 0xA5A5_0000 + num_partitions as u64);
            let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);

            let mut ref_conv = ReferenceConvolution::new(&ir);
            let mut conv = ConvolutionState::from_desc(&desc).expect("scalar convolution state");

            let blocks = if num_partitions <= 13 {
                num_partitions * 3 + 3
            } else {
                num_partitions + 8
            };
            let mut input = vec![0.0f32; BLOCK_SIZE];
            let mut ref_out = vec![0.0f32; BLOCK_SIZE];
            let mut out = vec![0.0f32; BLOCK_SIZE];

            for block in 0..blocks {
                match block {
                    0 => {
                        input.fill(0.0);
                        input[0] = 1.0;
                    }
                    1 => input.fill(1.0),
                    2 => {
                        for (i, s) in input.iter_mut().enumerate() {
                            *s = if i.is_multiple_of(2) { 1.0 } else { -1.0 };
                        }
                    }
                    3 => {
                        for (i, s) in input.iter_mut().enumerate() {
                            let theta =
                                2.0 * std::f32::consts::PI * 512.0 * (i as f32) / (FFT_SIZE as f32);
                            *s = theta.cos();
                        }
                    }
                    4 => {
                        for (i, s) in input.iter_mut().enumerate() {
                            let theta = 2.0 * std::f32::consts::PI * 1023.0 * (i as f32)
                                / (FFT_SIZE as f32);
                            *s = theta.cos();
                        }
                    }
                    _ => {
                        for s in input.iter_mut() {
                            *s = next_rand_f32(&mut rng);
                        }
                    }
                }

                let gains = gain_schedule[block % gain_schedule.len()];
                ref_conv.process(&input, &mut ref_out, gains);
                conv.process(&input, &mut out, gains);

                let max_err = ref_out
                    .iter()
                    .zip(out.iter())
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max);
                let peak = ref_out.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-6);
                assert!(
                    max_err / peak < 1e-4,
                    "{num_partitions} partitions: {max_err} against {peak} (block {block})"
                );
            }
        }
    }

    #[test]
    fn multi_partition_wrap_matches_reference() {
        let mut re = [0.0f32; FFT_SIZE];
        let mut im = [0.0f32; FFT_SIZE];
        let orig_re: [f32; FFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; FFT_SIZE] =
            std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        re.copy_from_slice(&orig_re);
        im.copy_from_slice(&orig_im);
        ref_fft(&mut re, &mut im, false);
        ref_fft(&mut re, &mut im, true);
        let inv_n = 1.0 / (FFT_SIZE as f32);
        for i in 0..FFT_SIZE {
            let err_re = (re[i] * inv_n - orig_re[i]).abs();
            let err_im = (im[i] * inv_n - orig_im[i]).abs();
            assert!(
                err_re < 1e-4 && err_im < 1e-4,
                "ref_fft roundtrip mismatch at {i}: {err_re}, {err_im}"
            );
        }

        let partitions = 3usize;
        let ir: Vec<f32> = (0..partitions * FFT_SIZE)
            .map(|i| ((i % 97) as f32 - 48.0) * 0.002)
            .collect();
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("3-partition convolution");

        let mut ref_ring_re = vec![0.0f32; partitions * HALF_BINS];
        let mut ref_ring_im = vec![0.0f32; partitions * HALF_BINS];
        for step in 0..5usize {
            let input: Vec<f32> = (0..BLOCK_SIZE)
                .map(|i| (((step * BLOCK_SIZE + i) as f32) * 0.07).sin() * 0.5)
                .collect();
            let mut got = vec![0.0f32; BLOCK_SIZE];
            conv.process(&input, &mut got, [0.5, 1.0]);

            let mut x_re = [0.0f32; FFT_SIZE];
            let mut x_im = [0.0f32; FFT_SIZE];
            x_re[..BLOCK_SIZE].copy_from_slice(&input);
            ref_fft(&mut x_re, &mut x_im, false);
            let head = step % partitions;
            ref_ring_re[head * HALF_BINS..(head + 1) * HALF_BINS]
                .copy_from_slice(&x_re[..HALF_BINS]);
            ref_ring_im[head * HALF_BINS..(head + 1) * HALF_BINS]
                .copy_from_slice(&x_im[..HALF_BINS]);

            x_re.fill(0.0);
            x_im.fill(0.0);
            for k in 0..partitions {
                let slot = ring_slot(head, partitions, k);
                for b in 0..HALF_BINS {
                    let xr = ref_ring_re[slot * HALF_BINS + b];
                    let xi = ref_ring_im[slot * HALF_BINS + b];
                    let ir_re = ir[k * FFT_SIZE + 2 * b];
                    let ir_im = ir[k * FFT_SIZE + 2 * b + 1];
                    x_re[b] += xr * ir_re - xi * ir_im;
                    x_im[b] += xr * ir_im + xi * ir_re;
                }
            }
            for b in 1..HALF_BINS {
                x_re[FFT_SIZE - b] = x_re[b];
                x_im[FFT_SIZE - b] = -x_im[b];
            }
            ref_fft(&mut x_re, &mut x_im, true);
            for (i, &sample) in got.iter().enumerate() {
                let gain = 0.5 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
                let expected = x_re[BLOCK_SIZE + i] * IFFT_SCALE * gain;
                assert!(
                    (sample - expected).abs() < 1e-4,
                    "step {step} sample {i}: got {sample}, expected {expected}"
                );
            }
        }
    }

    #[test]
    fn transient_nan_input_clears_after_num_partitions_blocks() {
        let mut rng = 0x55AA_1234_8765_4321_u64;
        for &num_partitions in &[1usize, 2, 7] {
            let ir = make_random_ir(num_partitions, 0x7777_0000 + num_partitions as u64);
            let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut ref_conv = ReferenceConvolution::new(&ir);
            let mut conv = ConvolutionState::from_desc(&desc).expect("scalar convolution state");

            let mut clean = [0.0f32; BLOCK_SIZE];
            for s in &mut clean {
                *s = next_rand_f32(&mut rng);
            }
            let zeros = [0.0f32; BLOCK_SIZE];
            let mut ref_out = [0.0f32; BLOCK_SIZE];
            let mut out = [0.0f32; BLOCK_SIZE];

            ref_conv.process(&clean, &mut ref_out, [1.0, 1.0]);
            conv.process(&clean, &mut out, [1.0, 1.0]);

            let mut nan_block = clean;
            nan_block[0] = f32::NAN;
            nan_block[511] = f32::NAN;
            nan_block[1023] = f32::NAN;
            ref_conv.process(&zeros, &mut ref_out, [0.5, 0.75]);
            conv.process(&nan_block, &mut out, [0.5, 0.75]);

            for _ in 0..num_partitions {
                for s in &mut clean {
                    *s = next_rand_f32(&mut rng);
                }
                ref_conv.process(&clean, &mut ref_out, [0.25, 0.9]);
                conv.process(&clean, &mut out, [0.25, 0.9]);
            }

            for spec in &conv.ring {
                assert!(spec.re.iter().all(|x| x.is_finite()));
                assert!(spec.im.iter().all(|x| x.is_finite()));
            }
            assert!(out.iter().all(|x| x.is_finite()));
            let max_err = ref_out
                .iter()
                .zip(out.iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            let peak = ref_out.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-6);
            assert!(
                max_err / peak < 1e-4,
                "NaN recovery mismatch (partitions={num_partitions}): {max_err} against {peak}"
            );
        }
    }

    fn median5(mut vals: [f64; 5]) -> f64 {
        vals.sort_by(f64::total_cmp);
        vals[2]
    }

    #[test]
    #[ignore = "microbenchmark: run in --release with -- --ignored --nocapture"]
    fn bench_convolution_us_per_block() {
        const ROUNDS: usize = 5;

        let mut rng = 0xCAFE_BABE_1234_5678_u64;
        let mut input = [0.0f32; BLOCK_SIZE];
        for s in &mut input {
            *s = next_rand_f32(&mut rng);
        }
        let mut output = [0.0f32; BLOCK_SIZE];
        let gains = [0.5f32, 0.95];

        for &num_partitions in &[1usize, 8, 32, 64] {
            let ir = make_random_ir(num_partitions, 0xBEEF_0000 + num_partitions as u64);
            let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut ref_conv = ReferenceConvolution::new(&ir);
            let mut scalar_conv = ConvolutionState::from_desc(&desc).unwrap();

            let iters = match num_partitions {
                1 => 20_000,
                8 => 10_000,
                _ => 4_000,
            };

            for _ in 0..200 {
                ref_conv.process(&input, &mut output, gains);
                scalar_conv.process(&input, &mut output, gains);
            }

            let mut ref_rounds = [0.0f64; ROUNDS];
            let mut scalar_rounds = [0.0f64; ROUNDS];

            for round in 0..ROUNDS {
                let t0 = std::time::Instant::now();
                for _ in 0..iters {
                    ref_conv.process(std::hint::black_box(&input), &mut output, gains);
                    std::hint::black_box(output[0]);
                }
                let ref_us = t0.elapsed().as_secs_f64() * 1e6 / (iters as f64);

                let t1 = std::time::Instant::now();
                for _ in 0..iters {
                    scalar_conv.process(std::hint::black_box(&input), &mut output, gains);
                    std::hint::black_box(output[0]);
                }
                let scalar_us = t1.elapsed().as_secs_f64() * 1e6 / (iters as f64);

                ref_rounds[round] = ref_us;
                scalar_rounds[round] = scalar_us;
                eprintln!(
                    "partitions={num_partitions:2} round {}/{ROUNDS}: main_ref={ref_us:6.2} us/blk, scalar_r2c={scalar_us:6.2} us/blk ({:.2}x)",
                    round + 1,
                    ref_us / scalar_us
                );
            }

            let ref_med = median5(ref_rounds);
            let scalar_med = median5(scalar_rounds);
            eprintln!(
                "partitions={num_partitions:2} median ({ROUNDS} alternating rounds): main_ref={ref_med:6.2} us/blk, scalar_r2c={scalar_med:6.2} us/blk (speedup={:.2}x)",
                ref_med / scalar_med
            );
        }
    }
}
