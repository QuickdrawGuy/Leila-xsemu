use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use leila_loader::callhook::{self, Regs};

use crate::modules::gameinput;

const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const EXTRA_PAUSE: usize = 0x0745_3ed0;
const UI_MODAL_MGR: usize = 0x09e2_4df8;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;

const ENTITY_TYPE_VEHICLE: u8 = 2;
const ENTITY_TYPE_PED: u8 = 3;
const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;

const MODEL_TYPE_MASK: u8 = 0x07;
const MODEL_TYPE_VEHICLE: u8 = 5;
const VEH_MODEL_TYPE_OFF: u64 = 0x1dc;
const VEH_TYPE_AIRCRAFT_MASK: u32 = 0x62;

const PED_COMP_STRIDE: usize = 0x0abb_eecc;
const PED_COMP_MAP: usize = 0x0abb_eed8;
const PED_COMP_POOLS: usize = 0x0abb_eee8;
const PED_COMP_VEH_ALT: usize = 0x46;
const PED_COMP_VEHICLE: usize = 0x47;
const PED_IN_VEHICLE_BIT: u32 = 0x20;

const PED_POOL: usize = 0x0abb_6918;
const ENTITY_POOL_PED: usize = 0x0abb_e7d8;

const GLOBAL_COMP_REGISTRY: usize = 0x0abb_f3b0;
const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;

const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
const AUTO_CENTER_TARGET: usize = 0x00b6_9900;

const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c;
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2;
const HUD_SHOP_MENU: u32 = 0x4ce0_2008;

const MAP_MGR: usize = 0x074f_c260;
const MAP_INPUT_HANDLER_VTABLE: usize = 0x061b_ae50;
const MAP_UPDATE_ENTRY: usize = 0x0232_2ea0;
const MAP_UPDATE_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const MAP_BIND_INPUT: usize = 0x0232_3df0;
const MAP_BIND_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
const MAP_UNBIND_INPUT: usize = 0x0232_2a20;
const MAP_UNBIND_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
const MAP_UNBIND_CHECK: [u8; 10] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x79, 0x48, 0x00];
const MAP_DTOR_ENTRY: usize = 0x0232_2dc0;
const MAP_DTOR_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const MAP_GET_CAM_SITE: usize = 0x0232_2ec3;
const MAP_GET_CAM_TARGET: usize = 0x0232_4020;
const MAP_CENTER_CURSOR_SITE: usize = 0x0232_3392;
const MAP_ADD_TARGET_DELTA: usize = 0x022d_aac0;
const MAP_ADD_TARGET_DELTA_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x60];
const MAP_ZOOM_STEP_PIVOT: usize = 0x022d_af20;
const MAP_ZOOM_STEP_PIVOT_PROLOGUE: [u8; 12] = [0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0xb9, 0xc0, 0x01, 0x00, 0x00, 0x00];
const MAP_SCREEN_NORM_TO_WORLD: usize = 0x022d_a8c0;
const MAP_SCREEN_NORM_TO_WORLD_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce];
const MAP_SET_INTERIOR_MODE: usize = 0x022d_a980;
const MAP_SET_INTERIOR_MODE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48];
const MAP_ON_DRAG_POST: usize = 0x022c_9be0;
const MAP_ON_DRAG_POST_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x40, 0xc4, 0xe2, 0x79];
const MAP_SET_CURSOR_NORM: usize = 0x0232_46d0;
const MAP_SET_CURSOR_NORM_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5];
const MAP_INIT_CURSOR: usize = 0x0232_4060;
const MAP_INIT_CURSOR_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89];
const MAP_SET_CURSOR_ACTIVE: usize = 0x0232_40c0;
const MAP_SET_CURSOR_ACTIVE_PROLOGUE: [u8; 8] = [0x48, 0x81, 0xc1, 0x59, 0x01, 0x00, 0x00, 0x45];
const MAP_MARK_PANNED: usize = 0x0232_4120;
const MAP_MARK_PANNED_PROLOGUE: [u8; 8] = [0x38, 0x91, 0x5b, 0x01, 0x00, 0x00, 0x75, 0x01];
const MAP_MGR_RESET_IDLE: usize = 0x022d_dfc0;
const MAP_MGR_RESET_IDLE_PROLOGUE: [u8; 8] = [0xc7, 0x81, 0xb8, 0x04, 0x00, 0x00, 0x00, 0x00];
const MAP_UPDATE_STALE_US: u64 = 250_000;

const UI_SCREENS_LOOP: usize = 0x022b_f310;
const UI_SCREENS_LOOP_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
const FWUI_GET_BOUNDS: usize = 0x0108_abf0;
const FWUI_GET_BOUNDS_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48];
const FWUI_IS_FOCUSABLE_1: usize = 0x0232_f250;
const FWUI_IS_FOCUSABLE_1_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_IS_FOCUSABLE_2: usize = 0x02a2_95f0;
const FWUI_IS_FOCUSABLE_2_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_DYN_LIST_WIDGET: usize = 0x008e_84e0;
const FWUI_DYN_LIST_WIDGET_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8d];
const FWUI_LIST_ITEM_ID0: usize = 0x02a2_bc50;
const FWUI_LIST_ITEM_ID0_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6];
const FWUI_CTRL_PROCESS_FOCUS: usize = 0x0232_e580;
const FWUI_CTRL_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];
const FWUI_CTRL_SET_TARGET: usize = 0x0232_f300;
const FWUI_CTRL_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const FWUI_MGR_PROCESS_FOCUS: usize = 0x02a2_8670;
const FWUI_MGR_PROCESS_FOCUS_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
const FWUI_MGR_SET_TARGET: usize = 0x02a2_8820;
const FWUI_MGR_SET_TARGET_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57];

static BASE: AtomicUsize = AtomicUsize::new(0);
static READ_BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
static AUTO_CENTER_AFTER: AtomicUsize = AtomicUsize::new(0);
static MAP_CAM_AFTER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_HANDLER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_CAM: AtomicUsize = AtomicUsize::new(0);
static LAST_MAP_UPDATE_US: AtomicU64 = AtomicU64::new(0);
static MAP_DRAG_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAP_ZOOM_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static MAP_HELPERS_OK: AtomicBool = AtomicBool::new(false);
static MAP_RAYCAST_OK: AtomicBool = AtomicBool::new(false);
static LOGGED_MAP_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOGGED_MAP_DRAG: AtomicBool = AtomicBool::new(false);
static LOGGED_MAP_ZOOM: AtomicBool = AtomicBool::new(false);
static LAST_LOGGED_SEAT: AtomicU8 = AtomicU8::new(0);

static AUTO_CENTER_DISABLED: LazyLock<AtomicBool> =
    LazyLock::new(|| AtomicBool::new(env_auto_center_disabled()));

thread_local! {
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
    static AUTO_CENTER_CALLS: RefCell<Vec<(u64, u64, f32, f32)>> = const { RefCell::new(Vec::new()) };
    static MAP_CAM_CALLS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VehicleSeat {
    #[default]
    None,
    Driver,
    AircraftPilot,
    Passenger,
}

fn env_auto_center_disabled() -> bool {
    std::env::var_os("LEILA_VEHICLE_AUTO_CENTER").is_none_or(|v| v != "1")
}

pub fn vehicle_auto_center_disabled() -> bool {
    AUTO_CENTER_DISABLED.load(Ordering::Relaxed)
}

pub fn sync_vehicle_auto_center_from_env() {
    AUTO_CENTER_DISABLED.store(env_auto_center_disabled(), Ordering::Relaxed);
}

pub fn toggle_vehicle_auto_center() -> bool {
    let prev = AUTO_CENTER_DISABLED
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(!v))
        .unwrap_or_else(|v| v);
    let disabled = !prev;
    unsafe {
        if disabled {
            std::env::remove_var("LEILA_VEHICLE_AUTO_CENTER");
        } else {
            std::env::set_var("LEILA_VEHICLE_AUTO_CENTER", "1");
        }
    }
    tracing::info!(
        auto_center_disabled = disabled,
        "vehicle camera auto-center toggled (F8)"
    );
    disabled
}

pub fn engine_time_ms() -> Option<u32> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    Some(unsafe { ((base + ENGINE_TIME_MS) as *const u32).read_unaligned() })
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn ptr_ok_u16(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 1) == 0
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
        std::process::abort();
    };
    unsafe { *slot = ret };

    if is_radial_wheel_active() {
        return;
    }

    let (dx, dy) = gameinput::take_mouse_delta_for_block(block as usize);
    if dx == 0 && dy == 0 {
        return;
    }

    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = gameinput::mouse_sensitivity();
        let invert_y = gameinput::mouse_invert_y();

        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) {
                zoom_x
            } else {
                1.0
            };
            let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) {
                zoom_y
            } else {
                1.0
            };

            let dh = -(dx as f32) * sens * sx;
            let dp = if invert_y { dy as f32 } else { -(dy as f32) } * sens * sy;

            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            let new_h = if cur_h.is_finite() { cur_h + dh } else { dh };
            let new_p = if cur_p.is_finite() { cur_p + dp } else { dp };
            heading_ptr.write_unaligned(new_h);
            pitch_ptr.write_unaligned(new_p);

            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

