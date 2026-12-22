use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

#[inline]
pub(crate) fn wanted() -> bool {
    static OFF: AtomicBool = AtomicBool::new(false);
    static CHECKED: AtomicBool = AtomicBool::new(false);
    if !CHECKED.load(Ordering::Relaxed) {
        let off = std::env::var("LEILA_FG_HUDLESS").is_ok_and(|v| off_word(&v));
        OFF.store(off, Ordering::Relaxed);
        CHECKED.store(true, Ordering::Relaxed);
        if off {
            tracing::info!("hudless: LEILA_FG_HUDLESS=0, interface capture off");
        }
    }
    !OFF.load(Ordering::Relaxed) && (crate::dlssfg::generated_each() != 0
        || (crate::frame_warp::enabled() && (crate::frame_warp::native() || crate::latewarp::ready())))
}

fn off_word(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

pub(crate) fn pool_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FG_HUDLESS_POOL");
        if on {
            tracing::info!(
                "hudless: interface-free copies use a pool that starts with two textures and frees it when frame \
                 generation goes off (LEILA_FG_HUDLESS_POOL=1)"
            );
        }
        on
    })
}

fn fast() -> bool {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FAST.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_HUDLESS_FAST");
        tracing::info!(on, "perf: hudless composite check before the target lookup (LEILA_HUDLESS_FAST)");
        on
    })
}

fn is_composite(triangle: bool, mut has: impl FnMut(&str) -> bool) -> bool {
    triangle && INTERFACE_COMPOSITE.iter().all(|&hash| has(hash))
}

fn initial_pool(opt_in: bool) -> usize {
    if opt_in { 2 } else { 4 }
}

fn can_grow(opt_in: bool, len: usize) -> bool {
    opt_in && len < 4
}

fn pick_idle(len: usize, id: u64, mut busy: impl FnMut(usize) -> bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    (0..len).map(|i| (id as usize + i) % len).find(|&pick| !busy(pick))
}

pub(crate) fn release() {
    *lock(&HUD_TEXTURES) = None;
}

static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

struct Copied {
    id: u64,
    target: usize,
    texture: ID3D12Resource,
}

static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: Vec<ID3D12Resource>,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool) {
    let composite = is_composite(triangle, |hash| {
        pipeline.stages.iter().any(|s| s.shader.hash == hash)
    });
    if fast() && !composite {
        return;
    }
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                hashes = ?hashes,
                after_the_copy_in_its_list = list.hudless() != 0,
                "frame generation: this pipeline draws into the texture the title presents (the scene's \
                 composite does; an interface drawn here before the interface composite would be in the \
                 colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    let Some(layout) = list.layout_now(&host_texture) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return;
    };
    let Some(copy) = hudless_texture(texture, id) else { return };
    list.private_use(&copy, true);
    crate::cardzones::own(list, CARD_COPY);
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
    unsafe { list.list.CopyResource(&copy, texture) };
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
    list.keep(&copy);
    list.hold(Box::new(host_texture));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let ours = {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        ours
    };
    let opt_in = pool_asked();
    let mut slot = lock(&HUD_TEXTURES);
    if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let mut textures = Vec::with_capacity(4);
        for _ in 0..initial_pool(opt_in) {
            textures.push(crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST)?);
        }
        *slot = Some(HudlessTextures { size, format: format.0, textures });
    }
    let pick = {
        let textures = &slot.as_ref()?.textures;
        let pending = lock(&HUD_PENDING);
        let submitted = lock(&HUD_SUBMITTED);
        let busy = |t: &ID3D12Resource| {
            let at = t.as_raw() as usize;
            pending.iter().chain(submitted.iter()).any(|c| c.texture.as_raw() as usize == at)
        };
        pick_idle(textures.len(), id, |i| busy(&textures[i]))
    };
    if let Some(pick) = pick {
        return Some(slot.as_ref()?.textures[pick].clone());
    }
    if can_grow(opt_in, slot.as_ref()?.textures.len()) {
        if let Some(made) = crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST) {
            slot.as_mut()?.textures.push(made.clone());
            return Some(made);
        }
    }
    drop(slot);
    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

pub(crate) fn presented(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown_addr).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown_addr);
    let picked = first.map(|c| c.texture);
    drop(submitted);
    let want = wanted();
    if picked.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if want {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    if pool_asked() && !want {
        release();
    }
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
        tracing::debug!(
            copies = take(HUD_COPIES),
            tagged = take(HUD_TAGGED),
            missing = take(HUD_MISSING),
            composites = take(HUD_COMPOSITES),
            again = take(HUD_AGAIN),
            others = take(HUD_OTHERS),
            busy = take(HUD_BUSY),
            "frame generation: hudless copies, last ten seconds"
        );
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::{
        INTERFACE_COMPOSITE, can_grow, initial_pool, is_composite, off_word, pick_idle,
    };

    #[test]
    fn hudless_off_words_are_case_insensitive() {
        for value in ["0", "off", "OFF", "Off", "oFf", " off ", "false", "FALSE", "False", "no", "NO", " no "] {
            assert!(off_word(value), "{value:?} should switch the capture off");
        }
        for value in ["", "1", "on", "true", "yes", "offf", "nop"] {
            assert!(!off_word(value), "{value:?} should leave the capture on");
        }
    }

    #[test]
    fn the_pool_starts_at_two_only_with_the_switch_and_grows_to_four() {
        assert_eq!(initial_pool(false), 4);
        assert_eq!(initial_pool(true), 2);
        assert!(!can_grow(false, 2));
        assert!(can_grow(true, 2));
        assert!(can_grow(true, 3));
        assert!(!can_grow(true, 4));
    }

    #[test]
    fn an_idle_texture_is_picked_from_the_copy_number_on_and_none_when_all_are_busy() {
        let pick = |busy: &[bool], id| pick_idle(busy.len(), id, |i| busy[i]);
        assert_eq!(pick(&[true, false], 1), Some(1));
        assert_eq!(pick(&[true, false], 2), Some(1));
        assert_eq!(pick(&[false, true], 2), Some(0));
        assert_eq!(pick(&[true, true, false], 100), Some(2));
        assert_eq!(pick(&[true, true], 5), None);
        assert_eq!(pick(&[], 1), None);
    }

    #[test]
    fn composite_needs_one_triangle_and_both_interface_hashes() {
        let both = |hash: &str| INTERFACE_COMPOSITE.contains(&hash);
        assert!(is_composite(true, both));
        assert!(!is_composite(false, both));
        assert!(!is_composite(true, |hash| hash == INTERFACE_COMPOSITE[0]));
        assert!(!is_composite(true, |hash| hash == INTERFACE_COMPOSITE[1]));
        assert!(!is_composite(true, |_| false));
    }
}
