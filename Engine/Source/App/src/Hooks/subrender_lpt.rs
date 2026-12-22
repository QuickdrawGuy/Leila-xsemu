use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use leila_game::subrender::Subrender;

const BUILT: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LptMode {
    Off,
    TopN(usize),
    Dynamic,
    All,
}

fn parse_mode(value: Option<&str>) -> LptMode {
    let Some(text) = value else {
        return LptMode::Off;
    };
    let s = text.trim().to_ascii_lowercase();
    match s.as_str() {
        "" | "0" | "off" | "false" | "no" => LptMode::Off,
        "all" | "full" => LptMode::All,
        "dyn" | "dynamic" | "auto" => LptMode::Dynamic,
        "top6" => LptMode::TopN(6),
        "1" | "on" | "true" | "top4" => LptMode::TopN(4),
        _ => match s.parse::<usize>() {
            Ok(0) => LptMode::Off,
            Ok(n) => LptMode::TopN(n.min(32)),
            Err(_) => LptMode::Off,
        },
    }
}

fn lpt_mode() -> LptMode {
    static MODE: OnceLock<LptMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var("LEILA_SUBRENDER_LPT").ok().as_deref());
        if mode != LptMode::Off {
            tracing::info!("subrender LPT: mode={mode:?} (LEILA_SUBRENDER_LPT)");
        }
        mode
    })
}

static LPT_BASE: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_LEN: AtomicUsize = AtomicUsize::new(0);
static LPT_PENDING_EVENTS: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

static LPT_EMA_US: [AtomicU32; 512] = [const { AtomicU32::new(0) }; 512];

static LPT_WORKERS: AtomicUsize = AtomicUsize::new(BUILT);
static LPT_WAVE_EPOCH: AtomicU64 = AtomicU64::new(0);
static LPT_WAVE_HOISTED_N: AtomicU32 = AtomicU32::new(0);
static LPT_WAVE_POPS: AtomicU32 = AtomicU32::new(0);
static ACTIVE_DYN_HOISTED: AtomicU32 = AtomicU32::new(0);
static DYN_HOIST_COUNT: AtomicU64 = AtomicU64::new(0);
static DYN_UNREADY_SKIP: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static TLS_DYN_HOISTED_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[inline]
fn lpt_max_hoisted(count: usize) -> usize {
    let workers = LPT_WORKERS.load(Ordering::Relaxed).max(BUILT);
    workers.saturating_sub(2).min(count.saturating_sub(2))
}

#[inline]
fn lpt_release_hoisted_slot() {
    let prev_epoch = TLS_DYN_HOISTED_EPOCH.with(|c| c.replace(0));
    if prev_epoch != 0 && prev_epoch == LPT_WAVE_EPOCH.load(Ordering::Acquire) {
        let _ = ACTIVE_DYN_HOISTED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(v.saturating_sub(1))
        });
    }
}

fn lpt_dep_cfg() -> (bool, usize, &'static str) {
    static DEP_CFG: OnceLock<(bool, usize, &'static str)> = OnceLock::new();
    *DEP_CFG.get_or_init(|| {
        let s = std::env::var("LEILA_LPT_HOIST_DEP")
            .ok()
            .unwrap_or_else(|| "cap6".to_string())
            .trim()
            .to_ascii_lowercase();
        match s.as_str() {
            "0" | "off" | "false" | "no" => (false, 128, "off"),
            "cap5" => (true, 5, "cap5"),
            "cap7" => (true, 7, "cap7"),
            "ready" => (true, 128, "ready"),
            _ => (true, 6, "cap6"),
        }
    })
}

fn lpt_dynamic_pop_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("LEILA_LPT_DYNAMIC_POP").ok().as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        tracing::info!("perf: dynamic ready-aware subrender pop + collision-free EMA (LEILA_LPT_DYNAMIC_POP) on={on}");
        on
    })
}

