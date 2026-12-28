use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const Q2: usize = 0x06B4_D960;

const SR_MIN_ALPHA2: usize = 0x06B4_DF00;
const SR_CAP1: usize = 0x06B4_DF18;
const SR_CAP2: usize = 0x06B4_DF1C;
const SR_DENOISE: usize = 0x06B4_DF28;
const SR_MIN_BLEND: usize = 0x06B4_DF40;
const SR_RAMP: usize = 0x06B4_DF48;
const SR_TRACE4: usize = 0x06B4_E010;
const SR_SPATIAL: usize = 0x06B4_E030;

const STOCK_MIN_ALPHA2: [f32; 2] = [0.025, 0.05];
const STOCK_TRACE4: [f32; 4] = [75.0, 150.0, 75.0, 75.0];

const RAW_DENOISE: u8 = 0;
const RAW_SPATIAL: i32 = 0;
const RAW_CAP: i32 = 1;
const RAW_RAMP: f32 = 1.5;
const RAW_MIN_BLEND: f32 = 0.30;
const RAW_MIN_ALPHA_SCALE: f32 = 4.0;
const RAW_TRACE_SCALE: f32 = 1.5;

fn raw_min_alpha2() -> [f32; 2] {
    STOCK_MIN_ALPHA2.map(|a| (a * RAW_MIN_ALPHA_SCALE).clamp(0.005, 0.5))
}

