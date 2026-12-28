use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static FENCE_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_COMPARE: AtomicUsize = AtomicUsize::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static FAST_HITS: AtomicU64 = AtomicU64::new(0);
static SPIN_HITS: AtomicU64 = AtomicU64::new(0);
static WAKE_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);

pub fn fence_wait(blake3_hex: &str, base: usize) {
    if !leila_hle::opt_fence_wait() {
        return;
    }
    let Some(hook) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.fence_wait) else {
        tracing::debug!("hook: fence wait is unavailable for this build");
        return;
    };
    DEFAULT_COMPARE.store(base + hook.default_compare, Ordering::Relaxed);
    let f = hook.wait;
    match unsafe {
        leila_loader::detour(
            base + f.rva, f.entry, f.rip_relative, fence_wait_detour as *const () as usize, &FENCE_WAIT_ORIG,
        )
    } {
        Ok(()) => tracing::info!("hook: installed title fence wait"),
        Err(error) => tracing::warn!(%error, "hook: could not install title fence wait"),
    }
}

#[repr(C)]
struct FenceDesc {
    context: usize,
    compare: usize,
}

fn fence_reached(observed: u64, expected: u64) -> bool {
    observed.wrapping_sub(expected) & 0x0080_0000_0000_0000 == 0
}

const FENCE_WAIT_TIMEOUT_MS: u32 = 25;

extern "system" fn fence_wait_detour(obj: *const c_void, expected: u64, desc: *const FenceDesc, mode: u8) {
    let fallback = || {
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
        type Original = extern "system" fn(*const c_void, u64, *const FenceDesc, u8);
        let original: Original = unsafe { std::mem::transmute(FENCE_WAIT_ORIG.load(Ordering::Acquire)) };
        original(obj, expected, desc, mode);
    };
    if obj.is_null() || desc.is_null() {
        return fallback();
    }
    let desc = unsafe { &*desc };
    if desc.context != 0 || desc.compare != DEFAULT_COMPARE.load(Ordering::Relaxed) {
        return fallback();
    }
    type Address = extern "system" fn(*const c_void) -> u64;
    let get_address: Address = unsafe {
        let vtable = *obj.cast::<*const usize>();
        std::mem::transmute(*vtable.add(0x60 / size_of::<usize>()))
    };
    let addr = get_address(obj);
    if addr == 0 || addr & 7 != 0 {
        return fallback();
    }
    let value = unsafe { &*(addr as *const AtomicU64) };
    let mut observed = value.load(Ordering::Acquire);
    if observed == u64::MAX {
        return fallback();
    }
    if fence_reached(observed, expected) {
        FAST_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    for _ in 0..64 {
        std::hint::spin_loop();
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            SPIN_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    loop {
        let woken = unsafe { leila_hle::wait_on_address(addr as *const c_void, (&raw const observed).cast(), 8, FENCE_WAIT_TIMEOUT_MS) };
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            let hit = if woken { &WAKE_HITS } else { &TIMEOUT_HITS };
            let hits = hit.fetch_add(1, Ordering::Relaxed) + 1;
            if hits == 1 || (hits >= 64 && hits.is_power_of_two()) || hits.is_multiple_of(4096) {
                tracing::info!(
                    fast_hits = FAST_HITS.load(Ordering::Relaxed),
                    spin_hits = SPIN_HITS.load(Ordering::Relaxed),
                    wake_hits = WAKE_HITS.load(Ordering::Relaxed),
                    timeout_hits = TIMEOUT_HITS.load(Ordering::Relaxed),
                    timeouts = TIMEOUTS.load(Ordering::Relaxed),
                    fallbacks = FALLBACKS.load(Ordering::Relaxed),
                    "hook: title fence wait counters"
                );
            }
            return;
        }
        if !woken {
            TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = leila_game::hooks::hooks(blake3_hex).filter(|h| !h.constant_alignments.is_empty()) else {
        tracing::warn!("hook: none for this build (constant buffer uploads): tables' constant views are copied");
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        .filter(|&&rva| match unsafe {
            leila_loader::patch(base + rva, &[0x41, 0xB8, 0x10, 0, 0, 0], &[0x41, 0xB8, 0, 1, 0, 0])
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

static AUDIO_NO_OUTPUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "C" fn audio_output_mode(regs: *mut leila_loader::callhook::Regs) {
    let on = unsafe { (*regs).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(on, Ordering::Relaxed);
    match audio_output_note(on, was, leila_hle::modules::lifecycle::ending()) {
        Some(false) => tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        ),
        Some(true) => tracing::info!("audio: the title has an output again"),
        None => {}
    }
}

fn audio_output_note(on: bool, was: bool, ending: bool) -> Option<bool> {
    (on != was && !ending).then_some(!on)
}

#[cfg(test)]
#[test]
fn a_title_that_ends_is_not_said_to_run_without_sound() {
    assert_eq!(audio_output_note(true, false, false), Some(false));
    assert_eq!(audio_output_note(false, true, false), Some(true));
    assert_eq!(audio_output_note(true, true, false), None);
    assert_eq!(audio_output_note(true, false, true), None);
    assert_eq!(audio_output_note(false, true, true), None);
}

pub fn audio_mix_unlock(blake3_hex: &str, base: usize) {
    let Some(p) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.audio_mix_unlock.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (audio mix lock): without a playback device the title's audio stalls and it breaks"
        );
        return;
    };
    let f = &p.no_output;
    if let Err(e) = unsafe { leila_loader::callhook::hook_entry(base + f.rva, f.entry, audio_output_mode) } {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    let tail = unsafe { std::slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return;
    }
    let Some(new) = p.patched() else {
        tracing::warn!("hook: audio mix lock not patched: the unlocking exit is out of a jump's reach");
        return;
    };
    match unsafe { leila_loader::patch(base + p.rva, &p.bytes, &new) } {
        Ok(()) => tracing::debug!("hook: the audio mix gives the stream lock back when it has no output stream"),
        Err(e) => tracing::warn!("hook: audio mix lock at title+{:#x} not patched: {e}", p.rva),
    }
}

pub fn spatial_audio_init(blake3_hex: &str, base: usize) {
    let Some(spec) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.spatial_audio_init.as_ref()) else {
        tracing::debug!("hook: none for this build (spatial audio fallback)");
        return;
    };
    match unsafe { leila_hle::spatial_fallback::install(base, spec) } {
        Ok(()) => tracing::debug!(
            "hook: spatial audio initializer at title+{:#x} hooked for COM diagnostics and endpoint fallback",
            spec.init.rva
        ),
        Err(e) => tracing::warn!(
            "hook: spatial audio initializer at title+{:#x} not hooked: {e}",
            spec.init.rva
        ),
    }
}

pub fn ui_pool_bytes_for(w: u32, h: u32) -> u32 {
    ui_pool_bytes_for_layout((3840, 2160), (w, h))
}

pub(crate) fn ui_pool_bytes_for_layout(legacy: (u32, u32), output: (u32, u32)) -> u32 {
    let surface_64k = |(width, height): (u32, u32)| -> u64 {
        u64::from(width.div_ceil(128)) * u64::from(height.div_ceil(128)) * 65_536
    };
    let total = surface_64k(legacy) * 2 + surface_64k(output) * 2;
    total.next_multiple_of(2 << 20) as u32
}

pub(crate) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

fn settings_cave_bytes(base: usize, output: (u32, u32), legacy: (u32, u32), stage: Option<usize>) -> anyhow::Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]);
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]);
    if let Some(stage) = stage {
        cave.extend_from_slice(&[0x48, 0x8b, 0x05]);
        let next = base + SETTINGS_CAVE as usize + cave.len() + 4;
        let displacement = i32::try_from(stage as i64 - next as i64)?;
        cave.extend_from_slice(&displacement.to_le_bytes());
    } else {
        cave.extend_from_slice(&[0x48, 0xb8]);
        cave.extend_from_slice(&pair(legacy.0, legacy.1));
    }
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]);
    cave.extend_from_slice(&[0x48, 0xb8]);
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]);
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9);
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    anyhow::ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

fn settings_copy_bytes() -> anyhow::Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

fn ui_pool_load_stub(address: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0xb9];
    code.extend_from_slice(&(address as u64).to_le_bytes());
    code.extend_from_slice(&[0x8b, 0x09, 0xc3]);
    code
}

