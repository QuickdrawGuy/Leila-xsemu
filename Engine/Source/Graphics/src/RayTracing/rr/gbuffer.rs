use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use super::Map;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    resource: usize,
    view_format: u32,
    format: u32,
    width: u64,
    height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bound {
    pub frame: u64,
    pub slots: Vec<usize>,
    pub size: [u32; 2],
    pub depth: usize,
}

const MAX_CACHED_SIZES: usize = 8;

#[derive(Default)]
struct SizeCache {
    entries: Vec<Bound>,
}

impl SizeCache {
    #[cfg(test)]
    fn record(&mut self, bound: Bound) {
        self.record_with(bound, false);
    }

    fn record_with(&mut self, bound: Bound, apart: bool) {
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| e.size == bound.size && (!apart || (e.depth == bound.depth && e.slots == bound.slots)))
        {
            *existing = bound;
            return;
        }
        if self.entries.len() >= MAX_CACHED_SIZES
            && let Some((oldest, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.frame)
        {
            self.entries.swap_remove(oldest);
        }
        self.entries.push(bound);
    }

    fn latest_for(&self, render: [u32; 2]) -> Option<Bound> {
        self.entries
            .iter()
            .filter(|b| b.size == render)
            .max_by_key(|b| b.frame)
            .cloned()
    }

    fn latest(&self) -> Option<Bound> {
        self.entries.iter().max_by_key(|b| b.frame).cloned()
    }
}

static LATEST: Mutex<SizeCache> = Mutex::new(SizeCache {
    entries: Vec::new(),
});

pub(crate) fn latest() -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest()
}

pub(crate) fn latest_for(render: [u32; 2]) -> Option<Bound> {
    LATEST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .latest_for(render)
}

pub(crate) fn pass_match_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| leila_core::switch::on("LEILA_RR_PASS_MATCH"));
    if on {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            tracing::info!(
                "Ray Reconstruction: G-buffer guides taken only from the pass that wrote the dispatch's motion vectors and depth"
            );
        }
    }
    on
}

fn pairs(bound: &Bound, dispatch: (usize, usize)) -> bool {
    dispatch.0 != 0
        && dispatch.1 != 0
        && bound.depth == dispatch.1
        && bound.slots.contains(&dispatch.0)
}

fn pick(
    entries: &[Bound],
    now: u64,
    render: [u32; 2],
    dispatch: (usize, usize),
    legacy: bool,
    fresh_frames: u64,
) -> Result<Option<Bound>, &'static str> {
    let fresh: Vec<&Bound> = entries
        .iter()
        .filter(|b| b.size == render && now.saturating_sub(b.frame) <= fresh_frames)
        .collect();
    if !legacy && let Some(bound) = fresh.iter().filter(|b| pairs(b, dispatch)).max_by_key(|b| b.frame) {
        return Ok(Some((*bound).clone()));
    }
    if legacy {
        return fresh
            .iter()
            .max_by_key(|b| b.frame)
            .map(|b| Some((*b).clone()))
            .ok_or_else(|| {
                if entries.is_empty() {
                    "no G-buffer bound yet"
                } else if entries.iter().any(|b| b.size == render) {
                    "G-buffer not bound in the last frames"
                } else {
                    "G-buffer size != render"
                }
            });
    }
    if fresh.is_empty() {
        return Err(if entries.is_empty() {
            "no G-buffer bound yet"
        } else if entries.iter().any(|b| b.size == render) {
            "G-buffer not bound in the last frames"
        } else {
            "G-buffer size != render"
        });
    }
    Ok(None)
}

static ASKED: AtomicU64 = AtomicU64::new(0);
static PAIRED: AtomicU64 = AtomicU64::new(0);
static OTHER_CAMERA: AtomicU64 = AtomicU64::new(0);
const PAIRING_GRACE: u64 = 600;

pub(crate) fn matched(
    render: [u32; 2],
    dispatch: (usize, usize),
    fresh_frames: u64,
) -> Result<Option<Bound>, &'static str> {
    let on = pass_match_on();
    let asked = ASKED.fetch_add(1, Relaxed) + 1;
    let legacy = !on || (PAIRED.load(Relaxed) == 0 && asked > PAIRING_GRACE);
    if legacy && on && asked == PAIRING_GRACE + 1 {
        tracing::warn!(
            dispatch = format_args!("{:#x} {:#x}", dispatch.0, dispatch.1),
            "Ray Reconstruction: no G-buffer pass ever wrote the dispatch's motion vectors and depth; the last full-size pass guides it, as before"
        );
    }
    let entries = LATEST.lock().unwrap_or_else(|e| e.into_inner()).entries.clone();
    let picked = pick(&entries, crate::queue::presented() + 1, render, dispatch, legacy, fresh_frames)?;
    if !legacy {
        if let Some(bound) = &picked {
            if PAIRED.fetch_add(1, Relaxed) == 0 {
                tracing::info!(
                    size = ?bound.size,
                    "Ray Reconstruction: guides taken only from the pass that drew the frame's depth and motion"
                );
            }
        } else {
            let n = OTHER_CAMERA.fetch_add(1, Relaxed);
            if n == 0 || (n.is_power_of_two() && n >= 64) {
                tracing::info!(
                    frames = n + 1,
                    "Ray Reconstruction: this frame's G-buffer pass did not write the dispatch's motion vectors and depth (its camera may be another); Super Resolution upscales it"
                );
            }
        }
    }
    Ok(picked)
}