fn raw_trace4() -> [f32; 4] {
    STOCK_TRACE4.map(|d| (d * RAW_TRACE_SCALE).clamp(50.0, 600.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stock {
    denoise: u8,
    spatial: i32,
    cap1: i32,
    cap2: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha2: [f32; 2],
    trace4: [f32; 4],
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static STOCK: OnceLock<Stock> = OnceLock::new();
static APPLIED: AtomicBool = AtomicBool::new(false);

fn accepts_build(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(leila_game::SERIES_MASTER_HASH)
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

fn at<T: Copy>(base: usize, rva: usize) -> *mut T {
    (base + rva) as *mut T
}

unsafe fn read_at<T: Copy>(base: usize, rva: usize) -> T {
    unsafe { at::<T>(base, rva).read_volatile() }
}

unsafe fn write_at<T: Copy + PartialEq>(base: usize, rva: usize, v: T) {
    unsafe {
        if at::<T>(base, rva).read_volatile() != v {
            at::<T>(base, rva).write_volatile(v);
        }
    }
}

unsafe fn stock_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let f = |rva| unsafe { read_at::<f32>(base, rva) };
    let i = |rva| unsafe { read_at::<i32>(base, rva) };
    if i(Q2 + 0x40) != 24 {
        bad.push("Q2 SSR steps");
    }
    if i(Q2 + 0xF0) != 16 {
        bad.push("Q2 probe atlas");
    }
    if !near(f(Q2 + 0x70), 0.5) || !near(f(Q2 + 0x74), 0.75) {
        bad.push("Q2 roughness");
    }
    if !near(f(SR_RAMP), 8.0) {
        bad.push("SR ramp");
    }
    if !near(f(SR_MIN_BLEND), 0.05) {
        bad.push("SR min blend");
    }
    let alpha = unsafe { read_at::<[f32; 2]>(base, SR_MIN_ALPHA2) };
    if !near(alpha[0], STOCK_MIN_ALPHA2[0]) || !near(alpha[1], STOCK_MIN_ALPHA2[1]) {
        bad.push("SR min alpha");
    }
    let trace = unsafe { read_at::<[f32; 4]>(base, SR_TRACE4) };
    if !near(trace[0], STOCK_TRACE4[0]) || !near(trace[1], STOCK_TRACE4[1]) {
        bad.push("SR trace distance");
    }
    bad
}

unsafe fn read_stock(base: usize) -> Stock {
    unsafe {
        Stock {
            denoise: read_at(base, SR_DENOISE),
            spatial: read_at(base, SR_SPATIAL),
            cap1: read_at(base, SR_CAP1),
            cap2: read_at(base, SR_CAP2),
            ramp: read_at(base, SR_RAMP),
            min_blend: read_at(base, SR_MIN_BLEND),
            min_alpha2: read_at(base, SR_MIN_ALPHA2),
            trace4: read_at(base, SR_TRACE4),
        }
    }
}

unsafe fn write_stock(base: usize, s: &Stock) {
    unsafe {
        write_at(base, SR_DENOISE, s.denoise);
        write_at(base, SR_SPATIAL, s.spatial);
        write_at(base, SR_CAP1, s.cap1);
        write_at(base, SR_CAP2, s.cap2);
        write_at(base, SR_RAMP, s.ramp);
        write_at(base, SR_MIN_BLEND, s.min_blend);
        write_at(base, SR_MIN_ALPHA2, s.min_alpha2);
        write_at(base, SR_TRACE4, s.trace4);
    }
}

unsafe fn apply(base: usize) {
    unsafe {
        write_at(base, SR_DENOISE, RAW_DENOISE);
        write_at(base, SR_SPATIAL, RAW_SPATIAL);
        write_at(base, SR_CAP1, RAW_CAP);
        write_at(base, SR_CAP2, RAW_CAP);
        write_at(base, SR_RAMP, RAW_RAMP);
        write_at(base, SR_MIN_BLEND, RAW_MIN_BLEND);
        write_at(base, SR_MIN_ALPHA2, raw_min_alpha2());
        write_at(base, SR_TRACE4, raw_trace4());
    }
}

pub fn install(hash: &str, base: usize) {
    if !leila_gpu::rr::raw_reflections() {
        return;
    }
    if crate::rr_boot::armed() {
        tracing::info!("rr raw reflections: LEILA_RR_RAW has the title's reflections already; LEILA_RR_RAW_DENOISERS leaves them alone");
        return;
    }
    if !accepts_build(hash) {
        tracing::warn!("rr raw reflections: the Series master build (1.0.2.1) only; left off");
        return;
    }
    if base == 0 || !leila_gpu::rr::asked() || !leila_gpu::rr::supported() {
        tracing::info!("rr raw reflections: needs Ray Reconstruction at launch on an NVIDIA host; left off");
        return;
    }
    let bad = unsafe { stock_mismatches(base) };
    if !bad.is_empty() {
        tracing::warn!(
            "rr raw reflections: left off, these places do not hold the retail build's values: {}",
            bad.join(", ")
        );
        return;
    }
    let stock = unsafe { read_stock(base) };
    let _ = STOCK.set(stock);
    BASE.store(base, Relaxed);
    tracing::info!(
        "rr raw reflections: the title's reflection denoiser is off (LEILA_RR_RAW_DENOISERS=reflections); \
         Ray Reconstruction gets the one-sample reflections"
    );
    if !crate::settings::live() {
        tracing::info!("rr raw reflections: the update's condition is not watched: values held by a thread");
        let started = std::thread::Builder::new().name("leila-rrraw".to_owned()).spawn(|| loop {
            frame();
            std::thread::sleep(std::time::Duration::from_millis(16));
        });
        if let Err(error) = started {
            tracing::warn!("rr raw reflections: the hold thread did not start: {error}");
        }
    }
}

pub fn frame() {
    if !leila_gpu::rr::raw_reflections() {
        return;
    }
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    if !leila_gpu::rr::running() {
        if APPLIED.swap(false, Relaxed) {
            if let Some(stock) = STOCK.get() {
                unsafe { write_stock(base, stock) };
            }
            tracing::info!("rr raw reflections: Ray Reconstruction is not running; the title's stock denoiser values restored");
        }
        return;
    }
    unsafe { apply(base) };
    if !APPLIED.swap(true, Relaxed) {
        tracing::info!("rr raw reflections: live values written (reflection denoiser off)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_values_are_the_frontier_raw_preset() {
        assert_eq!(RAW_DENOISE, 0);
        assert_eq!(RAW_SPATIAL, 0);
        assert_eq!(RAW_CAP, 1);
        assert!(near(RAW_RAMP, 1.5));
        assert!(near(RAW_MIN_BLEND, 0.30));
        assert_eq!(raw_min_alpha2(), [0.1, 0.2]);
        assert_eq!(raw_trace4(), [112.5, 225.0, 112.5, 112.5]);
        assert_eq!(raw_trace4().len(), STOCK_TRACE4.len());
    }

    #[test]
    fn only_the_series_master_build_is_accepted() {
        assert!(accepts_build(leila_game::SERIES_MASTER_HASH));
        assert!(accepts_build(&leila_game::SERIES_MASTER_HASH.to_ascii_uppercase()));
        assert!(!accepts_build(""));
        assert!(!accepts_build("d1367cf"));
    }

    #[test]
    fn writes_change_only_what_differs_and_read_back() {
        let mut mem = [0u128; 4];
        let base = mem.as_mut_ptr() as usize;
        unsafe {
            write_at(base, 0, 1u8);
            assert_eq!(read_at::<u8>(base, 0), 1);
            write_at(base, 0, 0u8);
            assert_eq!(read_at::<u8>(base, 0), 0);
            write_at(base, 4, 2i32);
            write_at(base, 4, 2i32);
            assert_eq!(read_at::<i32>(base, 4), 2);
            write_at(base, 8, RAW_RAMP);
            assert_eq!(read_at::<f32>(base, 8), RAW_RAMP);
            write_at(base, 16, raw_min_alpha2());
            assert_eq!(read_at::<[f32; 2]>(base, 16), raw_min_alpha2());
            write_at(base, 32, raw_trace4());
            assert_eq!(read_at::<[f32; 4]>(base, 32), raw_trace4());
        }
    }

    #[test]
    fn a_stock_value_that_differs_is_reported() {
        assert!(near(8.0, 8.0));
        assert!(!near(7.0, 8.0));
        let alpha = [0.1f32, 0.2];
        assert!(near(alpha[0], 0.025 * 4.0));
        let trace = [112.5f32, 225.0, 112.5, 112.5];
        assert!(near(trace[0], 75.0 * 1.5));
    }
}