pub unsafe fn ultrawide_output(hash: &str, base: usize, series_s: bool, output: (u32, u32), legacy: (u32, u32)) -> anyhow::Result<()> {
    anyhow::ensure!(hash == RETAIL_BUILD, "unsupported build for native ultrawide output");
    let mode = base + 0x0615_c100;
    let scale = base + 0x028f_1e7e;
    let (pool, stock_pool) = if series_s {
        (base + 0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (base + 0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    unsafe {
        let stock_mode = (mode as *const [u8; 16]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_mode).to_hex().as_str() ==
            "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf", "unexpected SDR mode");
        let stock_scale = (2.0f32 / 3.0).to_le_bytes();
        anyhow::ensure!((scale as *const [u8; 4]).read_unaligned() == stock_scale, "unexpected temporal scale");
        anyhow::ensure!((pool as *const [u8; 5]).read_unaligned() == stock_pool, "unexpected UI pool");
        let copy = base + SETTINGS_COPY as usize;
        let cave = base + SETTINGS_CAVE as usize;
        let stock_copy = (copy as *const [u8; SETTINGS_COPY_LEN]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_copy).to_hex().as_str() == STOCK_SETTINGS_COPY, "unexpected settings copy");
        let code = settings_cave_bytes(base, output, legacy, crate::hud_virtual::stage_address())?;
        let jump = settings_copy_bytes()?;
        anyhow::ensure!((cave as *const [u8; SETTINGS_CAVE_LEN]).read_unaligned() == [0xcc; SETTINGS_CAVE_LEN], "unexpected settings padding");
        let mut new_mode = stock_mode;
        new_mode[..4].copy_from_slice(&output.0.to_le_bytes());
        new_mode[4..8].copy_from_slice(&output.1.to_le_bytes());
        let mut new_pool = stock_pool;
        new_pool[1..].copy_from_slice(&ui_pool_bytes_for_layout(legacy, output).to_le_bytes());
        leila_loader::patch(cave, &[0xcc; SETTINGS_CAVE_LEN][..code.len()], &code)?;
        leila_loader::patch(copy, &stock_copy, &jump)?;
        leila_loader::patch(mode, &stock_mode, &new_mode)?;
        leila_loader::patch(scale, &stock_scale, &1.0f32.to_le_bytes())?;
        if let Some(address) = crate::hud_virtual::pool_address() {
            let check = base + 0x0247_af2b;
            let stock_check = [0x76, 0x01];
            let oversized_ok = [0xeb, 0x01];
            anyhow::ensure!((check as *const [u8; 2]).read_unaligned() == stock_check, "unexpected UI pool size check");
            (address as *mut std::sync::atomic::AtomicU32)
                .write(std::sync::atomic::AtomicU32::new(ui_pool_bytes_for_layout(legacy, output)));
            leila_loader::call_stub(pool, &stock_pool, &ui_pool_load_stub(address))?;
            leila_loader::patch(check, &stock_check, &oversized_ok)?;
        } else {
            leila_loader::patch(pool, &stock_pool, &new_pool)?;
        }
    }
    Ok(())
}

pub fn ui_pool_for_resolution(blake3_hex: &str, base: usize, series_s: bool, (w, h): (u32, u32)) {
    const UI_POOL_X: usize = 0x0247_AD4A;
    const UI_POOL_S: usize = 0x0247_AD45;
    if blake3_hex != RETAIL_BUILD {
        return;
    }
    if (!series_s && (w, h) == (3840, 2160)) || (series_s && (w, h) == (1920, 1080)) {
        return;
    }
    let pool = ui_pool_bytes_for(w, h);
    let bytes = pool.to_le_bytes();
    let (rva, expected, replacement) = if series_s {
        (
            UI_POOL_S,
            [0xB8, 0x00, 0x00, 0x20, 0x05],
            [0xB8, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    } else {
        (
            UI_POOL_X,
            [0xB9, 0x00, 0x00, 0x00, 0x04],
            [0xB9, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    };
    match unsafe { leila_loader::patch(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                width = w,
                height = h,
                pool_mb = pool >> 20,
                "hook: UI memory pool patched for custom resolution"
            );
            println!(
                "resolution     UI memory pool adjusted to {} MiB for {w}x{h}",
                pool >> 20
            );
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
        }
    }
}

const TINT_STEP: u32 = 0x050E_B9D1;
const TINT_CAVE: u32 = 0x055E_824D;
const TINT_EXIT: u32 = 0x050E_B910;
const TINT_LOOP: u32 = 0x050E_B80F;

fn tint_lookup_patch() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let rel = |from_end: usize, to: usize| ((to as i64 - from_end as i64) as i32).to_le_bytes();
    let mut cave = vec![
        0x4C, 0x8D, 0x1C, 0xC0,
        0x49, 0xC1, 0xE3, 0x04,
        0xC4, 0xA1, 0x7A, 0x6F, 0x0C, 0x1A,
        0xC5, 0x79, 0xD7, 0xD9,
        0x45, 0x85, 0xDB,
        0x0F, 0x85,
    ];
    cave.extend(rel(TINT_CAVE as usize + cave.len() + 4, TINT_EXIT as usize));
    cave.extend([0xFF, 0xC0, 0xE9]);
    cave.extend(rel(TINT_CAVE as usize + cave.len() + 4, TINT_LOOP as usize));
    let padding = vec![0xCC; cave.len()];
    let mut step = vec![0xE9];
    step.extend(rel(TINT_STEP as usize + 5, TINT_CAVE as usize));
    step.extend([0x90, 0x90]);
    let stock_step = vec![0xFF, 0xC0, 0xE9, 0x37, 0xFE, 0xFF, 0xFF];
    (padding, cave, step, stock_step)
}

pub fn tint_lookup_exit(blake3_hex: &str, base: usize) {
    if !leila_core::switch::on("LEILA_TINT_LOOKUP_EXIT") {
        return;
    }
    if blake3_hex != RETAIL_BUILD {
        tracing::warn!("hook: tint lookup not patched: unsupported build");
        return;
    }
    let (padding, cave, step, stock_step) = tint_lookup_patch();
    let placed = unsafe {
        leila_loader::patch(base + TINT_CAVE as usize, &padding, &cave)
            .and_then(|()| leila_loader::patch(base + TINT_STEP as usize, &stock_step, &step))
    };
    match placed {
        Ok(()) => tracing::info!("hook: tint lookup returns on a missing key (LEILA_TINT_LOOKUP_EXIT)"),
        Err(e) => tracing::warn!("hook: tint lookup not patched: {e}"),
    }
}

#[cfg(test)]
mod ui_pool_tests {
    use super::{SETTINGS_CAVE, settings_cave_bytes, ui_pool_bytes_for, ui_pool_bytes_for_layout};

    #[test]
    fn settings_copy_reads_the_shared_hud_size() {
        let base = 0x1_4000_0000usize;
        let stage = base + 0x0800_0000;
        let cave = settings_cave_bytes(base, (3440, 1440), (5160, 2160), Some(stage)).unwrap();
        let load = cave.windows(3).position(|bytes| bytes == [0x48, 0x8b, 0x05]).unwrap();
        let displacement = i32::from_le_bytes(cave[load + 3..load + 7].try_into().unwrap());
        let next = base + SETTINGS_CAVE as usize + load + 7;
        assert_eq!(next.checked_add_signed(displacement as isize), Some(stage));
    }

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000);
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000);
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000);
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000);
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000);
        assert_eq!(ui_pool_bytes_for_layout((5160, 2160), (3440, 1440)), 128 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (3440, 1440)), 106 << 20);
        assert_eq!(ui_pool_bytes_for_layout((7680, 2160), (5120, 1440)), 188 << 20);
        assert_eq!(ui_pool_bytes_for_layout((3840, 2160), (5120, 1440)), 124 << 20);
    }

    #[test]
    fn ui_pool_for_3840x1200_keeps_the_authored_and_virtual_hud_layouts() {
        assert_eq!(ui_pool_bytes_for(3840, 1200), 102 << 20);
        assert_eq!(ui_pool_bytes_for_layout((6912, 2160), (3840, 1200)), 154 << 20);
    }
}

const WC_HEAP: u64 = 0xF000_0000;
const ALIAS_PAGES_DEFAULT: u32 = 0x8000;

fn parse_alias_pages(raw: &str) -> Option<u32> {
    let s = raw.trim();
    let n = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        s.parse::<u32>().ok()?
    };
    (1..=0xFFFF).contains(&n).then_some(n)
}

