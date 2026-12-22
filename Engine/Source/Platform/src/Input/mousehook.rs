use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use leila_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c;
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2;
const HUD_SHOP_MENU: u32 = 0x4ce0_2008;

const DEFAULT_CAMERA_SENS: f32 = 0.0015;
const LIVE_US: u64 = 100_000;
const BLEND_US: u64 = 1_500;
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static DIRECT: AtomicBool = AtomicBool::new(false);
static AFTER: AtomicUsize = AtomicUsize::new(0);
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
struct MotionPair(AtomicU64);

impl MotionPair {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
    fn pack(dx: i32, dy: i32) -> u64 {
        (u64::from(dy as u32) << 32) | u64::from(dx as u32)
    }
    fn unpack(bits: u64) -> (i32, i32) {
        (bits as u32 as i32, (bits >> 32) as u32 as i32)
    }
    fn add(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut cur = self.0.load(Ordering::Relaxed);
        loop {
            let (x, y) = Self::unpack(cur);
            let next = Self::pack(x.wrapping_add(dx), y.wrapping_add(dy));
            match self.0.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }
    fn take(&self) -> (i32, i32) {
        Self::unpack(self.0.swap(0, Ordering::AcqRel))
    }
    fn load(&self) -> (i32, i32) {
        Self::unpack(self.0.load(Ordering::Relaxed))
    }
    fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

static CAM: MotionPair = MotionPair::new();
static WARP: MotionPair = MotionPair::new();
static WARP_SCALE: AtomicU64 = AtomicU64::new(0);
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(v.as_str(), "0" | "off" | "false" | "no" | "stick" | "emulated"),
    }
}