unsafe fn reset_spring(spring: *mut u8, val: f32) {
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

unsafe fn apply_auto_center_hold(ac: u64, cur_h: f32, cur_p: f32) {
    if !ptr_ok(ac) {
        return;
    }
    let out = [cur_h, cur_p, 0.0f32, 0.0f32];
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let ac_ptr = ac as *mut u8;
        ac_ptr.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(ac_ptr.add(0x48), 0.0);
        reset_spring(ac_ptr.add(0x64), 0.0);
        reset_spring(ac_ptr.add(0x80), cur_h);
        reset_spring(ac_ptr.add(0x9c), cur_p);
        ac_ptr.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

unsafe extern "C" fn auto_center_before(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    if !vehicle_auto_center_disabled()
        || (regs.rdx & 0xff) != 0
        || vehicle_seat() == VehicleSeat::None
    {
        return;
    }
    let ac = regs.rcx;
    if !ptr_ok(ac) {
        return;
    }
    let after = AUTO_CENTER_AFTER.load(Ordering::Relaxed);
    if after == 0 {
        return;
    }
    let (cur_h, cur_p) = unsafe {
        let h_ptr = ((ac + 0xd8) as *const u64).read_unaligned();
        let p_ptr = ((ac + 0xe0) as *const u64).read_unaligned();
        if !ptr_ok(h_ptr) || !ptr_ok(p_ptr) {
            return;
        }
        (
            (h_ptr as *const f32).read_unaligned(),
            (p_ptr as *const f32).read_unaligned(),
        )
    };
    if !cur_h.is_finite() || !cur_p.is_finite() {
        return;
    }
    AUTO_CENTER_CALLS.with(|c| c.borrow_mut().push((regs.ret, ac, cur_h, cur_p)));
    regs.ret = after as u64;
}

unsafe extern "C" fn auto_center_after(_rax: u64, slot: *mut u64) {
    let Some((ret, ac, cur_h, cur_p)) = AUTO_CENTER_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    unsafe { *slot = ret };

    let _ = std::panic::catch_unwind(|| {
        unsafe { apply_auto_center_hold(ac, cur_h, cur_p) };
    });
}

pub fn map_drag_hook_active() -> bool {
    MAP_DRAG_HOOK_ACTIVE.load(Ordering::Relaxed)
}

pub fn map_zoom_hook_active() -> bool {
    MAP_ZOOM_HOOK_ACTIVE.load(Ordering::Relaxed)
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct AlignedVec4([f32; 4]);

#[repr(C)]
#[derive(Clone, Copy)]
struct FwuiHitTarget {
    widget: u64,
    slot_idx: i32,
    sub_idx: i32,
    item_id0: i32,
    item_id1: i32,
}

impl FwuiHitTarget {
    fn widget(widget: u64) -> Self {
        Self {
            widget,
            slot_idx: -1,
            sub_idx: -1,
            item_id0: -1,
            item_id1: -1,
        }
    }
}

fn map_drag_world_delta(
    dx_px: i32,
    dy_px: i32,
    heading_deg: f32,
    zoom: f32,
    sens: f32,
    invert: bool,
) -> [f32; 2] {
    if dx_px == 0 && dy_px == 0 {
        return [0.0, 0.0];
    }
    let sign = if invert { -1.0 } else { 1.0 };
    let u = -(dx_px as f32) * sign;
    let v = (dy_px as f32) * sign;
    let safe_zoom = if zoom.is_finite() && zoom > 0.05 {
        zoom
    } else {
        1.0
    };
    let scale = sens / safe_zoom;
    let rad = if heading_deg.is_finite() {
        heading_deg.to_radians()
    } else {
        0.0
    };
    let (sin_h, cos_h) = rad.sin_cos();
    [(u * cos_h + v * sin_h) * scale, (v * cos_h - u * sin_h) * scale]
}

fn clamp_drag_ray_pair(prev_norm: [f32; 2], cur_norm: [f32; 2]) -> ([f32; 2], [f32; 2]) {
    let in_safe_viewport = |p: [f32; 2]| {
        (0.02..=0.98).contains(&p[0]) && (0.12..=0.98).contains(&p[1])
    };
    if in_safe_viewport(prev_norm) && in_safe_viewport(cur_norm) {
        return (prev_norm, cur_norm);
    }
    let dnx = (cur_norm[0] - prev_norm[0]).clamp(-0.8, 0.8);
    let dny = (cur_norm[1] - prev_norm[1]).clamp(-0.7, 0.7);
    (
        [0.5 - 0.5 * dnx, 0.5 - 0.5 * dny],
        [0.5 + 0.5 * dnx, 0.5 + 0.5 * dny],
    )
}

unsafe fn raycast_map_drag_world_delta(
    base: usize,
    map_cam: u64,
    prev_norm: [f32; 2],
    cur_norm: [f32; 2],
    sens: f32,
    invert: bool,
) -> Option<[f32; 2]> {
    if !MAP_RAYCAST_OK.load(Ordering::Relaxed)
        || prev_norm == cur_norm
        || !prev_norm[0].is_finite()
        || !prev_norm[1].is_finite()
        || !cur_norm[0].is_finite()
        || !cur_norm[1].is_finite()
    {
        return None;
    }
    unsafe {
        let vp_ctx = ((map_cam + 0x1c0) as *const u64).read_unaligned();
        if !ptr_ok(vp_ctx) {
            return None;
        }
        let z_plane = ((map_cam + 0x308) as *const f32).read_unaligned();
        if !z_plane.is_finite() {
            return None;
        }
        type NormToWorldFn =
            unsafe extern "C" fn(u64, *const [f32; 4], f32, *mut [f32; 4]) -> u8;
        let to_world: NormToWorldFn =
            std::mem::transmute(base + MAP_SCREEN_NORM_TO_WORLD);
        let (safe_prev, safe_cur) = clamp_drag_ray_pair(prev_norm, cur_norm);
        let a = AlignedVec4([safe_prev[0], safe_prev[1], 0.0, 0.0]);
        let b = AlignedVec4([safe_cur[0], safe_cur[1], 0.0, 0.0]);
        let mut wa = AlignedVec4([f32::NAN; 4]);
        let mut wb = AlignedVec4([f32::NAN; 4]);
        if to_world(vp_ctx, &a.0, z_plane, &mut wa.0) == 0
            || to_world(vp_ctx, &b.0, z_plane, &mut wb.0) == 0
        {
            return None;
        }
        let sign = if invert { -1.0 } else { 1.0 };
        let user_mul = (sens / 2.5) * sign;
        let dx = (wa.0[0] - wb.0[0]) * user_mul;
        let dy = (wa.0[1] - wb.0[1]) * user_mul;
        if !dx.is_finite()
            || !dy.is_finite()
            || (dx == 0.0 && dy == 0.0)
            || dx.hypot(dy) > 8_000.0
        {
            return None;
        }
        Some([dx, dy])
    }
}

unsafe fn ensure_map_cursor_ready(base: usize, handler: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        if ((handler + 0x159) as *const u8).read() == 0 {
            type InitCursorFn = unsafe extern "C" fn(u64);
            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
            let init_cursor: InitCursorFn = std::mem::transmute(base + MAP_INIT_CURSOR);
            let set_active: SetCursorActiveFn =
                std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            init_cursor(handler);
            set_active(handler, 1);
        }
    }
}

unsafe fn cancel_map_pan_lerp(map_cam: u64) {
    unsafe {
        if ((map_cam + 0x350) as *const u32).read_unaligned() != 0 {
            ((map_cam + 0x350) as *mut u32).write_unaligned(0);
            ((map_cam + 0x478) as *mut u32).write_unaligned(0);
        }
    }
}

unsafe fn notify_map_pan_or_zoom(base: usize, handler: u64) {
    if !MAP_HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        let map_mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
        if ptr_ok(map_mgr) {
            type ResetIdleFn = unsafe extern "C" fn(u64);
            let reset_idle: ResetIdleFn = std::mem::transmute(base + MAP_MGR_RESET_IDLE);
            reset_idle(map_mgr);
        }
        type MarkPannedFn = unsafe extern "C" fn(u64, u8);
        let mark_panned: MarkPannedFn = std::mem::transmute(base + MAP_MARK_PANNED);
        mark_panned(handler, 1);
    }
}

unsafe fn is_map_handler_bound(base: usize, handler: u64) -> bool {
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64 {
            return false;
        }
        if ((handler + 0x3c) as *const u8).read() == 0 {
            return false;
        }
        ptr_ok(((handler + 0x48) as *const u64).read_unaligned())
    }
}

unsafe extern "C" fn map_update_entered(regs: *mut Regs) {
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    let handler = regs.rcx;
    if base == 0 || !ptr_ok(handler) {
        return;
    }
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64 {
            return;
        }
        if is_map_handler_bound(base, handler) {
            LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
            LAST_MAP_UPDATE_US.store(gameinput::monotonic_us(), Ordering::Release);
        } else if LIVE_MAP_HANDLER.load(Ordering::Relaxed) == handler as usize {
            LIVE_MAP_HANDLER.store(0, Ordering::Release);
            LIVE_MAP_CAM.store(0, Ordering::Release);
            LAST_MAP_UPDATE_US.store(0, Ordering::Release);
            gameinput::set_map_mouse_cursor_active(false);
        }
    }
}

unsafe extern "C" fn map_bind_entered(regs: *mut Regs) {
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    let handler = regs.rcx;
    if base == 0 || !ptr_ok(handler) {
        return;
    }
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64
            || !is_map_handler_bound(base, handler)
        {
            return;
        }
        LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
        LAST_MAP_UPDATE_US.store(gameinput::monotonic_us(), Ordering::Release);
        if let Some(cam) = widget_from_holder(((handler + 0x30) as *const u64).read_unaligned())
            && (cam & 0x0f) == 0
        {
            LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
        }
    }
}

unsafe extern "C" fn map_unbind_or_dtor_entered(regs: *mut Regs) {
    let handler = unsafe { (*regs).rcx as usize };
    if handler != 0 && LIVE_MAP_HANDLER.load(Ordering::Acquire) == handler {
        LIVE_MAP_HANDLER.store(0, Ordering::Release);
        LIVE_MAP_CAM.store(0, Ordering::Release);
        LAST_MAP_UPDATE_US.store(0, Ordering::Release);
        gameinput::set_map_mouse_cursor_active(false);
    }
}

unsafe extern "C" fn map_center_cursor_before(regs: *mut Regs) {
    if leila_gpu::menu_open()
        || !gameinput::menu_mouse_enabled()
        || !gameinput::map_mouse_cursor_active()
    {
        return;
    }
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(regs.rcx) || !ptr_ok(regs.rdx) {
        return;
    }
    let norm = gameinput::ui_cursor_norm();
    unsafe {
        (regs.rdx as *mut [f32; 2]).write_unaligned(norm);
        if MAP_HELPERS_OK.load(Ordering::Relaxed) && ((regs.rcx + 0x159) as *const u8).read() == 0 {
            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
            let set_active: SetCursorActiveFn = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            set_active(regs.rcx, 1);
        }
    }
}

unsafe extern "C" fn map_get_cam_before(regs: *mut Regs) {
    let regs = unsafe { &mut *regs };
    let after = MAP_CAM_AFTER.load(Ordering::Relaxed);
    if after == 0 {
        return;
    }
    MAP_CAM_CALLS.with(|c| c.borrow_mut().push(regs.ret));
    regs.ret = after as u64;
}