fn alias_pages() -> u32 {
    let Ok(raw) = std::env::var("LEILA_ALIAS_PAGES") else {
        return if leila_gpu::rrraw::requested() { 0xFFFF } else { ALIAS_PAGES_DEFAULT };
    };
    match parse_alias_pages(&raw) {
        Some(n) => n,
        None => {
            tracing::warn!(value = %raw, "LEILA_ALIAS_PAGES is not a page count in 1..=0xFFFF; using 0x8000");
            ALIAS_PAGES_DEFAULT
        }
    }
}

static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    leila_hle::wcdemand::allocated(allocator as usize, at as usize, size as usize);
    at
}

extern "system" fn wc_heap_free(allocator: u64, at: u64) -> u64 {
    leila_hle::wcdemand::freeing(allocator as usize, at as usize);
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

pub fn capacities(blake3_hex: &str, base: usize) {
    let Some(c) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.capacities.as_ref()) else {
        tracing::warn!("hook: none for this build (capacities): the write-combined heap and the alias pool are the console's");
        return;
    };
    leila_hle::title_wc_heap(base + c.wc_heap_allocator);
    let entries = [
        ("xmem_extheap_alloc_vfn", c.wc_heap_alloc, wc_heap_alloc as *const () as usize, &WC_HEAP_ALLOC),
        ("xmem_extheap_free_vfn", c.wc_heap_free, wc_heap_free as *const () as usize, &WC_HEAP_FREE),
    ];
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva),
        None => {
            let placed = entries.iter().all(|&(name, f, hook, original)| {
                match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if placed {
                leila_hle::wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!("hook: write-combined heap reserved, committed as the title allocates from it");
            }
        }
    }
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| match unsafe {
            leila_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: write-combined heap size at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let wanted = alias_pages();
    let (table, alias) = match leila_loader::near_data(base + c.alias_page_table, wanted as usize * 8) {
        Ok(table) => (table, wanted),
        Err(e) if wanted != ALIAS_PAGES_DEFAULT => {
            tracing::warn!("hook: alias pool's larger page table not placed ({e}); trying the default 0x8000-page pool");
            match leila_loader::near_data(base + c.alias_page_table, ALIAS_PAGES_DEFAULT as usize * 8) {
                Ok(table) => (table, ALIAS_PAGES_DEFAULT),
                Err(e) => {
                    tracing::warn!("hook: alias pool not enlarged: {e}");
                    return;
                }
            }
        }
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    let lea = |rva: usize, head: [u8; 3], to: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(to as i64 - (base + rva + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let image = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let done = match (lea(rva, head, image), lea(rva, head, table)) {
            (Some(old), Some(new)) => unsafe { leila_loader::patch(base + rva, &old, &new) }.map_err(|e| e.to_string()),
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = done {
            tracing::warn!("hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}");
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        for &(rva, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(old), Some(new)) = (lea(rva, head, image), lea(rva, head, table)) {
                let _ = unsafe { leila_loader::patch(base + rva, &new, &old) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |n: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&n.to_le_bytes());
                code
            };
            match unsafe { leila_loader::patch(base + rva, &code(count), &code(alias)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: alias pool page count at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        leila_hle::alias_pool_pages(alias as usize);
    }
    tracing::debug!(
        "hook: alias pool of {alias:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        alias as usize >> 4,
        c.alias_pages.len()
    );
}

static SLOT_ENSURE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_LOCK_OBJECT: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_LOCK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RANGE_GLOBALS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static RANGE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;
type LockFn = unsafe extern "system" fn(usize);

fn range_geometry_once() {
    if RANGE_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    let (capacity, watermark, head_a, head_b) = unsafe {
        (
            (RANGE_GLOBALS[0].load(Ordering::Relaxed) as *const u32).read_volatile(),
            (RANGE_GLOBALS[1].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[2].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[3].load(Ordering::Relaxed) as *const u16).read_volatile(),
        )
    };
    tracing::info!(
        capacity,
        watermark,
        head_a,
        head_b,
        "hook: range allocator's nodes, watermark, heads (heads adjacent, capacity-2/capacity-1: {})",
        head_a.wrapping_add(1) == head_b
    );
}

unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    let (lock, unlock, original) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_LOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_UNLOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, SlotEnsureFn>(SLOT_ENSURE_ORIGINAL.load(Ordering::Acquire)),
        )
    };
    let object = ALLOCATOR_LOCK_OBJECT.load(Ordering::Relaxed);
    range_geometry_once();
    unsafe {
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

pub fn range_allocator(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "#395's hang and its -1 crash are not fixed";
    let Some(r) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.range_allocator.as_ref()) else {
        tracing::warn!("hook: none for this build (range allocator): {WITHOUT}");
        return;
    };
    for (slot, rva) in RANGE_GLOBALS.iter().zip([r.capacity, r.watermark, r.head_a, r.head_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    ALLOCATOR_LOCK_OBJECT.store(base + r.lock_object, Ordering::Relaxed);
    ALLOCATOR_LOCK.store(base + r.lock, Ordering::Relaxed);
    ALLOCATOR_UNLOCK.store(base + r.unlock, Ordering::Relaxed);
    let f = &r.slot_ensure;
    match unsafe {
        leila_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            slot_ensure_locked as *const () as usize,
            &SLOT_ENSURE_ORIGINAL,
        )
    } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            "hook: range allocator's slot ensure runs under the allocator's lock (the race between workers is gone)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's slot ensure at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
    let p = &r.is_free_node_head;
    match unsafe { leila_loader::patch(base + p.rva, p.old, p.new) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", p.rva),
            "hook: range allocator's free-node check rejects the -1 link (the merge's wild write is unreachable from there)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's free-node check at title+{:#x} not patched: {e}; {WITHOUT}",
            p.rva
        ),
    }
}

#[cfg(test)]
mod range_allocator_tests {
    use super::RETAIL_BUILD;

    fn range_allocator() -> leila_game::hooks::RangeAllocator {
        leila_game::hooks::hooks(RETAIL_BUILD).and_then(|h| h.range_allocator).expect("the build's entry")
    }

    #[test]
    fn the_free_node_check_rejects_the_negative_index() {
        let p = range_allocator().is_free_node_head;
        assert_eq!(p.old.len(), p.new.len());
        assert_eq!(p.old[7], 0x74, "je short");
        assert_eq!(p.new[7], 0x76, "jbe short");
        assert_eq!(&p.old[..7], &p.new[..7], "the compare is as it was");
        assert_eq!(p.old[8], p.new[8], "the same target");
        assert_eq!(p.old.iter().zip(p.new).filter(|(old, new)| old != new).count(), 1);
    }

    #[test]
    fn the_slot_ensure_prologue_fits_a_detour() {
        let f = range_allocator().slot_ensure;
        assert_eq!(f.entry.len(), 15);
        assert!((5..=19).contains(&f.entry.len()));
        assert!(f.rip_relative.is_empty());
    }

    #[test]
    fn the_allocator_geometry_is_the_one_the_init_sets() {
        let r = range_allocator();
        assert_eq!(r.watermark, r.capacity + 0x12);
        assert_eq!(r.head_a, r.capacity + 0x14);
        assert_eq!(r.head_b, r.capacity + 0x16);
        assert_eq!(r.head_b - r.head_a, 2);
    }
}

static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

fn pager_windows() -> leila_hle::streamed::Windows {
    let read = |i: usize| unsafe { (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile() };
    leila_hle::streamed::Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

extern "system" fn chunks_placed(map: *const u8) {
    let chunks = unsafe { physical_chunks(map) };
    leila_hle::streamed::placed(pager_windows(), &chunks);
}

extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    if is_physical & 0xff != 0 {
        leila_hle::streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            leila_hle::streamed::Release::Chunk,
        );
    }
    original(address, size, is_physical)
}

extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            leila_hle::streamed::released(windows, address, size, leila_hle::streamed::Release::InMap);
        }
    }
    original(manager, map)
}

fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 { 0 } else { (copy as *const u8).add(32).cast::<usize>().read_unaligned() };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    leila_hle::streamed::filled(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, rva) in WINDOW_GLOBALS.iter().zip([chunks.window_a, chunks.window_size, chunks.window_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    let fills = [
        ("gbuf_vertex_copy_fill_q", vertex_copy_filled_0 as *const () as usize),
        ("gbuf_vertex_copy_fill_from_editor_q", vertex_copy_filled_1 as *const () as usize),
        ("gbuf_vertex_copy_fill_b_q", vertex_copy_filled_2 as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&chunks.vertex_copy_fills).zip(&VERTEX_FILLS) {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    let detours = [
        ("xmem_stream_free_single_chunk_q", &chunks.release, chunk_released as *const () as usize, &RELEASE),
        ("xmem_resource_map_release_q", &chunks.release_map, map_released as *const () as usize, &RELEASE_MAP),
    ];
    for (name, f, hook, original) in detours {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    match unsafe { leila_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize) } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

static PAGER_GLOBALS: std::sync::OnceLock<PagerGlobals> = std::sync::OnceLock::new();

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: leila_game::hooks::ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS.get().expect("set before the replacements are placed")
}

extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena =
        leila_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        leila_hle::pager::not_reserved(size);
        return 0;
    }
    leila_hle::pager::open(arena as usize, size);
    let pieces =
        leila_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        leila_hle::pieces::not_reserved(size);
    } else {
        leila_hle::pieces::open(pieces as usize, size);
    }
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    u64::from(unsafe { leila_hle::pager::alloc_map(map) })
}

extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    unsafe { leila_hle::pager::free_map(map) }
}

extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if crate::copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let b = block.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
            b.add(8).write(0);
            b.add(0xC).write(b.add(0xC).read() & !0x10);
            b.add(0xE).write(texture.add(0x10).read() & 3);
            b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            b.add(0x1C).write(item.add(0x48).read());
            let layout = getter(b);
            set_getter(item, layout);
            return crate::copyback::item_block(item as usize, resource, layout);
        }
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

