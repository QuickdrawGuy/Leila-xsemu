use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12Resource};

#[cfg(feature = "diagnostics")]
pub(crate) use on::{WHAT, gone, heap, line, listed, stale_any};

#[inline]
pub(crate) fn wrote(at: D3D12_CPU_DESCRIPTOR_HANDLE, object: Option<&ID3D12Resource>, by: &'static str) {
    #[cfg(feature = "diagnostics")]
    on::wrote(at.ptr, object, by);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (at, object, by);
}

#[cfg(feature = "diagnostics")]
mod on {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
    use windows::core::Interface;

    use crate::host::FastMap;

    pub(crate) const WHAT: &str = "an object a descriptor showed";

    #[derive(Clone, Copy)]
    struct Shown {
        object: usize,
        by: &'static str,
        frame: u64,
    }

    struct Stale {
        shape: std::sync::Arc<str>,
        by: &'static str,
        frames: [u64; 2],
        said: bool,
    }

    #[derive(Clone, Copy)]
    struct Heap {
        cpu: usize,
        step: usize,
        ends: [u32; 3],
    }

    #[derive(Default)]
    struct Record {
        shown: FastMap<usize, Shown>,
        objects: FastMap<usize, u32>,
        stale: FastMap<usize, Stale>,
        heaps: Vec<Heap>,
    }

    static RECORD: Mutex<Option<Record>> = Mutex::new(None);
    static STALE: AtomicUsize = AtomicUsize::new(0);
    static N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    const N_OBJECTS: usize = 0;
    const N_SLOTS: usize = 1;
    const N_REWRITTEN: usize = 2;
    const N_LISTED: usize = 3;
    const SAID_MOST: u64 = 600;

    fn record() -> std::sync::MutexGuard<'static, Option<Record>> {
        RECORD.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn heap(cpu: usize, step: u32, ends: [u32; 3]) {
        let mut guard = record();
        let r = guard.get_or_insert_with(Default::default);
        let range = cpu..cpu + step as usize * ends[2] as usize;
        let Record { shown, objects, stale, heaps } = r;
        shown.retain(|at, s| {
            let out = !range.contains(at);
            if !out && let Some(n) = objects.get_mut(&s.object) {
                *n = n.saturating_sub(1);
            }
            out
        });
        stale.retain(|at, _| !range.contains(at));
        STALE.store(stale.len(), Relaxed);
        heaps.retain(|h| !range.contains(&h.cpu));
        heaps.push(Heap { cpu, step: step as usize, ends });
    }

    fn place(heaps: &[Heap], at: usize) -> String {
        for h in heaps {
            let Some(index) = at.checked_sub(h.cpu).map(|d| d / h.step.max(1)) else {
                continue;
            };
            if index as u64 >= u64::from(h.ends[2]) {
                continue;
            }
            let index = index as u32;
            let region = match index {
                i if i < h.ends[0] => "a title slot",
                i if i < h.ends[1] => "a single slot of a list's",
                _ => "a staged view's slot",
            };
            return format!("slot {index} ({region})");
        }
        format!("a descriptor of another heap at {at:#x}")
    }

    pub(super) fn wrote(at: usize, object: Option<&ID3D12Resource>, by: &'static str) {
        let frame = crate::frame::current();
        let raw = object.map_or(0, |o| o.as_raw() as usize);
        let first = {
            let mut guard = record();
            let r = guard.get_or_insert_with(Default::default);
            if r.stale.remove(&at).is_some() {
                STALE.store(r.stale.len(), Relaxed);
                N[N_REWRITTEN].fetch_add(1, Relaxed);
            }
            let old = if raw == 0 { r.shown.remove(&at) } else { r.shown.insert(at, Shown { object: raw, by, frame }) };
            if old.is_some_and(|o| o.object == raw) {
                return;
            }
            if let Some(n) = old.and_then(|o| r.objects.get_mut(&o.object)) {
                *n = n.saturating_sub(1);
            }
            if raw == 0 {
                return;
            }
            match r.objects.get_mut(&raw) {
                Some(n) => {
                    *n += 1;
                    false
                }
                None => {
                    r.objects.insert(raw, 1);
                    true
                }
            }
        };
        if first && let Some(object) = object {
            let d = unsafe { object.GetDesc() };
            crate::host::watch_shown(
                object,
                format!(
                    "{}x{}x{} levels={} format={} flags={:#x} dimension={}, object {raw:#x}",
                    d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0, d.Dimension.0
                ),
            );
        }
    }