fn parse_hook_live(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn direct_install_wanted(pad_only: bool, mnk_now: bool, hook_live: bool) -> bool {
    !pad_only && (mnk_now || hook_live)
}

static WANTED: LazyLock<bool> = LazyLock::new(|| {
    let direct = parse_direct_camera(std::env::var("LEILA_MOUSE_CAMERA").ok().as_deref());
    let live = parse_hook_live(std::env::var("LEILA_MOUSEHOOK_LIVE").ok().as_deref());
    direct
        && direct_install_wanted(
            mouse::controls_mode() == mouse::ControlsMode::Pad,
            mouse::mnk_enabled(),
            live,
        )
});
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("LEILA_MOUSE_CAMERA_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn image_size(base: usize) -> usize {
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

pub fn active() -> bool {
    DIRECT.load(Ordering::Relaxed) && BASE.load(Ordering::Acquire) != 0 && mouse::mnk_enabled()
}

pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

pub fn add_motion(dx: i32, dy: i32) {
    if active() {
        CAM.add(dx, dy);
        if leila_gpu::frame_warp::delaying_mouse()
            && let Some(sample) = warp_mouse()
        {
            leila_gpu::frame_warp::mouse_motion_sample(sample);
        }
    }
}

pub fn clear_motion() {
    CAM.clear();
    if leila_gpu::frame_warp::delaying_mouse() {
        leila_gpu::frame_warp::clear_mouse_motion_samples();
    }
}

pub fn camera_live() -> bool {
    if !active() || mouse::right_stick_mouse_active() {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    last != 0 && now_us().saturating_sub(last) < LIVE_US && !cached_radial_wheel_active()
}

fn warp_mouse() -> Option<leila_gpu::frame_warp::Mouse> {
    let _latch = BLEND_LATCH.try_lock().ok()?;
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    let scale = WARP_SCALE.load(Ordering::Relaxed);
    if scale == 0 || last == 0 || now_us().saturating_sub(last) >= LIVE_US
        || !mouse::mouse_captured() || mouse::right_stick_mouse_active() || RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    {
        return None;
    }
    let consumed = WARP.load();
    let pending = CAM.load();
    Some(leila_gpu::frame_warp::Mouse {
        consumed: [consumed.0, consumed.1],
        pending: [pending.0, pending.1],
        radians: [f32::from_bits(scale as u32), f32::from_bits((scale >> 32) as u32)],
    })
}

fn take_motion(block: usize) -> (i32, i32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    let (dx, dy) = CAM.take();
    let (dx, dy) = if last == 0 || now.saturating_sub(last) >= LIVE_US { (0, 0) } else { (dx, dy) };
    if leila_gpu::frame_warp::enabled() {
        WARP.add(dx, dy);
    }
    *latch = (block, now, dx, dy);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    unsafe { *slot = ret };

    let warp = leila_gpu::frame_warp::enabled();
    if warp {
        let base = BASE.load(Ordering::Acquire);
        let (tick, delta) = unsafe {
            let tick = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            let angles = block as *const f32;
            (tick, [angles.read_unaligned(), angles.add(1).read_unaligned()])
        };
        leila_gpu::frame_warp::controller_look(tick, delta);
    }
    if !DIRECT.load(Ordering::Relaxed) {
        return;
    }
    if !mouse::mnk_enabled() {
        clear_motion();
        return;
    }
    if !mouse::mouse_captured() {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active() || mouse::right_stick_mouse_active() {
        clear_motion();
        if mouse::mouse_handoff_fixes_enabled() {
            LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        }
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if dx == 0 && dy == 0 && !warp {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) { zoom_x } else { 1.0 };
            let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) { zoom_y } else { 1.0 };
            if warp {
                let x = (-sens * sx).to_bits();
                let y = (if invert_y { sens } else { -sens } * sy).to_bits();
                WARP_SCALE.store(u64::from(x) | (u64::from(y) << 32), Ordering::Relaxed);
                if dx == 0 && dy == 0 {
                    return;
                }
            }
            let dh = -(dx as f32) * sens * sx;
            let dp = if invert_y { dy as f32 } else { -(dy as f32) } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

fn hud_query_base() -> usize {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base != 0 {
        base
    } else {
        BASE.load(Ordering::Acquire)
    }
}

pub fn is_radial_wheel_active() -> bool {
    let base = hud_query_base();
    if base == 0 {
        return false;
    }
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
        }
    }
    false
}

pub unsafe fn install(base: usize) {
    let (direct, warp) = (*WANTED, leila_gpu::frame_warp::enabled());
    let wheel_query = mouse::wheel_selector_enabled() && mouse::mnk_enabled();
    if !direct && !warp && !wheel_query {
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        if direct || warp {
            tracing::warn!(
                ?found,
                "look hook: title prologue differs; controller angles and direct mouse are unavailable"
            );
        }
        return;
    }
    if wheel_query {
        IMAGE_BASE.store(base, Ordering::Release);
    }
    if !direct && !warp {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "look hook: no return stub");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            DIRECT.store(direct, Ordering::Relaxed);
            if direct {
                leila_gpu::frame_warp::set_mouse_source(warp_mouse);
                tracing::info!(
                    at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                    radians_per_count = *CAMERA_SENS,
                    "mouse camera: direct 1:1 camera hook installed (LEILA_MOUSE_CAMERA=direct)"
                );
            }
            if warp {
                tracing::info!("frame warp: title controller look-angle hook installed");
            }
        }
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(error = %e, "look hook: could not install title look hook");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MotionPair, direct_install_wanted, parse_direct_camera, parse_hook_live};

    #[test]
    fn hook_live_places_the_hook_while_mnk_is_off_unless_pad_fixes_it() {
        assert!(direct_install_wanted(false, true, false));
        assert!(!direct_install_wanted(false, false, false));
        assert!(direct_install_wanted(false, false, true));
        assert!(direct_install_wanted(false, true, true));
        assert!(!direct_install_wanted(true, true, true));
    }

    #[test]
    fn hook_live_off_words_leave_it_off() {
        assert!(!parse_hook_live(None));
        assert!(!parse_hook_live(Some("")));
        assert!(!parse_hook_live(Some("0")));
        assert!(!parse_hook_live(Some("off")));
        assert!(!parse_hook_live(Some("false")));
        assert!(parse_hook_live(Some("1")));
        assert!(parse_hook_live(Some(" ON ")));
        assert!(parse_hook_live(Some("true")));
        assert!(parse_hook_live(Some("yes")));
    }

    #[test]
    fn motion_pair_adds_and_takes_both_axes_together() {
        let pair = MotionPair::new();
        pair.add(5, -3);
        pair.add(-2, 7);
        assert_eq!(pair.load(), (3, 4));
        assert_eq!(pair.take(), (3, 4));
        assert_eq!(pair.load(), (0, 0));
        pair.add(i32::MAX, -1);
        pair.add(1, 1);
        assert_eq!(pair.take(), (i32::MIN, 0));
        assert_eq!(pair.load(), (0, 0));
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn radial_wheel_hud_query_base_is_independent_of_direct_hook() {
        use std::sync::atomic::Ordering;
        let prev_base = super::BASE.swap(0, Ordering::AcqRel);
        let prev_img = super::IMAGE_BASE.swap(0x14000_0000, Ordering::AcqRel);
        assert_eq!(super::hud_query_base(), 0x14000_0000);
        assert!(!super::active(), "direct look hook must stay inactive when BASE == 0");
        assert!(!super::camera_live(), "direct camera must stay inactive when BASE == 0");
        super::IMAGE_BASE.store(prev_img, Ordering::Release);
        super::BASE.store(prev_base, Ordering::Release);
    }
}