pub fn stream_pager(blake3_hex: &str, base: usize, budget: Option<u64>) -> Result<(), String> {
    let Some(p) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        ("xmem_pager_alloc_resource_map", p.alloc_map, pager_alloc_map as *const () as usize),
        ("xmem_pager_free_resource_map", p.free_map, pager_free_map as *const () as usize),
        ("xmem_pager_span_encode", p.span_encode, pager_span_encode as *const () as usize),
        ("xmem_readback_item_alloc_dest_q", p.readback_dest, readback_dest as *const () as usize),
    ];
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    leila_hle::pager::install(
        leila_hle::pager::Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
            pause: base + p.pause,
        },
        leila_hle::modules::dstorage::destination_in_flight,
        budget,
    );
    for (name, f, hook) in replacements {
        match unsafe { leila_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; the pager would be \
                              half replaced", f.rva),
        }
    }
    Ok(())
}

static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

extern "system" fn phase_invoke(phase: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    let id = unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES.get().and_then(|names| names.get(id as usize)).copied();
    let _zone = leila_tracy::Zone::named(names.map_or("title records a phase", |n| n.1));
    let before = leila_hle::cardzones::title_records(names.map(|n| n.0));
    let result = original(phase);
    leila_hle::cardzones::title_records(before);
    result
}

pub fn render_phases(blake3_hex: &str, base: usize) {
    if !leila_tracy::ON {
        return;
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases";
    let Some(phases) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|id| -> (&'static str, &'static str) {
                let text = match phases.names.iter().find(|(n, _)| *n == id) {
                    Some((_, name)) => format!("phase {id}: {name}"),
                    None => format!("phase {id}"),
                };
                let recorded = format!("title records {text}");
                (Box::leak(text.into_boxed_str()), Box::leak(recorded.into_boxed_str()))
            })
            .collect(),
    );
    let f = phases.invoke;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, phase_invoke as *const () as usize, &PHASE_INVOKE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phase_invoke at title+{:#x} (render phases)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)", f.rva),
    }
}

static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn phases_created() -> u64 {
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = original();
    leila_hle::modules::d3d12x::wait_until_all_made();
    result
}

pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, phases_created as *const () as usize, &PHASES_CREATE) } {
        Ok(()) => {
            leila_hle::modules::d3d12x::render_phases_hooked();
            tracing::debug!("hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)", f.rva)
        }
        Err(e) => tracing::warn!("hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

extern "system" fn ingame_ticking(state: usize) -> usize {
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    leila_hle::antilag::tick_start();
    leila_hle::reflex::tick_begin();
    let result = original(state);
    leila_hle::reflex::tick_end();
    result
}

static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);

extern "system" fn frame_token_posting(token: u64) -> u64 {
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    leila_hle::reflex::frame_posted(token);
    leila_hle::dlss::render_frame_begins();
    crate::hud_virtual::frame_begins();
    original(token)
}

pub fn reflex(blake3_hex: &str, base: usize) {
    let hooks = leila_game::hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    let places = [
        ("frame_game_state_ingame_tick_q", hooks.and_then(|h| h.ingame_tick), ingame_ticking as *const () as usize, &INGAME_TICK, NO_TICK),
        ("frame_post_frame_token", hooks.and_then(|h| h.post_frame_token), frame_token_posting as *const () as usize, &POST_FRAME_TOKEN, NO_POST),
    ];
    for (name, function, replacement, original, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if std::ptr::eq(original, &POST_FRAME_TOKEN) {
                    leila_hle::dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
        }
    }
}

static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_TABLE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
thread_local! {
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static GLOBAL_TABLE_BLOCK_LOCKS: [std::sync::Mutex<()>; 128] = [const { std::sync::Mutex::new(()) }; 128];
thread_local! {
    static GLOBAL_TABLE_HELD: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

const GLOBAL_TABLE_INNER_WAIT: std::time::Duration = std::time::Duration::from_millis(2);

fn global_table_by_block() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_GLOBAL_TABLE_BLOCK_LOCKS");
        tracing::info!(
            "global tables: {}",
            if on { "a lock a block (LEILA_GLOBAL_TABLE_BLOCK_LOCKS)" } else { "one lock over every block's rewrite" }
        );
        on
    })
}

fn global_table_block_locked<R>(locks: &[std::sync::Mutex<()>], index: usize, rewrite: impl FnOnce() -> R) -> R {
    let (mine, inside) = GLOBAL_TABLE_HELD.with_borrow(|h| (h.contains(&index), !h.is_empty()));
    if mine {
        return rewrite();
    }
    let lock = &locks[index];
    let held = match lock.try_lock() {
        Ok(held) => Some(held),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed);
            if inside {
                let until = std::time::Instant::now() + GLOBAL_TABLE_INNER_WAIT;
                loop {
                    match lock.try_lock() {
                        Ok(held) => break Some(held),
                        Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                        Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() >= until => {
                            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                            if !SAID.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "global tables: a bind inside a block's setter waited for block {index}, which \
                                     another thread rewrites; it goes on without the lock (said once)"
                                );
                            }
                            break None;
                        }
                        Err(std::sync::TryLockError::WouldBlock) => std::thread::yield_now(),
                    }
                }
            } else {
                Some(lock.lock().unwrap_or_else(|e| e.into_inner()))
            }
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            GLOBAL_TABLE_HELD.with_borrow_mut(|h| {
                h.pop();
            });
        }
    }
    GLOBAL_TABLE_HELD.with_borrow_mut(|h| h.push(index));
    let listed = Held;
    let result = rewrite();
    drop(listed);
    drop(held);
    result
}

fn global_table_parallel() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_GLOBAL_TABLE_PARALLEL") && leila_gpu::list::thin_on();
        if on {
            leila_gpu::list::thin_parallel_rewrites(true);
            tracing::info!("global tables: rewrites of different blocks run at once (LEILA_GLOBAL_TABLE_PARALLEL)");
        }
        on
    })
}

static GLOBAL_TABLE_NESTED_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn global_table_block_parallel<D, R>(
    locks: &[std::sync::Mutex<()>],
    index: usize,
    written: impl Fn() -> bool,
    drain: impl FnOnce() -> D,
    bind: impl FnOnce() -> R,
) -> R {
    let (mine, most) = GLOBAL_TABLE_HELD.with_borrow(|h| (h.contains(&index), h.iter().copied().max()));
    if mine {
        return bind();
    }
    let lock = &locks[index];
    let take = || lock.lock().unwrap_or_else(|e| e.into_inner());
    let held = match most {
        None => Some(take()),
        Some(most) if index > most => Some(take()),
        Some(_) => {
            let until = std::time::Instant::now() + GLOBAL_TABLE_INNER_WAIT;
            loop {
                match lock.try_lock() {
                    Ok(held) => break Some(held),
                    Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) if written() => break None,
                    Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() >= until => {
                        GLOBAL_TABLE_NESTED_MISSES.fetch_add(1, Ordering::Relaxed);
                        static SAID: std::sync::Once = std::sync::Once::new();
                        SAID.call_once(|| {
                            tracing::warn!(
                                "global tables: a bind inside a block's setter waited for block {index}, which \
                                 another thread rewrites; it goes on without the lock (said once)"
                            )
                        });
                        break None;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => std::thread::yield_now(),
                }
            }
        }
    };
    if held.is_none() || written() {
        drop(held);
        return bind();
    }
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            GLOBAL_TABLE_HELD.with_borrow_mut(|h| {
                h.pop();
            });
        }
    }
    let drained = most.is_none().then(drain);
    GLOBAL_TABLE_HELD.with_borrow_mut(|h| h.push(index));
    let listed = Held;
    let result = bind();
    drop(listed);
    drop(drained);
    drop(held);
    result
}

fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    let written = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if global_table_by_block() && !leila_gpu::list::thin_on() && index < GLOBAL_TABLE_BLOCK_LOCKS.len() {
        if written {
            return original(context, block);
        }
        return global_table_block_locked(&GLOBAL_TABLE_BLOCK_LOCKS, index, || {
            let was_inside = GLOBAL_TABLE_INSIDE.replace(true);
            let result = original(context, block);
            GLOBAL_TABLE_INSIDE.set(was_inside);
            result
        });
    }
    if global_table_parallel() && index < GLOBAL_TABLE_BLOCK_LOCKS.len() {
        if written {
            return original(context, block);
        }
        let is_written = || {
            let byte = unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() };
            byte & 1 != 0
        };
        return global_table_block_parallel(&GLOBAL_TABLE_BLOCK_LOCKS, index, is_written, leila_hle::thin_drain, || {
            original(context, block)
        });
    }
    if written || GLOBAL_TABLE_INSIDE.get() {
        return original(context, block);
    }
    let held = match GLOBAL_TABLE_LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
            if waited.is_power_of_two() {
                tracing::debug!(
                    "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                     first binds",
                    GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                );
            }
            GLOBAL_TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    let drained = leila_hle::thin_drain();
    GLOBAL_TABLE_INSIDE.set(true);
    let result = original(context, block);
    GLOBAL_TABLE_INSIDE.set(false);
    drop(drained);
    drop(held);
    result
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

#[cfg(test)]
mod global_table_parallel_tests {
    use super::global_table_block_parallel;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Barrier, Mutex};

    #[test]
    fn six_binders_rewrite_once_a_frame_and_begin_one_keeping() {
        let locks: [Mutex<()>; 4] = std::array::from_fn(|_| Mutex::new(()));
        let barrier = Barrier::new(6);
        let written = AtomicBool::new(false);
        let payload = AtomicUsize::new(0);
        let (rewrites, drains, failures) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let run = |worker: usize| {
            for frame in 1..=200usize {
                barrier.wait();
                if worker == 0 {
                    written.store(false, Ordering::SeqCst);
                    payload.store(0, Ordering::SeqCst);
                }
                barrier.wait();
                let seen = if written.load(Ordering::SeqCst) {
                    payload.load(Ordering::SeqCst)
                } else {
                    global_table_block_parallel(
                        &locks,
                        2,
                        || written.load(Ordering::SeqCst),
                        || drains.fetch_add(1, Ordering::SeqCst),
                        || {
                            if !written.load(Ordering::SeqCst) {
                                rewrites.fetch_add(1, Ordering::SeqCst);
                                std::thread::yield_now();
                                payload.store(frame, Ordering::SeqCst);
                                written.store(true, Ordering::SeqCst);
                            }
                            payload.load(Ordering::SeqCst)
                        },
                    )
                };
                if seen != frame {
                    failures.fetch_add(1, Ordering::SeqCst);
                }
            }
        };
        std::thread::scope(|scope| {
            for worker in 0..6 {
                let run = &run;
                scope.spawn(move || run(worker));
            }
        });
        assert_eq!(failures.load(Ordering::SeqCst), 0);
        assert_eq!(rewrites.load(Ordering::SeqCst), 200);
        assert_eq!(drains.load(Ordering::SeqCst), 200);
    }

    #[test]
    fn a_nested_bind_begins_no_keeping_and_other_blocks_do_not_wait() {
        let locks: [Mutex<()>; 4] = std::array::from_fn(|_| Mutex::new(()));
        let drains = AtomicUsize::new(0);
        let drain = || drains.fetch_add(1, Ordering::SeqCst);
        global_table_block_parallel(&locks, 1, || false, drain, || {
            global_table_block_parallel(&locks, 1, || false, || panic!("a second keeping"), || ());
            global_table_block_parallel(&locks, 3, || false, || panic!("a second keeping"), || ());
            global_table_block_parallel(&locks, 0, || false, || panic!("a second keeping"), || ());
            std::thread::scope(|scope| {
                scope.spawn(|| global_table_block_parallel(&locks, 2, || false, drain, || ())).join().unwrap();
            });
        });
        assert_eq!(drains.load(Ordering::SeqCst), 2);
        assert!(locks.iter().all(|l| l.try_lock().is_ok()));
    }

    #[test]
    fn a_nested_bind_of_an_earlier_block_another_holds_goes_on() {
        let locks: [Mutex<()>; 4] = std::array::from_fn(|_| Mutex::new(()));
        let held = locks[0].lock().unwrap();
        let ran = AtomicBool::new(false);
        global_table_block_parallel(&locks, 2, || false, || (), || {
            global_table_block_parallel(&locks, 0, || false, || (), || ran.store(true, Ordering::SeqCst));
        });
        drop(held);
        assert!(ran.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod global_table_block_lock_tests {
    use super::{GLOBAL_TABLE_HELD, global_table_block_locked};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex, mpsc};
    use std::time::Duration;

    fn locks<const N: usize>() -> Arc<[Mutex<()>; N]> {
        Arc::new(std::array::from_fn(|_| Mutex::new(())))
    }

    #[test]
    fn one_thread_at_a_time_rewrites_a_block() {
        const BLOCKS: usize = 4;
        let locks = locks::<BLOCKS>();
        let inside: Arc<[AtomicUsize; BLOCKS]> = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
        let rewrites = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8usize)
            .map(|t| {
                let (locks, inside, rewrites, start) = (locks.clone(), inside.clone(), rewrites.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    for i in 0..2000usize {
                        let block = (t * 7 + i * 13) % BLOCKS;
                        global_table_block_locked(&locks[..], block, || {
                            assert_eq!(inside[block].fetch_add(1, Ordering::SeqCst), 0, "two threads in block {block}");
                            std::hint::spin_loop();
                            inside[block].fetch_sub(1, Ordering::SeqCst);
                            rewrites.fetch_add(1, Ordering::Relaxed);
                        });
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(rewrites.load(Ordering::Relaxed), 8 * 2000);
    }

    #[test]
    fn a_bind_of_another_block_does_not_wait() {
        let locks = locks::<2>();
        let (entered, is_in) = mpsc::channel();
        let (leave, may_leave) = mpsc::channel::<()>();
        let holder = {
            let locks = locks.clone();
            std::thread::spawn(move || {
                global_table_block_locked(&locks[..], 0, || {
                    entered.send(()).unwrap();
                    may_leave.recv().unwrap();
                });
            })
        };
        is_in.recv_timeout(Duration::from_secs(10)).unwrap();
        let (done, is_done) = mpsc::channel();
        let other = {
            let locks = locks.clone();
            std::thread::spawn(move || {
                global_table_block_locked(&locks[..], 1, || ());
                done.send(()).unwrap();
            })
        };
        is_done.recv_timeout(Duration::from_secs(10)).expect("block 1 waited for block 0's rewrite");
        leave.send(()).unwrap();
        holder.join().unwrap();
        other.join().unwrap();
    }

    #[test]
    fn a_bind_of_the_same_block_waits_for_its_rewrite() {
        let locks = locks::<1>();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (entered, is_in) = mpsc::channel();
        let (leave, may_leave) = mpsc::channel::<()>();
        let first = {
            let (locks, order) = (locks.clone(), order.clone());
            std::thread::spawn(move || {
                global_table_block_locked(&locks[..], 0, || {
                    entered.send(()).unwrap();
                    may_leave.recv().unwrap();
                    order.lock().unwrap().push("first");
                });
            })
        };
        is_in.recv_timeout(Duration::from_secs(10)).unwrap();
        let second = {
            let (locks, order) = (locks.clone(), order.clone());
            std::thread::spawn(move || {
                global_table_block_locked(&locks[..], 0, || order.lock().unwrap().push("second"));
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(order.lock().unwrap().is_empty(), "the second bind did not wait");
        leave.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["first", "second"]);
    }

    #[test]
    fn setters_that_bind_each_others_block_do_not_stand_for_good() {
        let locks = locks::<2>();
        let both_hold = Arc::new(Barrier::new(2));
        let (done, is_done) = mpsc::channel();
        let threads: Vec<_> = [(0usize, 1usize), (1, 0)]
            .into_iter()
            .map(|(outer, inner)| {
                let (locks, both_hold, done) = (locks.clone(), both_hold.clone(), done.clone());
                std::thread::spawn(move || {
                    global_table_block_locked(&locks[..], outer, || {
                        both_hold.wait();
                        global_table_block_locked(&locks[..], inner, || ());
                    });
                    done.send(()).unwrap();
                })
            })
            .collect();
        for _ in 0..2 {
            is_done.recv_timeout(Duration::from_secs(10)).expect("two setters stood waiting for each other");
        }
        for t in threads {
            t.join().unwrap();
        }
    }

    #[test]
    fn a_blocks_own_setter_binds_it_again_and_the_list_is_left_empty() {
        let locks = locks::<1>();
        let depth = global_table_block_locked(&locks[..], 0, || {
            global_table_block_locked(&locks[..], 0, || GLOBAL_TABLE_HELD.with_borrow(|h| h.len()))
        });
        assert_eq!(depth, 1);
        assert!(GLOBAL_TABLE_HELD.with_borrow(|h| h.is_empty()));
        assert!(locks[0].try_lock().is_ok());
    }
}

pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    let binds = [
        ("desc_global_table_bind_gfx_q", global_table_bound_gfx as *const () as usize),
        ("desc_global_table_bind_compute_q", global_table_bound_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in binds.into_iter().zip(&tables.binds).zip(&GLOBAL_TABLE_BINDS) {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)", f.rva),
        }
    }
}

static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = original(block, layout, table);
    leila_hle::tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    leila_hle::tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        ("descriptor_table_fill", table_filled_gfx as *const () as usize),
        ("cctx_descriptor_table_fill_impl", table_filled_compute as *const () as usize),
    ];
    let mut placed = 0;
    for (((name, hook), f), original) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => {
                placed += 1;
                tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva);
            }
            Err(e) => tracing::error!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
        }
    }
    if placed == TABLE_FILLS.len() {
        leila_hle::nativedraws::known();
    }
}