    pub(crate) fn gone(object: usize, shape: &str) {
        let frame = crate::frame::current();
        let mut said = Vec::new();
        {
            let mut guard = record();
            let Some(r) = guard.as_mut() else { return };
            if r.objects.remove(&object).is_none_or(|n| n == 0) {
                return;
            }
            let at: Vec<(usize, Shown)> = r.shown.iter().filter(|(_, s)| s.object == object).map(|(&at, &s)| (at, s)).collect();
            if at.is_empty() {
                return;
            }
            N[N_OBJECTS].fetch_add(1, Relaxed);
            N[N_SLOTS].fetch_add(at.len() as u64, Relaxed);
            let shape: std::sync::Arc<str> = shape.into();
            for (at, s) in at {
                r.shown.remove(&at);
                said.push(format!("{}, written {} in frame {}", place(&r.heaps, at), s.by, s.frame));
                r.stale.insert(at, Stale { shape: shape.clone(), by: s.by, frames: [s.frame, frame], said: false });
            }
            STALE.store(r.stale.len(), Relaxed);
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < SAID_MOST {
            let n = said.len();
            said.truncate(12);
            tracing::error!(
                "descriptors of destroyed objects: the host destroyed {shape} in frame {frame} while {n} descriptor(s) showed \
                 it: {}",
                said.join("; ")
            );
        }
    }

    pub(crate) fn stale_any() -> bool {
        STALE.load(Relaxed) != 0
    }

    pub(crate) fn listed(words: &[u32], cpu: impl Fn(u32) -> usize, program: impl FnOnce() -> String) {
        if !stale_any() {
            return;
        }
        let frame = crate::frame::current();
        let mut said = Vec::new();
        let mut named = 0;
        {
            let mut guard = record();
            let Some(r) = guard.as_mut() else { return };
            for (k, &word) in words.iter().enumerate() {
                if word & (1 << 31) != 0 {
                    continue;
                }
                let at = cpu(word);
                let Some(s) = r.stale.get_mut(&at) else { continue };
                named += 1;
                if !s.said {
                    s.said = true;
                    said.push(format!(
                        "entry {k}: {} shows {}, written {} in frame {}, destroyed in frame {}",
                        place(&r.heaps, at),
                        s.shape,
                        s.by,
                        s.frames[0],
                        s.frames[1]
                    ));
                }
            }
        }
        if named == 0 {
            return;
        }
        N[N_LISTED].fetch_add(1, Relaxed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if !said.is_empty() && SAID.fetch_add(1, Relaxed) < SAID_MOST {
            tracing::error!(
                "descriptors of destroyed objects: in frame {frame} a bind of program {} reads a list of slots that names \
                 {named} of them (each said at its first bind): {}",
                program(),
                said.join("; ")
            );
        }
    }

    pub(crate) fn line() {
        let n: [u64; 4] = std::array::from_fn(|i| N[i].load(Relaxed));
        if n[N_OBJECTS] == 0 {
            return;
        }
        let (now, kinds) = {
            let guard = record();
            let Some(r) = guard.as_ref() else { return };
            let mut kinds: std::collections::BTreeMap<(String, &'static str), u32> = std::collections::BTreeMap::new();
            for (&at, s) in &r.stale {
                let place = place(&r.heaps, at);
                let region = place.split_once('(').map_or(place.as_str(), |p| p.1.trim_end_matches(')')).to_owned();
                *kinds.entry((region, s.by)).or_default() += 1;
            }
            (r.stale.len(), kinds)
        };
        let kinds: Vec<String> = kinds.into_iter().map(|((region, by), n)| format!("{n} {region} written {by}")).collect();
        tracing::debug!(
            "  descriptors of destroyed objects (must be 0): since the start {} objects destroyed while {} descriptors showed \
             them, {} of those written again since, {} binds whose list of slots named one; now {now}: {}",
            n[N_OBJECTS],
            n[N_SLOTS],
            n[N_REWRITTEN],
            n[N_LISTED],
            if kinds.is_empty() { "none".to_owned() } else { kinds.join(", ") }
        );
    }
}