unsafe extern "C" fn map_cam_returned(rax: u64, slot: *mut u64) {
    let Some(ret) = MAP_CAM_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    unsafe { *slot = ret };

    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(rax) || (rax & 0x0f) != 0 {
        let _ = gameinput::take_map_drag_step();
        let _ = gameinput::take_map_zoom_wheel_delta();
        return;
    }
    LIVE_MAP_CAM.store(rax as usize, Ordering::Release);
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    if !unsafe { is_map_active_at(base, handler, rax, true) } {
        let _ = gameinput::take_map_drag_step();
        let _ = gameinput::take_map_zoom_wheel_delta();
        return;
    }
    LAST_MAP_UPDATE_US.store(gameinput::monotonic_us(), Ordering::Release);
    if !LOGGED_MAP_ACTIVE.swap(true, Ordering::Relaxed) {
        tracing::info!(
            handler = format_args!("{handler:#x}"),
            map_cam = format_args!("{rax:#x}"),
            "live interactive map captured"
        );
    }

    if unsafe { ((rax + 0x450) as *const u32).read_unaligned() } != 0 {
        return;
    }

    let drag_step = gameinput::take_map_drag_step();
    let wheel_delta = gameinput::take_map_zoom_wheel_delta();
    let _ = gameinput::take_map_cursor_if_moved();
    let mouse_cursor = gameinput::map_mouse_cursor_active();

    if !mouse_cursor && drag_step.is_none() && wheel_delta == 0 {
        return;
    }

    let _ = std::panic::catch_unwind(|| {
        unsafe {
            if MAP_HELPERS_OK.load(Ordering::Relaxed) && mouse_cursor {
                ensure_map_cursor_ready(base, handler);
                ((rax + 0x48b) as *mut u8).write(2);
                let norm_xy = gameinput::ui_cursor_norm();
                type SetCursorNormFn = unsafe extern "C" fn(u64, *const [f32; 2]);
                type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
                let set_norm: SetCursorNormFn = std::mem::transmute(base + MAP_SET_CURSOR_NORM);
                let set_active: SetCursorActiveFn =
                    std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                set_norm(handler, &norm_xy);
                set_active(handler, 1);
            }

            if let Some(drag) = drag_step {
                ensure_map_cursor_ready(base, handler);
                cancel_map_pan_lerp(rax);
                let sens = gameinput::map_drag_sensitivity();
                let invert = gameinput::map_drag_invert();
                let world_delta = raycast_map_drag_world_delta(
                    base,
                    rax,
                    drag.prev_norm,
                    drag.cur_norm,
                    sens,
                    invert,
                )
                .unwrap_or_else(|| {
                    let heading = ((rax + 0x238) as *const f32).read_unaligned();
                    let zoom = ((rax + 0x314) as *const f32).read_unaligned();
                    map_drag_world_delta(drag.dx_px, drag.dy_px, heading, zoom, sens, invert)
                });
                if world_delta[0].is_finite()
                    && world_delta[1].is_finite()
                    && (world_delta[0] != 0.0 || world_delta[1] != 0.0)
                {
                    let delta = AlignedVec4([world_delta[0], world_delta[1], 0.0, 0.0]);
                    type AddTargetDeltaFn = unsafe extern "C" fn(u64, *const [f32; 4]) -> u8;
                    let add_delta: AddTargetDeltaFn =
                        std::mem::transmute(base + MAP_ADD_TARGET_DELTA);
                    let _ = add_delta(rax, &delta.0);
                    if MAP_HELPERS_OK.load(Ordering::Relaxed) {
                        ((rax + 0x48b) as *mut u8).write(2);
                        type OnDragPostFn = unsafe extern "C" fn(u64);
                        let on_drag_post: OnDragPostFn =
                            std::mem::transmute(base + MAP_ON_DRAG_POST);
                        on_drag_post(rax);
                        notify_map_pan_or_zoom(base, handler);
                    }
                    if !LOGGED_MAP_DRAG.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            dx_px = drag.dx_px,
                            dy_px = drag.dy_px,
                            world_dx = world_delta[0],
                            world_dy = world_delta[1],
                            "applied native map mouse drag"
                        );
                    }
                }
            }

            if wheel_delta != 0 && MAP_ZOOM_HOOK_ACTIVE.load(Ordering::Relaxed) {
                ensure_map_cursor_ready(base, handler);
                cancel_map_pan_lerp(rax);
                let in_interior = ((rax + 0x3cc) as *const u8).read() != 0;
                if in_interior {
                    if wheel_delta < 0 && MAP_HELPERS_OK.load(Ordering::Relaxed) {
                        let map_mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
                        let locked_interior =
                            ptr_ok(map_mgr) && ((map_mgr + 0x486) as *const u8).read() != 0;
                        if !locked_interior {
                            type SetInteriorFn = unsafe extern "C" fn(u64, u8, u8);
                            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
                            let set_interior: SetInteriorFn =
                                std::mem::transmute(base + MAP_SET_INTERIOR_MODE);
                            let set_active: SetCursorActiveFn =
                                std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                            set_interior(rax, 0, 1);
                            set_active(handler, 1);
                            notify_map_pan_or_zoom(base, handler);
                        }
                    }
                } else {
                    let steps = (wheel_delta as f32 / 120.0).clamp(-12.0, 12.0);
                    let factor = 1.24_f32.powf(steps);
                    if factor.is_finite() && factor > 0.0 {
                        let [nx, ny] = gameinput::ui_cursor_norm();
                        let pivot = AlignedVec4([nx, ny, 0.0, 0.0]);
                        type ZoomStepPivotFn = unsafe extern "C" fn(u64, f32, *const [f32; 4]) -> u8;
                        let zoom_step: ZoomStepPivotFn =
                            std::mem::transmute(base + MAP_ZOOM_STEP_PIVOT);
                        let _ = zoom_step(rax, factor, &pivot.0);
                        if MAP_HELPERS_OK.load(Ordering::Relaxed) {
                            ((rax + 0x48b) as *mut u8).write(2);
                            type OnDragPostFn = unsafe extern "C" fn(u64);
                            let on_drag_post: OnDragPostFn =
                                std::mem::transmute(base + MAP_ON_DRAG_POST);
                            on_drag_post(rax);
                            notify_map_pan_or_zoom(base, handler);
                        }
                        if !LOGGED_MAP_ZOOM.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                wheel_delta,
                                factor,
                                nx,
                                ny,
                                "applied native map cursor-pivot wheel zoom"
                            );
                        }
                    }
                }
            }
        }
    });
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                let comp = unsafe { ((entry + 8) as *const u64).read_unaligned() };
                if !ptr_ok(comp) {
                    return false;
                }
                let vtbl = unsafe { (comp as *const u64).read_unaligned() };
                if !ptr_ok(vtbl) {
                    return false;
                }
                let vfn = unsafe { ((vtbl + 0x28) as *const u64).read_unaligned() };
                if vfn != (base + HUD_STD_STATE_VFN) as u64 {
                    return false;
                }
                let state = unsafe { ((comp + 0x3a) as *const u8).read() };
                if state != 2 {
                    return false;
                }
                let suppress = unsafe { ((comp + 0x38) as *const u16).read_unaligned() };
                if suppress != 0 {
                    return false;
                }
                let vis = unsafe { ((comp + 0x34) as *const u32).read_unaligned() };
                return (vis & 2) != 0 || (vis & 1) == 0;
            }
        }
    }
    false
}

unsafe fn is_map_active_at(
    base: usize,
    handler: u64,
    map_cam_override: u64,
    recent_update: bool,
) -> bool {
    if !recent_update || !unsafe { is_map_handler_bound(base, handler) } {
        return false;
    }
    unsafe {
        let map_cam = if ptr_ok(map_cam_override) && (map_cam_override & 0x0f) == 0 {
            map_cam_override
        } else {
            let Some(cam) =
                widget_from_holder(((handler + 0x30) as *const u64).read_unaligned())
            else {
                return false;
            };
            cam
        };
        is_widget_visible(map_cam) && ptr_ok(((map_cam + 0x1c0) as *const u64).read_unaligned())
    }
}

pub fn is_map_active() -> bool {
    if leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
        return false;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    let map_cam = LIVE_MAP_CAM.load(Ordering::Acquire) as u64;
    let last_us = LAST_MAP_UPDATE_US.load(Ordering::Acquire);
    let recent = last_us != 0 && gameinput::monotonic_us().saturating_sub(last_us) <= MAP_UPDATE_STALE_US;
    unsafe { is_map_active_at(base, handler, map_cam, recent) }
}

unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

unsafe fn is_widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
    unsafe {
        let vtbl = (w as *const u64).read_unaligned();
        if !ptr_ok(vtbl) {
            return false;
        }
        let flags = ((w + 0x148) as *const u32).read_unaligned();
        (flags & 0x400) == 0
            && ((w + 0x153) as *const u8).read() == 1
            && ((w + 0x155) as *const u8).read() == 1
    }
}

unsafe fn is_focus_input_active(ctrl_or_mgr: u64) -> bool {
    if !ptr_ok(ctrl_or_mgr) {
        return false;
    }
    unsafe {
        let p48 = ((ctrl_or_mgr + 0x48) as *const u64).read_unaligned();
        ptr_ok(p48) && ((p48 + 0x20) as *const u8).read() != 0
    }
}

unsafe fn top_root_widget(mut w: u64) -> u64 {
    for _ in 0..16 {
        if !ptr_ok(w) {
            break;
        }
        let parent = unsafe { ((w + 0x70) as *const u64).read_unaligned() };
        if !ptr_ok(parent) || parent == w {
            break;
        }
        w = parent;
    }
    w
}

unsafe fn widget_bounds(base: usize, w: u64) -> Option<[f32; 4]> {
    if base == 0 || !ptr_ok(w) {
        return None;
    }
    let mut rect = AlignedVec4::default();
    unsafe {
        type GetBoundsFn = unsafe extern "C" fn(u64, *mut [f32; 4]);
        let get_bounds: GetBoundsFn = std::mem::transmute(base + FWUI_GET_BOUNDS);
        get_bounds(w, &mut rect.0);
    }
    if rect.0.iter().all(|v| v.is_finite()) && rect.0[2] > 1e-4 && rect.0[3] > 1e-4 {
        Some(rect.0)
    } else {
        None
    }
}