#[inline]
fn ema_next(old: u32, dt_us: u32) -> u32 {
    let clamped = dt_us.min(50_000);
    if old == 0 {
        clamped
    } else {
        ((old as u64 * 7 + clamped as u64) >> 3) as u32
    }
}

#[inline]
fn lpt_ema_update(slot: usize, dt_us: u32) {
    let cell = &LPT_EMA_US[slot & 0x1FF];
    let old = cell.load(Ordering::Relaxed);
    cell.store(ema_next(old, dt_us), Ordering::Relaxed);
}

#[inline]
fn lpt_ema_slot(_phase: usize, base: usize, fn_ptr: usize, pid: u32) -> usize {
    let fn_rva = fn_ptr.wrapping_sub(base);
    if lpt_dynamic_pop_enabled() {
        let h = ((pid as usize).wrapping_mul(0x9E37_79B9) ^ (fn_rva >> 4).wrapping_mul(0x85EB_CA6B)) >> 4;
        h & 0x1FF
    } else {
        (pid as usize) & 0x7F
    }
}

#[inline]
fn lpt_phase_weight(pid: u32, fn_rva: usize) -> u16 {
    match fn_rva {
        0x015b_4aa0 => 230,
        0x0125_8ad0 => 100,
        0x00f0_8d20 => 95,
        0x0111_c540 => match pid {
            25 => 92,
            24 => 62,
            _ => 37,
        },
        0x0093_cd10 => 79,
        0x00dc_0120 => 59,
        0x00fd_2d80 => 57,
        0x0047_df60 => if pid == 84 { 55 } else { 25 },
        0x004a_db60 => 41,
        0x0135_3d40 => 36,
        0x00d3_ac60 => 34,
        0x00c0_2530 => 30,
        0x0130_4dd0 => 28,
        0x011c_e190 => 25,
        0x0107_cbb0 => 24,
        0x0115_44b0 => 22,
        0x0122_d9c0 => 20,
        0x00d0_1b10 => 19,
        0x0065_7280 => 14,
        _ => 0,
    }
}

#[inline]
fn phase_weight(phase: usize, base: usize, fn_ptr: usize, pid: u32, fn_rva: usize, use_ema: bool) -> u32 {
    let ema = if use_ema {
        LPT_EMA_US[lpt_ema_slot(phase, base, fn_ptr, pid)].load(Ordering::Relaxed)
    } else {
        0
    };
    if ema > 0 {
        ema
    } else {
        u32::from(lpt_phase_weight(pid, fn_rva)) * 100
    }
}

pub fn flush_pending_wakes() {
    let n = LPT_PENDING_LEN.swap(0, Ordering::AcqRel);
    if n == 0 {
        return;
    }
    let base = LPT_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    unsafe {
        let set_event: extern "system" fn(usize) -> usize = std::mem::transmute(base + 0x5930);
        for i in 0..n.min(16) {
            let ev = LPT_PENDING_EVENTS[i].load(Ordering::Relaxed);
            if ev != 0 {
                set_event(ev);
            }
        }
    }
}

extern "system" fn lpt_defer_wake(event: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    let set_event: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x5930) };
    if lpt_mode() == LptMode::Off {
        return set_event(event);
    }
    let idx = LPT_PENDING_LEN.load(Ordering::Relaxed);
    if idx < LPT_PENDING_EVENTS.len() {
        LPT_PENDING_EVENTS[idx].store(event, Ordering::Relaxed);
        LPT_PENDING_LEN.store(idx + 1, Ordering::Release);
        1
    } else {
        set_event(event)
    }
}