#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

pub(crate) unsafe fn resource_at(resource: *const u8) -> leila_hle::wcheap::Resource {
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        leila_hle::wcheap::Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count * stride,
        }
    }
}

pub(crate) unsafe fn lock_at(lock: *const u8) -> leila_hle::wcheap::Lock {
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        leila_hle::wcheap::Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            leila_hle::wcheap::watched_ring_locked(name.load(Ordering::Relaxed), ring, member, members, count, counter);
        }
        return;
    }
}

extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    let l = unsafe { lock_at(lock) };
    leila_hle::wcheap::unlocking(l);
    leila_hle::texevents::unlocking(Some(l.mode));
    let result = original(lock);
    leila_hle::texevents::unlocking(None);
    result
}

extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    let resource = unsafe { resource_at(buffer) };
    leila_hle::pieces::ended(buffer as usize, resource.memory);
    leila_hle::wcheap::buffer_releasing(resource);
    original(buffer)
}

extern "system" fn ring_filled(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    leila_hle::wcheap::ring_filling(true);
    let result = original(ring, flags, factory);
    leila_hle::wcheap::ring_filling(false);
    result
}

extern "system" fn taken_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    leila_hle::wcheap::taken_rings_making(true);
    let result = original(a, b, c, d);
    leila_hle::wcheap::taken_rings_making(false);
    result
}

extern "system" fn object_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    leila_hle::wcheap::object_rings_making(true);
    let result = original(a, b, c, d);
    leila_hle::wcheap::object_rings_making(false);
    result
}

extern "system" fn buffer_parts_released(parts: *const u8) -> u64 {
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    let (memory, cpu_kind) =
        unsafe { (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read()) };
    leila_hle::wcheap::released(memory, cpu_kind);
    original(parts)
}

pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.wcheap) else {
        tracing::warn!("hook: none for this build (write-combined heap): nothing in the write-combined heap is final");
        return;
    };
    let detours = [
        ("gbuf_release_parts", &writes.release, buffer_parts_released as *const () as usize, &RELEASE_PARTS),
        ("tex_unlock", &writes.unlock, tex_unlocking as *const () as usize, &TEX_UNLOCK),
        ("gbuf_ring_fill", &writes.ring_fill, ring_filled as *const () as usize, &RING_FILL),
    ];
    for (i, (name, f, hook, original)) in detours.into_iter().enumerate() {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if i == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), original) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of taken rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), original) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of object rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + rva, Ordering::Relaxed);
            name.store(rva, Ordering::Relaxed);
        }
        leila_hle::wcheap::watch_rings(leila_hle::wcheap::RingWatch {
            tls_index: leila_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK) } {
            Ok(()) => tracing::debug!("hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)", f.rva),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE) } {
        Ok(()) => {
            leila_hle::wcheap::borrowed_releases_seen();
            tracing::debug!("hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)", f.rva);
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

fn map_upscaler_mode(picked: u32, caps: u8, pc_upscaler_answers: bool) -> u32 {
    if pc_upscaler_answers {
        if picked == 6 && caps & 0x40 != 0 { 7 } else { picked }
    } else if picked == 7 {
        6
    } else {
        picked
    }
}

extern "system" fn upscaler_mode_picked() -> u32 {
    let original: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = original();
    let caps = unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = map_upscaler_mode(picked, caps, leila_hle::dlss::answers());
    leila_hle::dlss::mode_picked(picked, answered);
    answered
}

static VIEWPORTS: std::sync::OnceLock<(leila_game::hooks::Viewports, usize, u32)> = std::sync::OnceLock::new();

pub(crate) fn title_tls_block() -> usize {
    let array: usize;
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = leila_loader::title_tls_index().unwrap_or(0) as usize;
    unsafe { ((array + index * 8) as *const usize).read() }
}

fn camera() -> Option<leila_hle::dlssfg::Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(leila_hle::dlssfg::Camera { matrix, near, far, fov_degrees, aspect })
    }
}

pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.viewports) else {
        return false;
    };
    let Some(tls_index) = leila_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    leila_hle::dlssfg::set_camera_source(camera);
    true
}

static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