fn rect_contains(rect: [f32; 4], px: f32, py: f32) -> Option<f32> {
    let [x, y, w, h] = rect;
    if !px.is_finite()
        || !py.is_finite()
        || !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || w <= 0.0
        || h <= 0.0
    {
        return None;
    }
    const EPS: f32 = 0.001;
    if px >= x - EPS && px <= x + w + EPS && py >= y - EPS && py <= y + h + EPS {
        Some(w * h)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum HoverAction {
    CtrlWidget {
        root_ctrl: u64,
        widget: u64,
    },
    CtrlListItem {
        root_ctrl: u64,
        list_ctrl: u64,
        list_ctrl_widget: u64,
        id0: i32,
    },
    MgrWidget {
        root_mgr: u64,
        widget: u64,
    },
    MgrListItem {
        root_mgr: u64,
        list_mgr: u64,
        list_mgr_widget: u64,
        id0: i32,
    },
}

struct HoverBest {
    area: f32,
    action: HoverAction,
}

impl HoverBest {
    fn consider(&mut self, area: f32, action: HoverAction) {
        if area > 0.0 && area < self.area {
            self.area = area;
            self.action = action;
        }
    }
}

unsafe fn find_hovered_list_item(
    base: usize,
    root_w: u64,
    px: f32,
    py: f32,
    depth: usize,
) -> Option<(i32, f32)> {
    unsafe {
        if depth > 5 || !is_widget_visible(root_w) {
            return None;
        }
        let count = ((root_w + 0x16c) as *const i32).read_unaligned();
        let arr = ((root_w + 0x170) as *const u64).read_unaligned();
        if !(1..=512).contains(&count) || !ptr_ok(arr) {
            return None;
        }
        type DynListFn = unsafe extern "C" fn(u64) -> u64;
        type ItemId0Fn = unsafe extern "C" fn(u64, i32) -> i32;
        let dyn_list: DynListFn = std::mem::transmute(base + FWUI_DYN_LIST_WIDGET);
        let item_id0: ItemId0Fn = std::mem::transmute(base + FWUI_LIST_ITEM_ID0);
        let is_list = dyn_list(root_w) != 0;

        let mut best: Option<(i32, f32)> = None;
        for i in 0..(count as usize) {
            let child = ((arr + (i * 8) as u64) as *const u64).read_unaligned();
            if !is_widget_visible(child) {
                continue;
            }
            if let Some((nested_id, nested_area)) =
                find_hovered_list_item(base, child, px, py, depth + 1)
                && best.is_none_or(|(_, b_area)| nested_area < b_area)
            {
                best = Some((nested_id, nested_area));
            }
            if is_list
                && let Some(bounds) = widget_bounds(base, child)
                && let Some(area) = rect_contains(bounds, px, py)
                && best.is_none_or(|(_, b_area)| area < b_area)
            {
                let id0 = item_id0(root_w, i as i32);
                if id0 != -1 {
                    best = Some((id0, area));
                }
            }
        }
        best
    }
}

unsafe fn walk_focus_ctrl(
    base: usize,
    root_ctrl: u64,
    node: u64,
    px: f32,
    py: f32,
    depth: usize,
    best: &mut Option<HoverBest>,
) {
    unsafe {
        if depth > 6 || !ptr_ok(node) || !is_focus_input_active(node) {
            return;
        }
        let child_count = ((node + 0x68) as *const u16).read_unaligned() as usize;
        let children = ((node + 0x60) as *const u64).read_unaligned();
        type IsFocus1Fn = unsafe extern "C" fn(u64) -> u8;
        let is_focus1: IsFocus1Fn = std::mem::transmute(base + FWUI_IS_FOCUSABLE_1);

        if child_count > 0 && child_count <= 256 && ptr_ok(children) {
            for i in 0..child_count {
                let child_ctrl = ((children + (i * 8) as u64) as *const u64).read_unaligned();
                if !ptr_ok(child_ctrl) || !is_focus_input_active(child_ctrl) {
                    continue;
                }
                let Some(cw) = widget_from_holder(((child_ctrl + 0x30) as *const u64).read_unaligned())
                else {
                    continue;
                };
                if !is_widget_visible(cw) {
                    continue;
                }
                let sub_count = ((child_ctrl + 0x68) as *const u16).read_unaligned();
                if sub_count > 0 {
                    walk_focus_ctrl(base, root_ctrl, child_ctrl, px, py, depth + 1, best);
                }
                if is_focus1(child_ctrl) == 0 {
                    continue;
                }
                if ((child_ctrl + 0x1a8) as *const u32).read_unaligned() != 0 {
                    if let Some((id0, area)) = find_hovered_list_item(base, cw, px, py, 0) {
                        let action = HoverAction::CtrlListItem {
                            root_ctrl,
                            list_ctrl: child_ctrl,
                            list_ctrl_widget: cw,
                            id0,
                        };
                        match best {
                            Some(b) => b.consider(area, action),
                            None => *best = Some(HoverBest { area, action }),
                        }
                    }
                } else if sub_count == 0
                    && let Some(bounds) = widget_bounds(base, cw)
                    && let Some(area) = rect_contains(bounds, px, py)
                {
                    let action = HoverAction::CtrlWidget {
                        root_ctrl,
                        widget: cw,
                    };
                    match best {
                        Some(b) => b.consider(area, action),
                        None => *best = Some(HoverBest { area, action }),
                    }
                }
            }
        } else if ((node + 0x1a8) as *const u32).read_unaligned() != 0
            && is_focus1(node) != 0
            && let Some(nw) = widget_from_holder(((node + 0x30) as *const u64).read_unaligned())
            && let Some((id0, area)) = find_hovered_list_item(base, nw, px, py, 0)
        {
            let action = HoverAction::CtrlListItem {
                root_ctrl,
                list_ctrl: node,
                list_ctrl_widget: nw,
                id0,
            };
            match best {
                Some(b) => b.consider(area, action),
                None => *best = Some(HoverBest { area, action }),
            }
        }
    }
}

unsafe fn walk_focus_mgr(
    base: usize,
    root_mgr: u64,
    node: u64,
    px: f32,
    py: f32,
    depth: usize,
    best: &mut Option<HoverBest>,
) {
    unsafe {
        if depth > 6 || !ptr_ok(node) || !is_focus_input_active(node) {
            return;
        }
        let child_count = ((node + 0x60) as *const u16).read_unaligned() as usize;
        let children = ((node + 0x58) as *const u64).read_unaligned();
        type IsFocus2Fn = unsafe extern "C" fn(u64) -> u8;
        let is_focus2: IsFocus2Fn = std::mem::transmute(base + FWUI_IS_FOCUSABLE_2);

        if child_count > 0 && child_count <= 256 && ptr_ok(children) {
            for i in 0..child_count {
                let child_mgr = ((children + (i * 8) as u64) as *const u64).read_unaligned();
                if !ptr_ok(child_mgr) || !is_focus_input_active(child_mgr) {
                    continue;
                }
                let Some(cw) = widget_from_holder(((child_mgr + 0x30) as *const u64).read_unaligned())
                else {
                    continue;
                };
                if !is_widget_visible(cw) {
                    continue;
                }
                let sub_count = ((child_mgr + 0x60) as *const u16).read_unaligned();
                if sub_count > 0 {
                    walk_focus_mgr(base, root_mgr, child_mgr, px, py, depth + 1, best);
                }
                if is_focus2(child_mgr) == 0 {
                    continue;
                }
                if ((child_mgr + 0x198) as *const u32).read_unaligned() != 0 {
                    if let Some((id0, area)) = find_hovered_list_item(base, cw, px, py, 0) {
                        let action = HoverAction::MgrListItem {
                            root_mgr,
                            list_mgr: child_mgr,
                            list_mgr_widget: cw,
                            id0,
                        };
                        match best {
                            Some(b) => b.consider(area, action),
                            None => *best = Some(HoverBest { area, action }),
                        }
                    }
                } else if sub_count == 0
                    && let Some(bounds) = widget_bounds(base, cw)
                    && let Some(area) = rect_contains(bounds, px, py)
                {
                    let action = HoverAction::MgrWidget {
                        root_mgr,
                        widget: cw,
                    };
                    match best {
                        Some(b) => b.consider(area, action),
                        None => *best = Some(HoverBest { area, action }),
                    }
                }
            }
        } else if ((node + 0x198) as *const u32).read_unaligned() != 0
            && is_focus2(node) != 0
            && let Some(nw) = widget_from_holder(((node + 0x30) as *const u64).read_unaligned())
            && let Some((id0, area)) = find_hovered_list_item(base, nw, px, py, 0)
        {
            let action = HoverAction::MgrListItem {
                root_mgr,
                list_mgr: node,
                list_mgr_widget: nw,
                id0,
            };
            match best {
                Some(b) => b.consider(area, action),
                None => *best = Some(HoverBest { area, action }),
            }
        }
    }
}

unsafe extern "C" fn ui_screens_before(regs: *mut Regs) {
    if leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
        || !gameinput::menu_mouse_enabled()
        || is_map_active()
        || gameinput::is_map_dragging()
        || is_radial_wheel_active()
        || !is_menu_or_paused()
    {
        return;
    }
    let Some([nx, ny]) = gameinput::take_menu_hover_cursor_if_moved() else {
        return;
    };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let regs = unsafe { &*regs };
    let count = (regs.rcx as u32) as usize;
    let screens = regs.rdx;
    if !(1..=64).contains(&count) || !ptr_ok(screens) {
        return;
    }

    let _ = std::panic::catch_unwind(|| {
        unsafe {
            let mut best: Option<HoverBest> = None;
            for idx in 0..count {
                let wrapper = ((screens + (idx * 8) as u64) as *const u64).read_unaligned();
                if !ptr_ok(wrapper) {
                    continue;
                }
                let kind = ((wrapper + 8) as *const u8).read();
                let obj = (wrapper as *const u64).read_unaligned();
                if !ptr_ok(obj) || !is_focus_input_active(obj) {
                    continue;
                }
                let Some(root_w) = widget_from_holder(((obj + 0x30) as *const u64).read_unaligned())
                else {
                    continue;
                };
                if !is_widget_visible(root_w) {
                    continue;
                }
                let top_w = top_root_widget(root_w);
                let (px, py) = if let Some([rx, ry, rw, rh]) = widget_bounds(base, top_w) {
                    (rx + nx * rw, ry + ny * rh)
                } else {
                    (nx, ny)
                };
                match kind {
                    0 => walk_focus_ctrl(base, obj, obj, px, py, 0, &mut best),
                    1 => walk_focus_mgr(base, obj, obj, px, py, 0, &mut best),
                    _ => {}
                }
            }

            let Some(HoverBest { action, .. }) = best else {
                return;
            };
            match action {
                HoverAction::CtrlWidget { root_ctrl, widget } => {
                    type SetTargetFn = unsafe extern "C" fn(u64, *const FwuiHitTarget, u32);
                    let set_target: SetTargetFn = std::mem::transmute(base + FWUI_CTRL_SET_TARGET);
                    let target = FwuiHitTarget::widget(widget);
                    set_target(root_ctrl, &target, 3);
                }
                HoverAction::CtrlListItem {
                    root_ctrl,
                    list_ctrl,
                    list_ctrl_widget,
                    id0,
                } => {
                    if list_ctrl != root_ctrl {
                        type SetTargetFn = unsafe extern "C" fn(u64, *const FwuiHitTarget, u32);
                        let set_target: SetTargetFn =
                            std::mem::transmute(base + FWUI_CTRL_SET_TARGET);
                        let target = FwuiHitTarget::widget(list_ctrl_widget);
                        set_target(root_ctrl, &target, 3);
                    }
                    if ((list_ctrl + 0x19c) as *const i32).read_unaligned() != id0 {
                        ((list_ctrl + 0x180) as *mut u32).write_unaligned(id0 as u32);
                        ((list_ctrl + 0x184) as *mut u32).write_unaligned(u32::MAX);
                        type ProcessFocusFn = unsafe extern "C" fn(u64, u32, u8);
                        let process_focus: ProcessFocusFn =
                            std::mem::transmute(base + FWUI_CTRL_PROCESS_FOCUS);
                        process_focus(list_ctrl, 3, 1);
                    }
                }
                HoverAction::MgrWidget { root_mgr, widget } => {
                    type SetTargetFn = unsafe extern "C" fn(u64, *const FwuiHitTarget, u32);
                    let set_target: SetTargetFn = std::mem::transmute(base + FWUI_MGR_SET_TARGET);
                    let target = FwuiHitTarget::widget(widget);
                    set_target(root_mgr, &target, 2);
                }
                HoverAction::MgrListItem {
                    root_mgr,
                    list_mgr,
                    list_mgr_widget,
                    id0,
                } => {
                    if list_mgr != root_mgr {
                        type SetTargetFn = unsafe extern "C" fn(u64, *const FwuiHitTarget, u32);
                        let set_target: SetTargetFn =
                            std::mem::transmute(base + FWUI_MGR_SET_TARGET);
                        let target = FwuiHitTarget::widget(list_mgr_widget);
                        set_target(root_mgr, &target, 2);
                    }
                    if ((list_mgr + 0x190) as *const i32).read_unaligned() != id0 {
                        ((list_mgr + 0x178) as *mut u32).write_unaligned(id0 as u32);
                        ((list_mgr + 0x17c) as *mut u32).write_unaligned(u32::MAX);
                        type ProcessFocusFn = unsafe extern "C" fn(u64, u32, u8);
                        let process_focus: ProcessFocusFn =
                            std::mem::transmute(base + FWUI_MGR_PROCESS_FOCUS);
                        process_focus(list_mgr, 2, 1);
                    }
                }
            }
        }
    });
}

pub fn is_radial_wheel_active() -> bool {
    if leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || is_map_active() {
        return false;
    }
    let base = BASE.load(Ordering::Acquire);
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
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if ptr_ok(mgr) {
            let entries = ((mgr + 0x20) as *const u64).read_unaligned();
            let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
            if (1..=4096).contains(&count) && ptr_ok(entries) {
                if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                    || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
                {
                    return false;
                }
                return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
            }
        }
    }
    false
}

pub fn is_pause_menu_open() -> bool {
    if leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || is_map_active() {
        return true;
    }
    let base = READ_BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    unsafe {
        if ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0 {
            return false;
        }
        if *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + EXTRA_PAUSE) as *const u32).read_unaligned() != 0
        {
            return true;
        }
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if ptr_ok(mgr) {
            let entries = ((mgr + 0x20) as *const u64).read_unaligned();
            let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
            if (1..=4096).contains(&count)
                && ptr_ok(entries)
                && hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
            {
                return true;
            }
        }
    }
    false
}