extern "system" fn lpt_lock_and_wake(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let res = lock_fn(mutex);

    let pending = LPT_PENDING_LEN.load(Ordering::Acquire);
    if pending == 0 {
        return res;
    }
    crate::rage_opt::bump_frame_epoch();
    LPT_WAVE_EPOCH.fetch_add(1, Ordering::AcqRel);
    LPT_WAVE_HOISTED_N.store(0, Ordering::Release);
    LPT_WAVE_POPS.store(0, Ordering::Release);
    ACTIVE_DYN_HOISTED.store(0, Ordering::Release);

    let mode = lpt_mode();
    if mode != LptMode::Off {
        unsafe {
            let ring = (base + 0x9C3_BA30) as *mut usize;
            let write_idx = ((base + 0x9C3_BE48) as *const u32).read_volatile() as usize;
            let read_idx = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
            let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;

            if count > 1 && count <= 120 && (read_idx + count) % 128 == write_idx % 128 {
                let mut tasks: [(usize, u32, u8); 128] = [(0, 0, 0); 128];
                let use_ema = matches!(mode, LptMode::Dynamic | LptMode::All);
                let (allow_dep, cap_hoist, dep_mode_name) = lpt_dep_cfg();
                let mut dep_total = 0u32;
                let mut dep_ready = 0u32;
                let mut dep_neg = 0u32;
                let mut dep_zero = 0u32;
                let mut dep_pos = 0u32;
                for j in 0..count {
                    let ptr = ring.add((read_idx + 1 + j) % 128).read();
                    let weight: u32 = if ptr != 0 {
                        let phase = (ptr as *const usize).read();
                        if phase != 0 {
                            let dep_sem = (phase as *const usize).read();
                            let is_ready = if dep_sem == 0 {
                                true
                            } else {
                                dep_total += 1;
                                let sem_val = (*(dep_sem as *const std::sync::atomic::AtomicI32)).load(Ordering::Acquire);
                                if sem_val < 0 {
                                    dep_neg += 1;
                                    dep_ready += 1;
                                    allow_dep
                                } else if sem_val == 0 {
                                    dep_zero += 1;
                                    false
                                } else {
                                    dep_pos += 1;
                                    false
                                }
                            };
                            if is_ready {
                                let fn_ptr = ((phase + 0x08) as *const usize).read();
                                let pid = ((phase + 0x1C) as *const u32).read();
                                let fn_rva = fn_ptr.wrapping_sub(base);
                                phase_weight(phase, base, fn_ptr, pid, fn_rva, use_ema)
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    tasks[j] = (ptr, weight, j as u8);
                }
                static DEP_LOG_N: AtomicU64 = AtomicU64::new(0);
                if dep_total > 0 {
                    let n = DEP_LOG_N.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n == 5 || n == 200 || n == 2000 {
                        tracing::info!(
                            "subrender LPT dep_sem stats (wave {n}): count={count} dep_total={dep_total} neg={dep_neg} zero={dep_zero} pos={dep_pos} ready={dep_ready} mode={dep_mode_name} dyn_hoists={} unready_skips={}",
                            DYN_HOIST_COUNT.load(Ordering::Relaxed),
                            DYN_UNREADY_SKIP.load(Ordering::Relaxed),
                        );
                    }
                }

                let mut out: [usize; 128] = [0; 128];
                let max_hoisted = lpt_max_hoisted(count);
                let mut hoisted_at_start = 0usize;
                match mode {
                    LptMode::Off => {}
                    LptMode::All => {
                        tasks[..count].sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
                        for j in 0..count {
                            out[j] = tasks[j].0;
                        }
                        hoisted_at_start = max_hoisted;
                    }
                    LptMode::Dynamic => {
                        const HEAVY_US: u32 = 1_200;
                        let mut heavy: [(usize, u32, u8); 128] = [(0, 0, 0); 128];
                        let mut heavy_n = 0usize;
                        for j in 0..count {
                            if tasks[j].1 >= HEAVY_US {
                                heavy[heavy_n] = tasks[j];
                                heavy_n += 1;
                            }
                        }
                        heavy[..heavy_n].sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
                        let take_n = heavy_n.min(cap_hoist).min(max_hoisted);
                        let mut chosen = [false; 128];
                        let mut out_len = 0usize;
                        for j in 0..take_n {
                            chosen[heavy[j].2 as usize] = true;
                            out[out_len] = heavy[j].0;
                            out_len += 1;
                        }
                        hoisted_at_start = out_len;
                        for j in 0..count {
                            if !chosen[j] {
                                out[out_len] = tasks[j].0;
                                out_len += 1;
                            }
                        }
                    }
                    LptMode::TopN(n) => {
                        let mut chosen = [false; 128];
                        let mut out_len = 0usize;
                        for _ in 0..n.min(max_hoisted) {
                            let mut best_j: Option<usize> = None;
                            let mut best_w = 0u32;
                            for j in 0..count {
                                if !chosen[j] && tasks[j].1 > best_w {
                                    best_w = tasks[j].1;
                                    best_j = Some(j);
                                }
                            }
                            let Some(bj) = best_j else { break };
                            chosen[bj] = true;
                            out[out_len] = tasks[bj].0;
                            out_len += 1;
                        }
                        hoisted_at_start = out_len;
                        for j in 0..count {
                            if !chosen[j] {
                                out[out_len] = tasks[j].0;
                                out_len += 1;
                            }
                        }
                    }
                }

                for j in 0..count {
                    ring.add((read_idx + 1 + j) % 128).write(out[j]);
                }
                LPT_WAVE_HOISTED_N.store(hoisted_at_start as u32, Ordering::Release);
            }
        }
    }

    flush_pending_wakes();
    res
}

#[inline]
unsafe fn lpt_eval_phase(phase: usize, base: usize, use_ema: bool) -> (bool, u32) {
    unsafe {
        if phase == 0 {
            return (true, 0);
        }
        let dep_sem = (phase as *const usize).read();
        let ready = if dep_sem == 0 {
            true
        } else {
            (*(dep_sem as *const std::sync::atomic::AtomicI32)).load(Ordering::Acquire) < 0
        };
        if !ready {
            return (false, 0);
        }
        let fn_ptr = ((phase + 0x08) as *const usize).read();
        let pid = ((phase + 0x1C) as *const u32).read();
        let fn_rva = fn_ptr.wrapping_sub(base);
        (true, phase_weight(phase, base, fn_ptr, pid, fn_rva, use_ema))
    }
}

extern "system" fn lpt_worker_lock_and_pick(mutex: usize) -> usize {
    let base = LPT_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    let lock_fn: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let res = lock_fn(mutex);

    lpt_release_hoisted_slot();

    if lpt_mode() == LptMode::Off || !lpt_dynamic_pop_enabled() {
        return res;
    }

    unsafe {
        let count = ((base + 0x9C3_BE50) as *const u32).read_volatile() as usize;
        if count == 0 || count > 120 {
            return res;
        }
        let read_idx = ((base + 0x9C3_BE4C) as *const u32).read_volatile() as usize;
        let ring = (base + 0x9C3_BA30) as *mut usize;
        let slot0 = (read_idx + 1) & 127;
        let head_ptr = ring.add(slot0).read();
        if head_ptr == 0 {
            return res;
        }

        let pop_idx = LPT_WAVE_POPS.fetch_add(1, Ordering::Relaxed);
        let hoisted_at_start = LPT_WAVE_HOISTED_N.load(Ordering::Acquire);
        let wave_epoch = LPT_WAVE_EPOCH.load(Ordering::Acquire);
        if pop_idx < hoisted_at_start {
            ACTIVE_DYN_HOISTED.fetch_add(1, Ordering::AcqRel);
            TLS_DYN_HOISTED_EPOCH.with(|c| c.set(wave_epoch));
            return res;
        }
        let workers = LPT_WORKERS.load(Ordering::Relaxed).max(BUILT) as u32;
        if pop_idx < workers || count <= 1 {
            return res;
        }
        let max_hoisted = workers.saturating_sub(2);
        if ACTIVE_DYN_HOISTED.load(Ordering::Acquire) >= max_hoisted {
            return res;
        }

        let use_ema = matches!(lpt_mode(), LptMode::Dynamic | LptMode::All);
        let (allow_dep, _, _) = lpt_dep_cfg();
        let head_phase = (head_ptr as *const usize).read();
        let (head_ready, head_w) = lpt_eval_phase(head_phase, base, use_ema);

        let mut best_j = 0usize;
        let mut best_w = 0u32;
        for j in 1..count {
            let ptr = ring.add((read_idx + 1 + j) & 127).read();
            if ptr == 0 {
                break;
            }
            let phase = (ptr as *const usize).read();
            if !allow_dep && phase != 0 && (phase as *const usize).read() != 0 {
                continue;
            }
            let (ready, w) = lpt_eval_phase(phase, base, use_ema);
            if ready && w > best_w {
                best_w = w;
                best_j = j;
            }
        }

        const DYN_HEAVY_US: u32 = 3_000;
        let should_hoist = best_j > 0
            && ((!head_ready) || (best_w >= DYN_HEAVY_US && best_w > head_w));
        if should_hoist {
            let best_ptr = ring.add((read_idx + 1 + best_j) & 127).read();
            for k in (1..=best_j).rev() {
                let src = (read_idx + 1 + k - 1) & 127;
                let dst = (read_idx + 1 + k) & 127;
                ring.add(dst).write(ring.add(src).read());
            }
            ring.add(slot0).write(best_ptr);
            ACTIVE_DYN_HOISTED.fetch_add(1, Ordering::AcqRel);
            TLS_DYN_HOISTED_EPOCH.with(|c| c.set(wave_epoch));
            if !head_ready {
                DYN_UNREADY_SKIP.fetch_add(1, Ordering::Relaxed);
            } else {
                DYN_HOIST_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    res
}

#[inline]
fn now_us() -> u64 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

extern "system" fn lpt_exec_task(task: usize, gctx: usize, async_ctx: usize) -> u64 {
    let base = LPT_BASE.load(Ordering::Relaxed);
    let mut ema_slot: Option<usize> = None;
    if task != 0 && base != 0 {
        unsafe {
            let phase = (task as *const usize).read();
            if phase != 0 {
                let fn_ptr = ((phase + 0x08) as *const usize).read();
                let pid = ((phase + 0x1C) as *const u32).read();
                ema_slot = Some(lpt_ema_slot(phase, base, fn_ptr, pid));
            }
        }
    }
    let track_ema = ema_slot.is_some() && matches!(lpt_mode(), LptMode::Dynamic | LptMode::All);
    let t0 = if track_ema { now_us() } else { 0 };
    let exec: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(base + 0x43C_4370) };
    let res = exec(task, gctx, async_ctx);
    if track_ema && t0 != 0 {
        let dt = now_us().saturating_sub(t0);
        if let Some(slot) = ema_slot {
            lpt_ema_update(slot, dt as u32);
        }
    }
    lpt_release_hoisted_slot();
    res
}

pub fn install(s: &'static Subrender, base: usize, threads: usize) {
    if lpt_mode() == LptMode::Off {
        return;
    }
    if s.run_phases != 0x43C_38A0 {
        tracing::warn!("subrender LPT: unsupported build layout (run_phases={:#x})", s.run_phases);
        return;
    }
    const WAKE_OLD: [u8; 5] = [0xE8, 0xB1, 0x18, 0xC4, 0xFB];
    const LOCK_OLD: [u8; 5] = [0xE8, 0xFA, 0x7A, 0xAD, 0x00];
    const POP_LOCK_OLD: [u8; 5] = [0xE8, 0x8F, 0x73, 0xAD, 0x00];
    const EXEC_OLD: [u8; 5] = [0xE8, 0x5C, 0x00, 0x00, 0x00];
    let sites: [(&str, usize, [u8; 5]); 4] = [
        ("wake", 0x43C_407A, WAKE_OLD),
        ("lock", 0x43C_3B41, LOCK_OLD),
        ("pop-lock", 0x43C_42AC, POP_LOCK_OLD),
        ("exec", 0x43C_430F, EXEC_OLD),
    ];
    for (name, rva, old) in sites {
        let bytes = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, old.len()) };
        if bytes != old {
            tracing::warn!("subrender LPT: {name} site title+{rva:#x} bytes differ; not installed");
            return;
        }
    }
    LPT_BASE.store(base, Ordering::Release);
    LPT_WORKERS.store(threads.max(BUILT), Ordering::Release);
    unsafe {
        if let Err(e) = leila_loader::call_site(base + 0x43C_407A, &WAKE_OLD, lpt_defer_wake as *const () as usize) {
            tracing::warn!("subrender LPT: wake hook not placed: {e}");
            return;
        }
        if let Err(e) = leila_loader::call_site(base + 0x43C_3B41, &LOCK_OLD, lpt_lock_and_wake as *const () as usize) {
            tracing::warn!("subrender LPT: lock hook not placed: {e}");
            return;
        }
        if let Err(e) = leila_loader::call_site(base + 0x43C_42AC, &POP_LOCK_OLD, lpt_worker_lock_and_pick as *const () as usize) {
            tracing::warn!("subrender LPT: worker pop-lock hook not placed: {e}");
        }
        if let Err(e) = leila_loader::call_site(base + 0x43C_430F, &EXEC_OLD, lpt_exec_task as *const () as usize) {
            tracing::warn!("subrender LPT: exec hook not placed: {e}");
        }
    }
    tracing::info!("subrender LPT: installed (mode={:?}, workers={threads})", lpt_mode());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mode_defaults_off_and_understands_the_fork_words() {
        assert_eq!(parse_mode(None), LptMode::Off);
        for off in ["", "0", "off", "false", "no", " OFF "] {
            assert_eq!(parse_mode(Some(off)), LptMode::Off, "{off:?}");
        }
        for dynamic in ["dynamic", "dyn", "auto"] {
            assert_eq!(parse_mode(Some(dynamic)), LptMode::Dynamic, "{dynamic:?}");
        }
        assert_eq!(parse_mode(Some("all")), LptMode::All);
        assert_eq!(parse_mode(Some("full")), LptMode::All);
        assert_eq!(parse_mode(Some("top6")), LptMode::TopN(6));
        assert_eq!(parse_mode(Some("1")), LptMode::TopN(4));
        assert_eq!(parse_mode(Some("top4")), LptMode::TopN(4));
        assert_eq!(parse_mode(Some("3")), LptMode::TopN(3));
        assert_eq!(parse_mode(Some("999")), LptMode::TopN(32));
        assert_eq!(parse_mode(Some("nonsense")), LptMode::Off);
    }

    #[test]
    fn phase_weights_match_the_fork_seed_table() {
        assert_eq!(lpt_phase_weight(1, 0x015b_4aa0), 230);
        assert_eq!(lpt_phase_weight(11, 0x0125_8ad0), 100);
        assert_eq!(lpt_phase_weight(25, 0x0111_c540), 92);
        assert_eq!(lpt_phase_weight(24, 0x0111_c540), 62);
        assert_eq!(lpt_phase_weight(23, 0x0111_c540), 37);
        assert_eq!(lpt_phase_weight(84, 0x0047_df60), 55);
        assert_eq!(lpt_phase_weight(83, 0x0047_df60), 25);
        assert_eq!(lpt_phase_weight(1, 0x1111_1111), 0);
    }

    #[test]
    fn ema_starts_at_sample_weights_by_eighth_and_clamps() {
        assert_eq!(ema_next(0, 500), 500);
        assert_eq!(ema_next(0, 99_999), 50_000);
        assert_eq!(ema_next(800, 1600), 900);
        assert_eq!(ema_next(800, 0), 700);
    }
}