pub fn frame_reset_for_hud(base: usize, mode: &leila_game::hooks::UpscalerMode) -> bool {
    if POST_FRAME_TOKEN.load(Ordering::Acquire) == 0 {
        tracing::warn!("HUD frame reset unavailable: render frame hook was not installed");
        return false;
    }
    if RESET_SIZES.load(Ordering::Acquire) != 0 {
        return true;
    }
    let f = &mode.reset_sizes;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, reset_sizes as *const () as usize, &RESET_SIZES) } {
        Ok(()) => {
            leila_hle::dlss::reset_hooked(base + mode.reset_request);
            true
        }
        Err(e) => {
            tracing::warn!("HUD frame reset hook at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

extern "system" fn reset_sizes() {
    leila_hle::dlss::resetting();
    crate::hud_virtual::resetting();
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    original()
}

extern "system" fn fsr_render_size(fsr: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    let original: Original = unsafe { std::mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    original(fsr, width, height, out_width, out_height);
    let (w, h) = leila_hle::dlss::render_size(out_width, out_height);
    leila_gpu::vrs::render_size_is((w, h), (out_width, out_height));
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

pub fn upscaler_mode_pick_only(base: usize, mode: &leila_game::hooks::UpscalerMode) -> bool {
    if PICK_MODE.load(Ordering::Acquire) != 0 {
        return true;
    }
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x}: fallback to the title's own upscaler when PC upscalers are off",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!("upscaler: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

pub fn upscaler_mode(base: usize, mode: &leila_game::hooks::UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    let f = &mode.render_size;
    let entry = fsr_render_size as *const () as usize;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &FSR_RENDER_SIZE) } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (LEILA_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(e) => {
            println!("dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {e}", f.rva);
            leila_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (LEILA_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            let f = &mode.reset_sizes;
            let entry = reset_sizes as *const () as usize;
            match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &RESET_SIZES) } {
                Ok(()) => {
                    leila_hle::dlss::reset_hooked(base + mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (LEILA_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(e) => {
            println!("dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            leila_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn bvh_alloc(size: u64) -> u64 {
    leila_hle::bvh::structure_block(size, |size| {
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        original(size)
    })
}

extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !leila_hle::bvh::structure_freed(memory) {
        return 0;
    }
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    original(memory)
}

pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = leila_game::hooks::hooks(blake3_hex);
    let (Some(alloc), Some(free), Some(arena)) =
        (hooks.and_then(|h| h.bvh_alloc), hooks.and_then(|h| h.bvh_free), hooks.and_then(|h| h.bvh_arena))
    else {
        tracing::warn!("hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)");
        return false;
    };
    let differs = [("xmem_alloc_wc_256_or_break", alloc), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva);
        return false;
    }
    leila_hle::bvh::arena_at(base + arena, hooks.and_then(|h| h.bvh_alloc_fail).map(|rva| base + rva));
    let placed = [
        ("xmem_alloc_wc_256_or_break", alloc, bvh_alloc as *const () as usize, &BVH_ALLOC),
        ("xmem_free_bvh", free, bvh_freed as *const () as usize, &BVH_FREE),
    ];
    for (name, f, hook, original) in placed {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    true
}

static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn view_pool_freed(slot: u64) -> u64 {
    leila_hle::view_slot_freeing(slot);
    leila_hle::slotfree::defer(slot);
    leila_hle::view_slot_freed(slot);
    0
}

pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, view_pool_freed as *const () as usize, &VIEW_POOL_FREE) } {
        Ok(()) => {
            leila_hle::slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!("hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)", f.rva);
        }
        Err(e) => tracing::warn!("hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    let i = if n == 0 {
        0
    } else {
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    band.saturating_sub(leila_hle::cardmem::band_drop(band))
}

pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    match unsafe { leila_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) } {
        Ok(()) => {
            leila_hle::cardmem::texture_drop_placed();
            tracing::debug!("hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)", f.rva);
        }
        Err(e) => tracing::warn!("hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}", f.rva),
    }
}

static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);

extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    unsafe { leila_hle::settings::applying(settings as *mut u8) };
    let original: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { std::mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    original(manager, settings, flag)
}

#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    unsafe { leila_hle::settings::updating(manager) };
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    original(manager)
}

extern "system" fn settings_asked(manager: usize) -> u64 {
    unsafe { leila_hle::settings::asking(manager) };
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    original(manager)
}

static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    unsafe { leila_hle::rainrange::prepared(phase) };
    result
}

extern "system" fn rain_height_range_read() -> usize {
    leila_hle::rainrange::read()
}

pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    let Some(r) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.rain_height_range.as_ref()) else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        if unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!("hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
            return;
        }
    }
    leila_hle::rainrange::hooked(r);
    let f = &r.prepare;
    match unsafe {
        leila_loader::detour(base + f.rva, f.entry, f.rip_relative, rain_collision_prepared as *const () as usize, &RAIN_PREPARE)
    } {
        Ok(()) => tracing::debug!("hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)", f.rva),
        Err(e) => {
            tracing::warn!("hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}", f.rva);
            return;
        }
    }
    for site in &r.reads {
        match unsafe { leila_loader::call_site(base + site.rva, &site.bytes, rain_height_range_read as *const () as usize) } {
            Ok(()) => tracing::debug!("hook: the height map build's call at title+{:#x} reads the copied height range", site.rva),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

pub fn turn_limit(blake3_hex: &str, base: usize) {
    let Some(l) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.turn_limit) else {
        tracing::warn!("hook: none for this build (turn limit): the motion vectors of fast turns stay short");
        return;
    };
    if !leila_hle::settings::start_on("turn_fix") {
        tracing::debug!("hook: the title's limit on the camera's turn between frames is left (turn_fix is off)");
        return;
    }
    tracing::info!("hook: turn_fix is on: taking out the title's camera turn limit");
    match unsafe { leila_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!("hook: motion vectors follow the camera through fast turns (title+{:#x})", l.rva),
        Err(e) => tracing::warn!("hook: the turn limit at title+{:#x} not patched: {e}; the motion vectors of fast turns stay short", l.rva),
    }
}

pub fn gi_cycle(blake3_hex: &str, base: usize) {
    if !leila_core::switch::on("LEILA_GI_SHORT_CYCLE") {
        return;
    }
    let Some(l) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.gi_cycle) else {
        tracing::warn!("hook: none for this build (LEILA_GI_SHORT_CYCLE): the light's random picks keep their 32-frame cycle");
        return;
    };
    match unsafe { leila_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!("hook: LEILA_GI_SHORT_CYCLE=1: the light's random picks repeat every 8 frames (title+{:#x})", l.rva),
        Err(e) => tracing::warn!("hook: the light's cycle at title+{:#x} not patched: {e}; it stays at 32 frames", l.rva),
    }
}

pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.settings.as_ref()) else {
        tracing::warn!("hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed");
        return;
    };
    let f = &m.apply;
    match unsafe {
        leila_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_applied as *const () as usize, &SETTINGS_APPLY)
    } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_apply at title+{:#x} (settings)", f.rva),
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed", f.rva);
            return;
        }
    }
    let f = &m.needs_update;
    let live = match unsafe {
        leila_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_asked as *const () as usize, &SETTINGS_ASK)
    } {
        Ok(()) => {
            tracing::debug!("hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)", f.rva);
            true
        }
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start", f.rva);
            false
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        match unsafe {
            leila_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_updated as *const () as usize, &SETTINGS_UPDATE)
        } {
            Ok(()) => tracing::debug!("hook: frame_settings_mgr_update at title+{:#x} (counted)", f.rva),
            Err(e) => tracing::debug!("settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted", f.rva),
        }
    }
    leila_hle::settings::hooked(m, live);
}

pub fn lod_scale(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the title's LOD start-up wins after it runs";
    let Some(r) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.lod_scale.as_ref()) else {
        tracing::warn!("hook: none for this build (lod scale hold): {WITHOUT}");
        return;
    };
    leila_hle::settings::lod_scale_at(base + r.scale);
    if leila_hle::settings::live() {
        return;
    }
    tracing::info!(
        "settings: the update's condition is not watched: object detail distance held by a thread"
    );
    let started = std::thread::Builder::new().name("leila-lod".to_owned()).spawn(|| loop {
        leila_hle::settings::lod_scale_once();
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        tracing::warn!(
            "settings: object detail distance is not held, its thread did not start: {error}"
        );
    }
}

#[cfg(test)]
mod lod_scale_tests {
    use super::RETAIL_BUILD;

    #[test]
    fn the_globals_are_where_the_title_keeps_them() {
        let r = leila_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.lod_scale)
            .expect("the build's entry");
        assert_eq!(r.scale, 0x0a15_e200);
        assert_eq!(r.metres, 0x06b5_20b0);
    }
}

static FIRST_PERSON_SELECT: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_STATE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_MODE_AT: AtomicUsize = AtomicUsize::new(0);

extern "C" fn first_person_selecting() {
    let state = unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(FIRST_PERSON_STATE.load(Ordering::Acquire)) }();
    if state != 0 {
        unsafe { leila_hle::firstperson::selecting((state + FIRST_PERSON_MODE_AT.load(Ordering::Acquire)) as *mut u32) };
    }
}

#[unsafe(naked)]
extern "C" fn first_person_select() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {selecting}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        selecting = sym first_person_selecting,
        original = sym FIRST_PERSON_SELECT,
    )
}

pub fn first_person(blake3_hex: &str, base: usize) {
    let Some(p) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.first_person.as_ref()) else {
        tracing::warn!("hook: none for this build (camera selector): the first-person option does nothing");
        return;
    };
    FIRST_PERSON_STATE.store(base + p.view_state, Ordering::Release);
    FIRST_PERSON_MODE_AT.store(p.view_mode_at, Ordering::Release);
    let f = &p.select;
    match unsafe {
        leila_loader::detour(base + f.rva, f.entry, f.rip_relative, first_person_select as *const () as usize, &FIRST_PERSON_SELECT)
    } {
        Ok(()) => tracing::debug!("hook: the camera selector at title+{:#x} (first-person view, F7 or the menu)", f.rva),
        Err(e) => tracing::warn!("hook: the camera selector at title+{:#x} not placed: {e}; the first-person option does nothing", f.rva),
    }
}