pub fn is_menu_or_paused() -> bool {
    if leila_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || is_map_active() {
        return true;
    }
    let base = BASE.load(Ordering::Acquire);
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
            return true;
        }
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if ptr_ok(mgr) {
            let entries = ((mgr + 0x20) as *const u64).read_unaligned();
            let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
            if (1..=4096).contains(&count) && ptr_ok(entries) {
                if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                    || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
                {
                    return true;
                }
                if hud_comp_visible(base, entries, count, HUD_QUICK_SELECT) {
                    return false;
                }
            }
        }
        if ((base + EXTRA_PAUSE) as *const u32).read_unaligned() != 0 {
            return true;
        }
        let modal_mgr = ((base + UI_MODAL_MGR) as *const u64).read_unaligned();
        if ptr_ok(modal_mgr) && ((modal_mgr + 0x14) as *const u32).read_unaligned() != 0 {
            return true;
        }
    }
    false
}

unsafe fn ecs_slot_ptr(
    ent_idx: usize,
    stride: usize,
    map: u64,
    pools: u64,
    comp_id: usize,
) -> Option<u64> {
    if ent_idx == INVALID_HANDLE_IDX as usize
        || !(1..=512).contains(&stride)
        || comp_id >= stride
        || !ptr_ok_u16(map)
        || !ptr_ok(pools)
    {
        return None;
    }
    unsafe {
        let slot = (map as *const u16).add(ent_idx * stride + comp_id).read_unaligned();
        if slot == 0xffff {
            return None;
        }
        let pool_base = ((pools + (comp_id * 16) as u64) as *const u64).read_unaligned();
        let elem_size = ((pools + (comp_id * 16 + 8) as u64) as *const u64).read_unaligned();
        if !ptr_ok(pool_base) || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let comp = pool_base.checked_add(u64::from(slot).checked_mul(elem_size)?)?;
        ptr_ok(comp).then_some(comp)
    }
}

unsafe fn typed_ecs_comp(
    base: usize,
    stride_rva: usize,
    map_rva: usize,
    pools_rva: usize,
    ent_handle: u32,
    expected_type_bits: u32,
    comp_id: usize,
) -> Option<u64> {
    if (ent_handle & 0x003e_0000) != expected_type_bits {
        return None;
    }
    let ent_idx = (ent_handle & INVALID_HANDLE_IDX) as usize;
    unsafe {
        let stride = ((base + stride_rva) as *const u32).read_unaligned() as usize;
        let map = ((base + map_rva) as *const u64).read_unaligned();
        let pools = ((base + pools_rva) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_id)
    }
}

unsafe fn ped_ecs_comp(base: usize, ped_handle: u32, comp_id: usize) -> Option<u64> {
    unsafe {
        typed_ecs_comp(
            base,
            PED_COMP_STRIDE,
            PED_COMP_MAP,
            PED_COMP_POOLS,
            ped_handle,
            0x0006_0000,
            comp_id,
        )
    }
}

unsafe fn ped_from_pool_ref(base: usize, ped_ref: u32) -> Option<u64> {
    let idx = ped_ref & INVALID_HANDLE_IDX;
    if idx == INVALID_HANDLE_IDX {
        return None;
    }
    unsafe {
        let mut pool = ((base + PED_POOL) as *const u64).read_unaligned();
        if !ptr_ok(pool) {
            pool = ((base + ENTITY_POOL_PED) as *const u64).read_unaligned();
        }
        if !ptr_ok(pool) {
            return None;
        }
        let storage = (pool as *const u64).read_unaligned();
        let elem_size = u64::from(((pool + 0x08) as *const u32).read_unaligned());
        let flags_ptr = ((pool + 0x28) as *const u64).read_unaligned();
        let occ_mask = ((pool + 0x30) as *const u32).read_unaligned();
        if !ptr_ok(storage)
            || !ptr_ok(flags_ptr)
            || occ_mask == 0
            || !(1..=0x4_0000).contains(&elem_size)
        {
            return None;
        }
        let flag = ((flags_ptr + u64::from(idx) * 4) as *const u32).read_unaligned();
        if (flag & occ_mask) != occ_mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(elem_size)?)?;
        if ptr_ok(ped) && ((ped + 0x30) as *const u8).read() == ENTITY_TYPE_PED {
            Some(ped)
        } else {
            None
        }
    }
}