pub(crate) fn pass_key(formats: &[u32]) -> String {
    let formats: Vec<String> = formats
        .iter()
        .map(|&f| {
            if f == 0 {
                "_".to_owned()
            } else {
                f.to_string()
            }
        })
        .collect();
    format!("pass:{}", formats.join("/"))
}

pub(crate) fn active(targets: usize, has_depth: bool) -> bool {
    active_from(super::ready(), super::map().ok().map(|map| map.pass.len()), targets, has_depth)
}

fn active_from(ready: bool, map_len: Option<usize>, targets: usize, has_depth: bool) -> bool {
    has_depth && ready && map_len == Some(targets)
}

fn fits(slots: &[Slot], map: &Map, has_depth: bool) -> Option<[u32; 2]> {
    if !has_depth || slots.len() != map.pass.len() {
        return None;
    }
    if !slots
        .iter()
        .zip(&map.pass)
        .all(|(s, &f)| (s.resource == 0 && f == 0) || (s.resource != 0 && s.view_format == f))
    {
        return None;
    }
    let mut size: Option<[u32; 2]> = None;
    for (_, slot) in map.slots() {
        let s = slots.get(slot)?;
        if s.resource == 0 {
            return None;
        }
        let target = [u32::try_from(s.width).ok()?, s.height];
        if *size.get_or_insert(target) != target {
            return None;
        }
    }
    size
}