#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    unsafe { std::mem::transmute_copy(&at) }
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    use leila_hle::texevents::mips;
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    leila_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    leila_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(before));
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    leila_hle::texevents::mips::expiring(true);
    let result = original(map);
    leila_hle::texevents::mips::expiring(false);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        leila_hle::texevents::mips::released();
    }
    original(handle)
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    leila_hle::texevents::mips::record_made();
    original(a, b, c, d, e, f, g)
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    leila_hle::texevents::mips::band_set(old, band as u8);
    original(owner, band)
}

pub fn tex_jobs(blake3_hex: &str, base: usize) {
    let Some(m) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::warn!("hook: none for this build (mip job limits): the title's limits stay as they are at any frame rate");
        return;
    };
    leila_hle::texjobs::install(leila_hle::texjobs::Title {
        limits: base + m.limits,
        step: base + m.step,
        speed_threshold: base + m.motion + 0x30,
    });
}

#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    leila_hle::texevents::mips::hooked(leila_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &leila_game::hooks::Function, usize); 7] = [
        ("tex_mip_job_add_entry_q", &m.add_entry, mip_add_entry as *const () as usize),
        ("tex_mip_request_eligible_q", &m.eligible, mip_eligible as *const () as usize),
        ("tex_stream_budget_lower_caps", &m.lower_caps, mip_lower_caps as *const () as usize),
        ("tex_stream_records_expire_q", &m.expire, mip_expire as *const () as usize),
        ("tex_stream_handle_release", &m.release, mip_release as *const () as usize),
        ("tex_stream_record_init_q", &m.record_init, mip_record_init as *const () as usize),
        ("tex_stream_owner_set_band", &m.set_band, mip_set_band as *const () as usize),
    ];
    for (i, (name, f, hook)) in detours.into_iter().enumerate() {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &MIP_COUNTS[i]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!("hook: {name} at title+{:#x} not placed: {e} (mip counts)", f.rva),
        }
    }
}

static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    use leila_hle::texevents::VideoSkip;
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [no_textures_at, state_at, playing, set_at, sets_at, set_stride, plane_stride, sets, planes] =
        std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        leila_hle::texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        leila_hle::texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        leila_hle::texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    let mut present = Vec::with_capacity(planes);
    for plane in 0..planes {
        let (buffer, allocate) = unsafe {
            let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
            (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
        };
        if allocate != 0 && buffer != 0 {
            present.push((plane as u32, buffer as usize));
        }
    }
    leila_hle::texevents::video_written(pager_windows(), player as usize, set, &present);
    result
}

pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.video_planes) else {
        tracing::warn!("hook: none for this build (video planes): video planes get no statement of their write-back (texture events)");
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    match unsafe {
        leila_loader::detour(base + f.rva, f.entry, f.rip_relative, planes_written_back as *const () as usize, &WRITEBACK)
    } {
        Ok(()) => tracing::debug!("hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)", f.rva),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "diagnostics")]
fn title_str(at: usize) -> String {
    if at == 0 {
        return "-".into();
    }
    let bytes = (0..96).map(|i| unsafe { ((at + i) as *const u8).read() }).take_while(|&b| b != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(line: usize, params: usize) -> u64 {
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    let ((context, other, kind), route, player) = unsafe {
        let desc = ((line + 48) as *const usize).read();
        let names = if desc == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((desc as *const usize).read()),
                title_str(((desc + 8) as *const usize).read()),
                ((desc + 16) as *const u32).read(),
            )
        };
        (names, ((params + 96) as *const u32).read(), ((params + 404) as *const u8).read())
    };
    let result = original(line, params);
    let (sound, owner) = unsafe {
        let sound = ((line + 24) as *const usize).read();
        let live = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (sound, if live { ((sound + 456) as *const usize).read() } else { 0 })
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.get_or_insert_with(Default::default).insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(owner: usize, slot: usize, a3: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(owner: usize, slot: usize, a3: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare with DSP presets", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, leila_game::hooks::Function, usize, &AtomicUsize); 3] = [
        ("aud_speech_line_play_q", s.line_play, speech_line_play as *const () as usize, &LINE_PLAY),
        ("aud_speech_prepare_sound_q", s.prepare_sound, speech_prepare_sound as *const () as usize, &PREPARE_SOUND),
        ("aud_speech_prepare_with_dsp_q", s.prepare_with_dsp, speech_prepare_with_dsp as *const () as usize, &PREPARE_WITH_DSP),
    ];
    for (name, f, hook, original) in hooks {
        match unsafe { leila_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (speech lines)", f.rva),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ALIAS_PAGES_DEFAULT, TINT_CAVE, TINT_EXIT, TINT_LOOP, TINT_STEP, fence_reached, map_upscaler_mode,
        parse_alias_pages, tint_lookup_patch,
    };

    #[test]
    fn alias_pages_parse_accepts_the_title_u32_page_range() {
        assert_eq!(parse_alias_pages("0x8000"), Some(0x8000));
        assert_eq!(parse_alias_pages("0xFFFF"), Some(0xFFFF));
        assert_eq!(parse_alias_pages(" 32768 "), Some(0x8000));
        assert_eq!(parse_alias_pages("0X975d"), Some(0x975D));
        assert_eq!(parse_alias_pages("0"), None);
        assert_eq!(parse_alias_pages("0x10000"), None);
        assert_eq!(parse_alias_pages("nope"), None);
        assert_eq!(parse_alias_pages(""), None);
        assert_eq!(ALIAS_PAGES_DEFAULT, 0x8000);
        let bytes = 0xFFFFu32.checked_mul(1 << 16).expect("the count fits the title's 32-bit bytes");
        assert_eq!((u64::from(bytes) + 0xFFFF) >> 16, 0xFFFF);
        assert!(u64::from(0xFFFFu32) << 16 >= 0x975D_0000);
    }

    #[test]
    fn tint_lookup_patch_jumps_to_the_cave_and_back_to_the_loop() {
        let (padding, cave, step, stock_step) = tint_lookup_patch();
        assert_eq!(padding, vec![0xCC; 34], "the cave stays within the int3 padding");
        assert_eq!(cave.len(), 34);
        assert_eq!(padding.len(), cave.len());
        assert_eq!(&cave[21..23], &[0x0F, 0x85]);
        let jne = i32::from_le_bytes(cave[23..27].try_into().unwrap());
        assert_eq!(TINT_CAVE as i64 + 27 + i64::from(jne), i64::from(TINT_EXIT));
        assert_eq!(&cave[27..30], &[0xFF, 0xC0, 0xE9]);
        let back = i32::from_le_bytes(cave[30..34].try_into().unwrap());
        assert_eq!(TINT_CAVE as i64 + 34 + i64::from(back), i64::from(TINT_LOOP));
        assert_eq!(step.len(), 7);
        assert_eq!(&step[0..1], &[0xE9]);
        assert_eq!(&step[5..7], &[0x90, 0x90]);
        let to_cave = i32::from_le_bytes(step[1..5].try_into().unwrap());
        assert_eq!(TINT_STEP as i64 + 5 + i64::from(to_cave), i64::from(TINT_CAVE));
        assert_eq!(stock_step, vec![0xFF, 0xC0, 0xE9, 0x37, 0xFE, 0xFF, 0xFF]);
        let stock_jump = i32::from_le_bytes(stock_step[3..7].try_into().unwrap());
        assert_eq!(TINT_STEP as i64 + 7 + i64::from(stock_jump), i64::from(TINT_LOOP));
    }

    #[test]
    fn fence_wait_uses_the_titles_wrapping_comparison() {
        assert!(fence_reached(42, 42));
        assert!(!fence_reached(41, 42));
        assert!(fence_reached(1, u64::MAX - 1));
        assert!(!fence_reached(0x0080_0000_0000_0000, 0));
    }

    #[test]
    fn map_upscaler_mode_handles_series_s_fallback_and_pc_upscaler() {
        assert_eq!(map_upscaler_mode(7, 0x40, false), 6);
        assert_eq!(map_upscaler_mode(7, 0x00, false), 6);
        assert_eq!(map_upscaler_mode(6, 0x40, false), 6);

        assert_eq!(map_upscaler_mode(6, 0x40, true), 7);
        assert_eq!(map_upscaler_mode(6, 0x00, true), 6);
        assert_eq!(map_upscaler_mode(7, 0x40, true), 7);

        for mode in [0, 1, 5, 8] {
            assert_eq!(map_upscaler_mode(mode, 0x40, false), mode);
            assert_eq!(map_upscaler_mode(mode, 0x40, true), mode);
        }
    }
}