unsafe fn vehicle_ped_is_in(base: usize, local_player: u64, ped_handle: u32) -> Option<u64> {
    if !ptr_ok(local_player) {
        return None;
    }
    unsafe {
        if ((local_player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        if let Some(comp47) = ped_ecs_comp(base, ped_handle, PED_COMP_VEHICLE) {
            let flags = ((comp47 + 0x10) as *const u32).read_unaligned();
            let veh = ((comp47 + 0x898) as *const u64).read_unaligned();
            if (flags & PED_IN_VEHICLE_BIT) != 0
                && ptr_ok(veh)
                && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE
            {
                return Some(veh);
            }
        }
        if let Some(comp46) = ped_ecs_comp(base, ped_handle, PED_COMP_VEH_ALT)
            && (((comp46 + 0xdb2) as *const u8).read() & 1) != 0
        {
            let veh = ((comp46 + 0xda0) as *const u64).read_unaligned();
            if ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        None
    }
}

unsafe fn veh_seat_comp(base: usize, veh_handle: u32) -> Option<u64> {
    if (veh_handle & 0x003e_0000) != 0x0004_0000 {
        return None;
    }
    let ent_idx = (veh_handle & INVALID_HANDLE_IDX) as usize;
    if ent_idx == INVALID_HANDLE_IDX as usize {
        return None;
    }
    let type_idx = ((veh_handle >> 17) & 0x1f) as usize;
    unsafe {
        let reg = base + GLOBAL_COMP_REGISTRY + type_idx * GLOBAL_COMP_REG_STRIDE;
        let stride = ((reg + 0x14) as *const u32).read_unaligned() as usize;
        let comp_slot = *((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8) as usize;
        if comp_slot == 0xff {
            return None;
        }
        let map = ((reg + 0x20) as *const u64).read_unaligned();
        let pools = ((reg + 0x30) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_slot)
    }
}

unsafe fn is_ped_driver_of_vehicle(base: usize, veh: u64, local_player: u64) -> bool {
    unsafe {
        let veh_handle = ((veh + 0x9c) as *const u32).read_unaligned();
        let Some(seat_comp) = veh_seat_comp(base, veh_handle) else {
            return false;
        };
        let seat_mgr = seat_comp + 0x40;
        let driver_seat = *(seat_mgr as *const u8) as usize;
        if driver_seat > 0x0f {
            return false;
        }
        let ped_ref = ((seat_mgr + 0x44 + (driver_seat * 4) as u64) as *const u32).read_unaligned();
        ped_from_pool_ref(base, ped_ref) == Some(local_player)
    }
}

unsafe fn is_aircraft_vehicle(veh: u64) -> bool {
    let veh_untagged = veh & !0x0f;
    if !ptr_ok(veh_untagged) {
        return false;
    }
    unsafe {
        let model_info = ((veh_untagged + 0x20) as *const u64).read_unaligned();
        if !ptr_ok(model_info) {
            return false;
        }
        if (((model_info + 0x99) as *const u8).read() & MODEL_TYPE_MASK) != MODEL_TYPE_VEHICLE {
            return false;
        }
        let veh_type = ((model_info + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned();
        veh_type <= 6 && ((VEH_TYPE_AIRCRAFT_MASK >> veh_type) & 1) != 0
    }
}

unsafe fn vehicle_seat_for_player(base: usize, local_player: u64) -> VehicleSeat {
    if !ptr_ok(local_player) {
        return VehicleSeat::None;
    }
    unsafe {
        let ped_handle = ((local_player + 0x9c) as *const u32).read_unaligned();
        let Some(veh) = vehicle_ped_is_in(base, local_player, ped_handle) else {
            return VehicleSeat::None;
        };
        if is_ped_driver_of_vehicle(base, veh, local_player) {
            if is_aircraft_vehicle(veh) {
                VehicleSeat::AircraftPilot
            } else {
                VehicleSeat::Driver
            }
        } else {
            VehicleSeat::Passenger
        }
    }
}

pub fn vehicle_seat() -> VehicleSeat {
    let seat = if is_menu_or_paused() {
        VehicleSeat::None
    } else {
        let base = BASE.load(Ordering::Acquire);
        if base == 0 {
            VehicleSeat::None
        } else {
            unsafe {
                let local_player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
                vehicle_seat_for_player(base, local_player)
            }
        }
    };
    let code = match seat {
        VehicleSeat::None => 0,
        VehicleSeat::Driver => 1,
        VehicleSeat::Passenger => 2,
        VehicleSeat::AircraftPilot => 3,
    };
    if LAST_LOGGED_SEAT.swap(code, Ordering::Relaxed) != code {
        tracing::info!(?seat, "vehicle seat state changed");
    }
    seat
}

pub unsafe fn install(base: usize) {
    if bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len()) == LOOK_PULL_PROLOGUE {
        READ_BASE.store(base, Ordering::Release);
    }
    leila_gpu::frame::set_pause_probe(is_pause_menu_open);
    if !gameinput::native_mouse_enabled() {
        tracing::info!("native mouse aiming disabled (LEILA_NATIVE_MOUSE=0)");
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "native mouse hook not installed: after_stub failed");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    BASE.store(base, Ordering::Release);
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
            sens = gameinput::mouse_sensitivity(),
            invert_y = gameinput::mouse_invert_y(),
            "native mouse camera hook installed (auto-releases on Map/Menu/F1; Weapon Wheel uses mouse stick; F9 toggle; [/] sens)"
        ),
        Err(e) => {
            BASE.store(0, Ordering::Release);
            tracing::warn!(
                error = %e,
                found = ?bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len()),
                "native mouse camera hook skipped: prologue at 0x140e4e3d0 differs (another title/build?)"
            );
            return;
        }
    }

    match callhook::after_stub(auto_center_after) {
        Ok(ac_stub) => {
            AUTO_CENTER_AFTER.store(ac_stub, Ordering::Relaxed);
            match unsafe {
                callhook::redirect_call(
                    base + AUTO_CENTER_CALL_SITE,
                    base + AUTO_CENTER_TARGET,
                    auto_center_before,
                )
            } {
                Ok(()) => tracing::info!(
                    site = format_args!("{:#x}", PREFERRED + AUTO_CENTER_CALL_SITE),
                    target = format_args!("{:#x}", PREFERRED + AUTO_CENTER_TARGET),
                    disabled = vehicle_auto_center_disabled(),
                    "vehicle camera auto-center hook installed (F8 / F1 toggle)"
                ),
                Err(e) => tracing::warn!(
                    error = %e,
                    "vehicle camera auto-center hook skipped: call site at 0x1407c5ee1 differs"
                ),
            }
        }
        Err(e) => tracing::warn!(
            error = %e,
            "vehicle camera auto-center hook skipped: after_stub failed"
        ),
    }

    let map_update_ok = match unsafe {
        callhook::hook_entry(base + MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE, map_update_entered)
    } {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                error = %e,
                found = ?bytes(base, MAP_UPDATE_ENTRY, MAP_UPDATE_PROLOGUE.len()),
                "live map handler hook skipped: prologue at 0x142322ea0 differs"
            );
            false
        }
    };

    if map_update_ok {
        if let Err(e) = unsafe {
            callhook::hook_entry(base + MAP_BIND_INPUT, &MAP_BIND_PROLOGUE, map_bind_entered)
        } {
            tracing::warn!(error = %e, "map bind hook skipped at 0x142323df0");
        }
        if bytes(base, MAP_UNBIND_INPUT, MAP_UNBIND_CHECK.len()) == MAP_UNBIND_CHECK {
            if let Err(e) = unsafe {
                callhook::hook_entry(
                    base + MAP_UNBIND_INPUT,
                    &MAP_UNBIND_PROLOGUE,
                    map_unbind_or_dtor_entered,
                )
            } {
                tracing::warn!(error = %e, "map unbind hook skipped at 0x142322a20");
            }
        }
        if let Err(e) = unsafe {
            callhook::hook_entry(base + MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE, map_unbind_or_dtor_entered)
        } {
            tracing::warn!(error = %e, "map dtor hook skipped at 0x142322dc0");
        }
    }

    if map_update_ok
        && bytes(base, MAP_ADD_TARGET_DELTA, MAP_ADD_TARGET_DELTA_PROLOGUE.len())
            == MAP_ADD_TARGET_DELTA_PROLOGUE
    {
        match callhook::after_stub(map_cam_returned) {
            Ok(map_stub) => {
                MAP_CAM_AFTER.store(map_stub, Ordering::Relaxed);
                match unsafe {
                    callhook::redirect_call(
                        base + MAP_GET_CAM_SITE,
                        base + MAP_GET_CAM_TARGET,
                        map_get_cam_before,
                    )
                } {
                    Ok(()) => {
                        MAP_DRAG_HOOK_ACTIVE.store(true, Ordering::Release);
                        let zoom_ok = bytes(
                            base,
                            MAP_ZOOM_STEP_PIVOT,
                            MAP_ZOOM_STEP_PIVOT_PROLOGUE.len(),
                        ) == MAP_ZOOM_STEP_PIVOT_PROLOGUE;
                        MAP_ZOOM_HOOK_ACTIVE.store(zoom_ok, Ordering::Release);
                        let raycast_ok = bytes(
                            base,
                            MAP_SCREEN_NORM_TO_WORLD,
                            MAP_SCREEN_NORM_TO_WORLD_PROLOGUE.len(),
                        ) == MAP_SCREEN_NORM_TO_WORLD_PROLOGUE;
                        MAP_RAYCAST_OK.store(raycast_ok, Ordering::Release);
                        let helpers_ok = bytes(
                            base,
                            MAP_SET_INTERIOR_MODE,
                            MAP_SET_INTERIOR_MODE_PROLOGUE.len(),
                        ) == MAP_SET_INTERIOR_MODE_PROLOGUE
                            && bytes(base, MAP_ON_DRAG_POST, MAP_ON_DRAG_POST_PROLOGUE.len())
                                == MAP_ON_DRAG_POST_PROLOGUE
                            && bytes(base, MAP_SET_CURSOR_NORM, MAP_SET_CURSOR_NORM_PROLOGUE.len())
                                == MAP_SET_CURSOR_NORM_PROLOGUE
                            && bytes(base, MAP_INIT_CURSOR, MAP_INIT_CURSOR_PROLOGUE.len())
                                == MAP_INIT_CURSOR_PROLOGUE
                            && bytes(
                                base,
                                MAP_SET_CURSOR_ACTIVE,
                                MAP_SET_CURSOR_ACTIVE_PROLOGUE.len(),
                            ) == MAP_SET_CURSOR_ACTIVE_PROLOGUE
                            && bytes(base, MAP_MARK_PANNED, MAP_MARK_PANNED_PROLOGUE.len())
                                == MAP_MARK_PANNED_PROLOGUE
                            && bytes(base, MAP_MGR_RESET_IDLE, MAP_MGR_RESET_IDLE_PROLOGUE.len())
                                == MAP_MGR_RESET_IDLE_PROLOGUE;
                        MAP_HELPERS_OK.store(helpers_ok, Ordering::Release);
                        let cursor_retain_ok = if helpers_ok {
                            match unsafe {
                                callhook::redirect_call(
                                    base + MAP_CENTER_CURSOR_SITE,
                                    base + MAP_SET_CURSOR_NORM,
                                    map_center_cursor_before,
                                )
                            } {
                                Ok(()) => true,
                                Err(e) => {
                                    tracing::warn!(
                                        error = %e,
                                        "map cursor retention hook skipped at 0x142323392"
                                    );
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        tracing::info!(
                            site = format_args!("{:#x}", PREFERRED + MAP_GET_CAM_SITE),
                            target = format_args!("{:#x}", PREFERRED + MAP_GET_CAM_TARGET),
                            add_delta = format_args!("{:#x}", PREFERRED + MAP_ADD_TARGET_DELTA),
                            zoom_ok,
                            raycast_ok,
                            helpers_ok,
                            cursor_retain_ok,
                            sens = gameinput::map_drag_sensitivity(),
                            invert = gameinput::map_drag_invert(),
                            "native 1:1 map drag & cursor-pivot zoom hooks installed"
                        );
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        "native map drag hook skipped: call site at 0x142322ec3 differs (using stick fallback)"
                    ),
                }
            }
            Err(e) => tracing::warn!(
                error = %e,
                "native map drag hook skipped: after_stub failed (using stick fallback)"
            ),
        }
    } else if map_update_ok {
        tracing::warn!(
            found = ?bytes(base, MAP_ADD_TARGET_DELTA, MAP_ADD_TARGET_DELTA_PROLOGUE.len()),
            "native map drag hook skipped: prologue at 0x1422daac0 differs (using stick fallback)"
        );
    }

    let fwui_ok = bytes(base, FWUI_GET_BOUNDS, FWUI_GET_BOUNDS_PROLOGUE.len())
        == FWUI_GET_BOUNDS_PROLOGUE
        && bytes(base, FWUI_IS_FOCUSABLE_1, FWUI_IS_FOCUSABLE_1_PROLOGUE.len())
            == FWUI_IS_FOCUSABLE_1_PROLOGUE
        && bytes(base, FWUI_IS_FOCUSABLE_2, FWUI_IS_FOCUSABLE_2_PROLOGUE.len())
            == FWUI_IS_FOCUSABLE_2_PROLOGUE
        && bytes(base, FWUI_DYN_LIST_WIDGET, FWUI_DYN_LIST_WIDGET_PROLOGUE.len())
            == FWUI_DYN_LIST_WIDGET_PROLOGUE
        && bytes(base, FWUI_LIST_ITEM_ID0, FWUI_LIST_ITEM_ID0_PROLOGUE.len())
            == FWUI_LIST_ITEM_ID0_PROLOGUE
        && bytes(base, FWUI_CTRL_PROCESS_FOCUS, FWUI_CTRL_PROCESS_FOCUS_PROLOGUE.len())
            == FWUI_CTRL_PROCESS_FOCUS_PROLOGUE
        && bytes(base, FWUI_CTRL_SET_TARGET, FWUI_CTRL_SET_TARGET_PROLOGUE.len())
            == FWUI_CTRL_SET_TARGET_PROLOGUE
        && bytes(base, FWUI_MGR_PROCESS_FOCUS, FWUI_MGR_PROCESS_FOCUS_PROLOGUE.len())
            == FWUI_MGR_PROCESS_FOCUS_PROLOGUE
        && bytes(base, FWUI_MGR_SET_TARGET, FWUI_MGR_SET_TARGET_PROLOGUE.len())
            == FWUI_MGR_SET_TARGET_PROLOGUE;
    if fwui_ok {
        match unsafe {
            callhook::hook_entry(base + UI_SCREENS_LOOP, &UI_SCREENS_LOOP_PROLOGUE, ui_screens_before)
        } {
            Ok(()) => tracing::info!(
                at = format_args!("{:#x}", PREFERRED + UI_SCREENS_LOOP),
                "native menu hover-to-select hook installed"
            ),
            Err(e) => tracing::warn!(
                error = %e,
                "native menu hover-to-select hook skipped: prologue at 0x1422bf310 differs"
            ),
        }
    } else {
        tracing::warn!("native menu hover-to-select hook skipped: fwui helper prologues differ");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct HudEntry {
        hash: u32,
        _pad: u32,
        comp: u64,
    }

    #[repr(C, align(8))]
    struct HudVtable {
        slots: [u64; 6],
    }

    #[repr(C, align(8))]
    struct HudComp {
        vtable: u64,
        _pad1: [u8; 0x2c],
        vis: u32,
        suppress: u16,
        state: u8,
        _pad2: [u8; 5],
    }

    fn make_comp(vtbl: &HudVtable, state: u8, suppress: u16, vis: u32) -> HudComp {
        HudComp {
            vtable: std::ptr::from_ref(vtbl) as u64,
            _pad1: [0; 0x2c],
            vis,
            suppress,
            state,
            _pad2: [0; 5],
        }
    }

    #[test]
    fn hud_comp_visibility_matches_engine_check() {
        let base = 0x1000_0000usize;
        let vtbl = HudVtable {
            slots: [0, 0, 0, 0, 0, (base + HUD_STD_STATE_VFN) as u64],
        };

        let hidden_preloaded = make_comp(&vtbl, 2, 0, 1);
        let visible_normal = make_comp(&vtbl, 2, 0, 0);
        let visible_forced = make_comp(&vtbl, 2, 0, 3);
        let suppressed = make_comp(&vtbl, 2, 1, 0);
        let unloaded = make_comp(&vtbl, 1, 0, 0);

        let entries = [
            HudEntry { hash: 0x01c4_6ad2, _pad: 0, comp: std::ptr::from_ref(&suppressed) as u64 },
            HudEntry { hash: 0x1111_1111, _pad: 0, comp: std::ptr::from_ref(&visible_normal) as u64 },
            HudEntry { hash: HUD_QUICK_SELECT, _pad: 0, comp: std::ptr::from_ref(&hidden_preloaded) as u64 },
            HudEntry { hash: 0x3333_3333, _pad: 0, comp: std::ptr::from_ref(&visible_forced) as u64 },
            HudEntry { hash: 0x4444_4444, _pad: 0, comp: std::ptr::from_ref(&unloaded) as u64 },
        ];
        let ptr = entries.as_ptr() as u64;

        unsafe {
            assert!(!hud_comp_visible(base, ptr, entries.len(), HUD_QUICK_SELECT));
            assert!(hud_comp_visible(base, ptr, entries.len(), 0x1111_1111));
            assert!(hud_comp_visible(base, ptr, entries.len(), 0x3333_3333));
            assert!(!hud_comp_visible(base, ptr, entries.len(), 0x01c4_6ad2));
            assert!(!hud_comp_visible(base, ptr, entries.len(), 0x4444_4444));
        }
    }

    unsafe fn write_u64(buf: &mut [u8], off: usize, val: u64) {
        unsafe { buf.as_mut_ptr().add(off).cast::<u64>().write_unaligned(val) };
    }

    unsafe fn write_u32(buf: &mut [u8], off: usize, val: u32) {
        unsafe { buf.as_mut_ptr().add(off).cast::<u32>().write_unaligned(val) };
    }

    #[test]
    fn vehicle_seat_distinguishes_none_driver_passenger_and_exited_driver() {
        let mut arena = vec![0u8; 0x0ac0_0000];
        let base = arena.as_ptr() as usize;

        let ped_idx = 2usize;
        let ped_handle: u32 = 0x0046_0000 | (ped_idx as u32);
        let other_ped_idx = 5usize;
        let other_ped_handle: u32 = 0x0046_0000 | (other_ped_idx as u32);
        let veh_idx = 3usize;
        let veh_handle: u32 = 0x0444_0000 | (veh_idx as u32);

        let mut ped_storage = [0u8; 8 * 0x100];
        let mut ped_flags = [0u32; 8];
        let mut ped_pool = [0u8; 0x40];
        let ped_storage_ptr = ped_storage.as_ptr() as u64;
        let player_ptr = ped_storage_ptr + (ped_idx * 0x100) as u64;

        let mut non_ped = [0u8; 0x100];
        #[repr(C, align(16))]
        struct AlignedVeh([u8; 0x100]);
        #[repr(C, align(8))]
        struct AlignedModelInfo([u8; 0x200]);
        let mut veh = AlignedVeh([0u8; 0x100]);
        let veh_ptr = veh.0.as_ptr() as u64;
        let mut model_info = AlignedModelInfo([0u8; 0x200]);
        let model_info_ptr = model_info.0.as_ptr() as u64;

        let ped_stride = 0x50usize;
        let mut ped_map = vec![0xffffu16; 8 * ped_stride];
        let mut ped_pools = vec![0u64; ped_stride * 2];
        let mut comp46_pool = vec![0u8; 2 * 0xe00];
        let mut comp47_pool = vec![0u8; 3 * 0x900];

        let reg_stride = 0x10usize;
        let seat_comp_slot = 0x07usize;
        let mut reg_map = vec![0xffffu16; 8 * reg_stride];
        let mut reg_pools = vec![0u64; reg_stride * 2];
        let mut seat_comp_pool = vec![0u8; 2 * 0x100];

        unsafe {
            ped_storage[ped_idx * 0x100 + 0x30] = ENTITY_TYPE_PED;
            write_u32(&mut ped_storage, ped_idx * 0x100 + 0x9c, ped_handle);
            ped_flags[ped_idx] = 0x8000_0000 | (ped_handle & 0x07fe_0000);

            ped_storage[other_ped_idx * 0x100 + 0x30] = ENTITY_TYPE_PED;
            write_u32(&mut ped_storage, other_ped_idx * 0x100 + 0x9c, other_ped_handle);
            ped_flags[other_ped_idx] = 0x8000_0000 | (other_ped_handle & 0x07fe_0000);

            non_ped[0x30] = ENTITY_TYPE_VEHICLE;
            write_u32(&mut non_ped, 0x9c, ped_handle);

            veh.0[0x30] = ENTITY_TYPE_VEHICLE;
            write_u32(&mut veh.0, 0x9c, veh_handle);

            write_u64(&mut ped_pool, 0x00, ped_storage_ptr);
            write_u32(&mut ped_pool, 0x08, 0x100);
            write_u64(&mut ped_pool, 0x28, ped_flags.as_ptr() as u64);
            write_u32(&mut ped_pool, 0x30, 0x8000_0000);
            write_u64(&mut arena, PED_POOL, ped_pool.as_ptr() as u64);

            write_u32(&mut arena, PED_COMP_STRIDE, ped_stride as u32);
            write_u64(&mut arena, PED_COMP_MAP, ped_map.as_ptr() as u64);
            write_u64(&mut arena, PED_COMP_POOLS, ped_pools.as_ptr() as u64);
            ped_map[ped_idx * ped_stride + PED_COMP_VEH_ALT] = 1;
            ped_pools[PED_COMP_VEH_ALT * 2] = comp46_pool.as_ptr() as u64;
            ped_pools[PED_COMP_VEH_ALT * 2 + 1] = 0xe00;
            ped_map[ped_idx * ped_stride + PED_COMP_VEHICLE] = 2;
            ped_pools[PED_COMP_VEHICLE * 2] = comp47_pool.as_ptr() as u64;
            ped_pools[PED_COMP_VEHICLE * 2 + 1] = 0x900;

            let reg_off = GLOBAL_COMP_REGISTRY + 2 * GLOBAL_COMP_REG_STRIDE;
            write_u32(&mut arena, reg_off + 0x14, reg_stride as u32);
            arena[reg_off + VEH_SEAT_COMP_SLOT_OFF] = seat_comp_slot as u8;
            write_u64(&mut arena, reg_off + 0x20, reg_map.as_ptr() as u64);
            write_u64(&mut arena, reg_off + 0x30, reg_pools.as_ptr() as u64);
            reg_map[veh_idx * reg_stride + seat_comp_slot] = 1;
            reg_pools[seat_comp_slot * 2] = seat_comp_pool.as_ptr() as u64;
            reg_pools[seat_comp_slot * 2 + 1] = 0x100;

            let non_ped_ptr = non_ped.as_ptr() as u64;
            let c46_off = 0xe00;
            let c47_off = 2 * 0x900;
            let seat_mgr_off = 0x100 + 0x40;

            assert_eq!(vehicle_seat_for_player(base, 0), VehicleSeat::None);
            assert_eq!(vehicle_seat_for_player(base, non_ped_ptr), VehicleSeat::None);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::None);

            write_u32(&mut comp47_pool, c47_off + 0x10, PED_IN_VEHICLE_BIT);
            write_u64(&mut comp47_pool, c47_off + 0x898, veh_ptr);
            seat_comp_pool[seat_mgr_off] = 1;
            write_u32(&mut seat_comp_pool, seat_mgr_off + 0x44 + 4, ped_handle);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Driver);

            write_u64(&mut veh.0, 0x20, model_info_ptr);
            model_info.0[0x99] = MODEL_TYPE_VEHICLE;
            for non_air in [0u32, 2, 7, 8, 9, 12] {
                write_u32(&mut model_info.0, VEH_MODEL_TYPE_OFF as usize, non_air);
                assert_eq!(
                    vehicle_seat_for_player(base, player_ptr),
                    VehicleSeat::Driver,
                    "non-aircraft eVehicleType {non_air} should stay Driver"
                );
            }
            for air in [1u32, 5, 6] {
                write_u32(&mut model_info.0, VEH_MODEL_TYPE_OFF as usize, air);
                assert_eq!(
                    vehicle_seat_for_player(base, player_ptr),
                    VehicleSeat::AircraftPilot,
                    "aircraft eVehicleType {air} should return AircraftPilot"
                );
            }
            model_info.0[0x99] = 1;
            write_u32(&mut model_info.0, VEH_MODEL_TYPE_OFF as usize, 1);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Driver);
            model_info.0[0x99] = MODEL_TYPE_VEHICLE;

            write_u32(&mut seat_comp_pool, seat_mgr_off + 0x44 + 4, other_ped_handle);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Passenger);
            write_u32(&mut model_info.0, VEH_MODEL_TYPE_OFF as usize, 0);

            write_u32(&mut seat_comp_pool, seat_mgr_off + 0x44 + 4, INVALID_HANDLE_IDX);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Passenger);
            seat_comp_pool[seat_mgr_off] = 0xff;
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Passenger);

            seat_comp_pool[seat_mgr_off] = 1;
            write_u32(&mut seat_comp_pool, seat_mgr_off + 0x44 + 4, ped_handle);
            write_u32(&mut comp47_pool, c47_off + 0x10, 0x2000);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::None);

            write_u32(&mut comp47_pool, c47_off + 0x10, 0);
            comp46_pool[c46_off + 0xdb2] = 1;
            write_u64(&mut comp46_pool, c46_off + 0xda0, veh_ptr);
            write_u64(&mut arena, PED_POOL, 0);
            write_u64(&mut arena, ENTITY_POOL_PED, ped_pool.as_ptr() as u64);
            assert_eq!(vehicle_seat_for_player(base, player_ptr), VehicleSeat::Driver);
        }
    }

    #[repr(C, align(16))]
    struct FakeAutoCenter {
        bytes: [u8; 0x180],
    }

    #[test]
    fn auto_center_hold_locks_outputs_and_zeros_spring_velocities() {
        let mut ac = FakeAutoCenter { bytes: [0xff; 0x180] };
        ac.bytes[0x17c..0x180].copy_from_slice(&0.42f32.to_ne_bytes());
        let mut out_buf = [9.0f32, 8.0, 7.0, 6.0];
        let ac_ptr = std::ptr::from_mut(&mut ac) as u64;
        unsafe {
            write_u64(&mut ac.bytes, 0xe8, out_buf.as_mut_ptr() as u64);
            apply_auto_center_hold(ac_ptr, 1.25, -0.35);

            assert_eq!(out_buf, [1.25, -0.35, 0.0, 0.0]);
            let f90 = ac.bytes.as_ptr().add(0xf0).cast::<[f32; 4]>().read_unaligned();
            assert_eq!(f90, [1.25, -0.35, 0.0, 0.0]);

            let read_f32 = |off: usize| ac.bytes.as_ptr().add(off).cast::<f32>().read_unaligned();
            for base_off in [0x48usize, 0x64usize] {
                assert_eq!(read_f32(base_off), 0.0);
                assert_eq!(read_f32(base_off + 0x04), 0.0);
                assert_eq!(read_f32(base_off + 0x10), 0.0);
                assert_eq!(read_f32(base_off + 0x18), 1.0);
            }
            assert_eq!(read_f32(0x80), 1.25);
            assert_eq!(read_f32(0x84), 0.0);
            assert_eq!(read_f32(0x90), 1.25);
            assert_eq!(read_f32(0x98), 1.0);
            assert_eq!(read_f32(0x9c), -0.35);
            assert_eq!(read_f32(0xa0), 0.0);
            assert_eq!(read_f32(0xac), -0.35);
            assert_eq!(read_f32(0xb4), 1.0);

            assert_eq!(read_f32(0x178), 0.0);
            assert!((read_f32(0x17c) - 0.42).abs() < 1e-6);
        }
    }

    #[test]
    fn vehicle_auto_center_toggle_flips_state_and_syncs_env() {
        let initial = vehicle_auto_center_disabled();
        let toggled = toggle_vehicle_auto_center();
        assert_eq!(toggled, !initial);
        assert_eq!(vehicle_auto_center_disabled(), toggled);
        assert_eq!(env_auto_center_disabled(), toggled);

        let restored = toggle_vehicle_auto_center();
        assert_eq!(restored, initial);
        assert_eq!(vehicle_auto_center_disabled(), initial);
    }

    #[test]
    fn map_active_predicate_validates_ui_handler_and_map_cam() {
        let arena = vec![0u8; 0x0760_0000];
        let base = arena.as_ptr() as usize;

        #[repr(C, align(16))]
        struct Buf([u8; 0x500]);
        let mut handler = Buf([0; 0x500]);
        let input_state = Buf([0; 0x500]);
        let mut cam_holder = Buf([0; 0x500]);
        let mut map_cam = Buf([0; 0x500]);
        let vtbl = Buf([0; 0x500]);
        let handler_ptr = handler.0.as_ptr() as u64;

        unsafe {
            assert!(!is_map_active_at(0, handler_ptr, 0, true));
            assert!(!is_map_active_at(base, 0, 0, true));

            write_u64(&mut handler.0, 0x00, (base + MAP_INPUT_HANDLER_VTABLE) as u64);
            handler.0[0x3c] = 1;
            write_u64(&mut handler.0, 0x48, input_state.0.as_ptr() as u64);
            write_u64(&mut handler.0, 0x30, cam_holder.0.as_ptr() as u64);
            write_u64(&mut cam_holder.0, 0x10, map_cam.0.as_ptr() as u64);

            write_u64(&mut map_cam.0, 0x00, vtbl.0.as_ptr() as u64);
            map_cam.0[0x153] = 1;
            map_cam.0[0x155] = 1;
            write_u64(&mut map_cam.0, 0x1c0, 0x1_0000);
            write_u32(&mut map_cam.0, 0x450, 0);

            assert!(!is_map_active_at(base, handler_ptr, 0, false));
            assert!(is_map_active_at(base, handler_ptr, 0, true));

            std::ptr::write_volatile(&mut map_cam.0[0x3cc], 0);
            write_u32(&mut map_cam.0, 0x450, 123);
            assert!(is_map_active_at(base, handler_ptr, 0, true));

            write_u64(&mut handler.0, 0x00, (base + MAP_INPUT_HANDLER_VTABLE + 8) as u64);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            write_u64(&mut handler.0, 0x00, (base + MAP_INPUT_HANDLER_VTABLE) as u64);

            std::ptr::write_volatile(&mut handler.0[0x3c], 0);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            std::ptr::write_volatile(&mut handler.0[0x3c], 1);

            write_u64(&mut handler.0, 0x48, 0);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            write_u64(&mut handler.0, 0x48, input_state.0.as_ptr() as u64);
            assert!(is_map_active_at(base, handler_ptr, 0, true));

            std::ptr::write_volatile(&mut map_cam.0[0x153], 0);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            std::ptr::write_volatile(&mut map_cam.0[0x153], 1);

            write_u32(&mut map_cam.0, 0x148, 0x400);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            write_u32(&mut map_cam.0, 0x148, 0);

            write_u64(&mut map_cam.0, 0x1c0, 0);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            write_u64(&mut map_cam.0, 0x1c0, 0x1_0000);
            assert!(is_map_active_at(base, handler_ptr, 0, true));

            write_u64(&mut cam_holder.0, 0x10, 0x123);
            assert!(!is_map_active_at(base, handler_ptr, 0, true));
            assert!(is_map_active_at(base, handler_ptr, map_cam.0.as_ptr() as u64, true));
        }
    }

    #[test]
    fn fwui_rect_contains_and_widget_state_guards() {
        let rect = [0.25, 0.40, 0.30, 0.08];
        let area = rect_contains(rect, 0.35, 0.44).expect("inside rect");
        assert!((area - 0.024).abs() < 1e-6);
        assert!(rect_contains(rect, 0.2495, 0.40).is_some());
        assert!(rect_contains(rect, 0.10, 0.44).is_none());
        assert!(rect_contains(rect, 0.35, 0.55).is_none());
        assert!(rect_contains([0.2, 0.2, 0.0, 0.1], 0.2, 0.25).is_none());
        assert!(rect_contains(rect, f32::NAN, 0.44).is_none());

        #[repr(C, align(8))]
        struct Buf([u8; 0x200]);
        let mut holder = Buf([0; 0x200]);
        let mut widget = Buf([0; 0x200]);
        let mut ctrl = Buf([0; 0x200]);
        let mut input_state = Buf([0; 0x200]);
        let vtbl = Buf([0; 0x200]);

        unsafe {
            assert_eq!(widget_from_holder(0), None);
            write_u64(&mut holder.0, 0x10, widget.0.as_ptr() as u64);
            let wptr = widget.0.as_ptr() as u64;
            assert_eq!(widget_from_holder(holder.0.as_ptr() as u64), Some(wptr));

            assert!(!is_widget_visible(0));
            assert!(!is_widget_visible(wptr));
            write_u64(&mut widget.0, 0x00, vtbl.0.as_ptr() as u64);
            widget.0[0x153] = 1;
            widget.0[0x155] = 1;
            assert!(is_widget_visible(wptr));
            write_u32(&mut widget.0, 0x148, 0x400);
            assert!(!is_widget_visible(wptr));
            write_u32(&mut widget.0, 0x148, 0);
            std::ptr::write_volatile(&mut widget.0[0x155], 0);
            assert!(!is_widget_visible(wptr));

            let cptr = ctrl.0.as_ptr() as u64;
            assert!(!is_focus_input_active(0));
            assert!(!is_focus_input_active(cptr));
            write_u64(&mut ctrl.0, 0x48, input_state.0.as_ptr() as u64);
            assert!(!is_focus_input_active(cptr));
            std::ptr::write_volatile(&mut input_state.0[0x20], 1);
            assert!(is_focus_input_active(cptr));
        }
    }

    #[test]
    fn map_drag_world_delta_rotates_scales_and_inverts() {
        let d0 = map_drag_world_delta(10, 20, 0.0, 2.0, 2.0, false);
        assert!((d0[0] - (-10.0)).abs() < 1e-4 && (d0[1] - 20.0).abs() < 1e-4, "{d0:?}");

        let d_zoom = map_drag_world_delta(10, 20, 0.0, 4.0, 2.0, false);
        assert!((d_zoom[0] - (-5.0)).abs() < 1e-4 && (d_zoom[1] - 10.0).abs() < 1e-4, "{d_zoom:?}");

        let d90 = map_drag_world_delta(10, 20, 90.0, 2.0, 2.0, false);
        assert!((d90[0] - 20.0).abs() < 1e-4 && (d90[1] - 10.0).abs() < 1e-4, "{d90:?}");

        let dinv = map_drag_world_delta(10, 20, 0.0, 2.0, 2.0, true);
        assert!((dinv[0] - 10.0).abs() < 1e-4 && (dinv[1] - (-20.0)).abs() < 1e-4, "{dinv:?}");

        let dnan = map_drag_world_delta(10, 0, f32::NAN, 0.0, 2.0, false);
        assert!(dnan[0].is_finite() && dnan[1].is_finite());
        assert!((dnan[0] - (-20.0)).abs() < 1e-4);
    }

    #[test]
    fn clamp_drag_ray_pair_preserves_interior_and_recenters_horizon_or_oob() {
        let interior = clamp_drag_ray_pair([0.4, 0.5], [0.45, 0.55]);
        assert_eq!(interior, ([0.4, 0.5], [0.45, 0.55]));

        let horizon = clamp_drag_ray_pair([0.5, 0.05], [0.6, 0.10]);
        assert!((horizon.0[0] - 0.45).abs() < 1e-6);
        assert!((horizon.0[1] - 0.475).abs() < 1e-6);
        assert!((horizon.1[0] - 0.55).abs() < 1e-6);
        assert!((horizon.1[1] - 0.525).abs() < 1e-6);

        let oob = clamp_drag_ray_pair([-0.2, 0.5], [1.1, 0.5]);
        assert!((oob.0[0] - 0.1).abs() < 1e-6);
        assert!((oob.1[0] - 0.9).abs() < 1e-6);
        assert!((oob.0[1] - 0.5).abs() < 1e-6 && (oob.1[1] - 0.5).abs() < 1e-6);
    }
}