pub(crate) fn bound(slots: &[(usize, u32)], depth_resource: usize) {
    let map = if super::ready() && depth_resource != 0 {
        super::map().ok().filter(|map| {
            slots.len() == map.pass.len()
                && slots
                    .iter()
                    .zip(&map.pass)
                    .all(|(&(resource, format), &expected)| {
                        if resource == 0 {
                            expected == 0
                        } else {
                            expected != 0 && (format == 0 || format == expected)
                        }
                    })
        })
    } else {
        None
    };
    let Some(map) = map else {
        return;
    };

    let resolved: Vec<Slot> = slots
        .iter()
        .map(|&(resource, view_format)| {
            let Some(held) = crate::resource::held_texture(resource) else {
                return Slot {
                    resource: 0,
                    view_format: 0,
                    format: 0,
                    width: 0,
                    height: 0,
                };
            };
            let Some(host_tex) = crate::resource::host_copy_made(held.get()) else {
                return Slot {
                    resource: 0,
                    view_format: 0,
                    format: 0,
                    width: 0,
                    height: 0,
                };
            };
            let desc = unsafe { host_tex.texture.GetDesc() };
            Slot {
                resource,
                view_format: if view_format != 0 {
                    view_format
                } else {
                    desc.Format.0 as u32
                },
                format: desc.Format.0 as u32,
                width: desc.Width,
                height: desc.Height,
            }
        })
        .collect();

    let frame = crate::queue::presented() + 1;
    if let Some(size) = fits(&resolved, map, depth_resource != 0) {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            let formats: Vec<u32> = resolved
                .iter()
                .map(|s| if s.resource == 0 { 0 } else { s.view_format })
                .collect();
            let key = pass_key(&formats);
            let slot_desc: Vec<(usize, u32, u32)> = resolved
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.view_format, s.format))
                .collect();
            tracing::info!(pass = %key, ?size, slots = ?slot_desc, "Ray Reconstruction: G-buffer pass matched");
        }
        LATEST
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_with(
                Bound {
                    frame,
                    slots: resolved.iter().map(|s| s.resource).collect(),
                    size,
                    depth: depth_resource,
                },
                pass_match_on(),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_requires_depth_and_configured_target_count() {
        assert!(!active_from(true, Some(4), 4, false));
        assert!(!active_from(false, Some(4), 4, true));
        assert!(!active_from(true, None, 4, true));
        assert!(!active_from(true, Some(4), 3, true));
        assert!(!active_from(true, Some(4), 5, true));
        assert!(active_from(true, Some(4), 4, true));
    }

    #[test]
    fn auxiliary_pass_does_not_overwrite_main_render_size() {
        let mut cache = SizeCache::default();
        cache.record(Bound {
            frame: 100,
            slots: vec![1, 2, 3],
            size: [2560, 1440],
            depth: 0,
        });
        cache.record(Bound {
            frame: 100,
            slots: vec![9, 8, 7],
            size: [1024, 1024],
            depth: 0,
        });
        let main = cache
            .latest_for([2560, 1440])
            .expect("main render size must stay cached");
        assert_eq!(main.slots, vec![1, 2, 3]);
        assert_eq!(main.frame, 100);
    }

    #[test]
    fn latest_for_returns_none_when_only_other_size_exists() {
        let mut cache = SizeCache::default();
        cache.record(Bound {
            frame: 100,
            slots: vec![9, 8, 7],
            size: [1024, 1024],
            depth: 0,
        });
        assert!(cache.latest_for([2560, 1440]).is_none());
        assert_eq!(cache.latest().map(|b| b.size), Some([1024, 1024]));
    }

    #[test]
    fn same_size_new_frame_overwrites_old_frame_and_evicts_oldest_over_cap() {
        let mut cache = SizeCache::default();
        cache.record(Bound {
            frame: 10,
            slots: vec![1],
            size: [2560, 1440],
            depth: 0,
        });
        cache.record(Bound {
            frame: 11,
            slots: vec![2],
            size: [2560, 1440],
            depth: 0,
        });
        let updated = cache.latest_for([2560, 1440]).unwrap();
        assert_eq!(updated.frame, 11);
        assert_eq!(updated.slots, vec![2]);

        for i in 1..=MAX_CACHED_SIZES {
            cache.record(Bound {
                frame: 20 + i as u64,
                slots: vec![i],
                size: [640 + i as u32, 480],
                depth: 0,
            });
        }
        assert!(
            cache.latest_for([2560, 1440]).is_none(),
            "oldest size must be evicted when cap is exceeded"
        );
    }

    fn pass(size: [u32; 2], frame: u64, slots: Vec<usize>, depth: usize) -> Bound {
        Bound { frame, slots, size, depth }
    }

    #[test]
    fn only_the_pass_that_wrote_the_dispatch_vectors_and_depth_guides() {
        let main = pass([1707, 960], 10, vec![1, 2, 0xa0], 0xb0);
        let mirror = pass([1707, 960], 11, vec![1, 2, 0xc0], 0xd0);
        let dispatch = (0xa0, 0xb0);
        assert!(pairs(&main, dispatch));
        assert!(!pairs(&mirror, dispatch));
        assert_eq!(
            pick(&[main.clone(), mirror.clone()], 10, [1707, 960], dispatch, false, 5)
                .unwrap()
                .map(|b| b.frame),
            Some(10)
        );
        assert_eq!(
            pick(&[mirror.clone()], 11, [1707, 960], dispatch, false, 5),
            Ok(None)
        );
        assert_eq!(
            pick(&[main, mirror], 11, [1707, 960], dispatch, true, 5)
                .unwrap()
                .map(|b| b.frame),
            Some(11)
        );
        assert!(!pairs(&pass([1707, 960], 10, vec![0xa0], 0xd0), dispatch));
        assert!(!pairs(&pass([1707, 960], 10, vec![0xc0], 0xb0), dispatch));
        assert!(!pairs(&pass([1707, 960], 10, vec![0xa0], 0xb0), (0, 0xb0)));
        assert!(pick(&[pass([1707, 960], 5, vec![0xa0], 0xb0)], 10, [1707, 960], dispatch, false, 4).is_err());
        assert!(pick(&[pass([1280, 720], 10, vec![0xa0], 0xb0)], 10, [1707, 960], dispatch, false, 5).is_err());
        assert!(pick(&[], 10, [1707, 960], dispatch, false, 5).is_err());
    }

    #[test]
    fn same_size_passes_of_different_cameras_coexist() {
        let mut cache = SizeCache::default();
        cache.record_with(pass([1707, 960], 10, vec![1, 0xa0], 0xb0), true);
        cache.record_with(pass([1707, 960], 11, vec![1, 0xc0], 0xd0), true);
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.latest_for([1707, 960]).unwrap().frame, 11);
        cache.record_with(pass([1707, 960], 12, vec![1, 0xa0], 0xb0), true);
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.latest_for([1707, 960]).unwrap().frame, 12);
        let mut legacy = SizeCache::default();
        legacy.record(pass([1707, 960], 10, vec![1, 0xa0], 0xb0));
        legacy.record(pass([1707, 960], 11, vec![1, 0xc0], 0xd0));
        assert_eq!(legacy.entries.len(), 1);
        assert_eq!(legacy.latest_for([1707, 960]).unwrap().frame, 11);
    }
}
