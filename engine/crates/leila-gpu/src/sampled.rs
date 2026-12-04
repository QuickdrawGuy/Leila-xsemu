use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use leila_shader::emit::SAMPLED_MARKS;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RANGE, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER,
    ID3D12GraphicsCommandList, ID3D12Resource,
};

struct Marks {
    buffer: ID3D12Resource,
    readback: ID3D12Resource,
    readback_ptr: *const u32,
    zero: ID3D12Resource,
    gpu: u64,
    history: ReadbackHistory,
    pending_fence: AtomicU64,
    pending_frame: AtomicU64,
    last_copy_frame: AtomicU64,
}

unsafe impl Send for Marks {}
unsafe impl Sync for Marks {}

static MARKS: std::sync::OnceLock<Option<Marks>> = std::sync::OnceLock::new();

const SWEEP_EVERY: u64 = 30;

const HELD_SWEEP_EVERY: u64 = 4;

const fn sweep_cadence(any_held: bool) -> u64 {
    if any_held { HELD_SWEEP_EVERY } else { SWEEP_EVERY }
}

const RESIDENCY_SWEEP_EVERY: u64 = 2;

static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);

pub(crate) static COLD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn marks() -> Option<&'static Marks> {
    MARKS
        .get_or_init(|| {
            if !leila_shader::emit::sampled_marks_on() {
                return None;
            }
            let host = crate::host::host()?;
            let bytes = u64::from(SAMPLED_MARKS) * 4;
            let buffer = host.uav_buffer(bytes)?;
            let readback = host.read_back_buffer(bytes)?;
            let (zero, zero_ptr) = host.upload_buffer(bytes)?;
            crate::host::name(&buffer, || "texture slots shaders sampled (VRAM)".into());
            crate::host::name(&readback, || "texture slots shaders sampled (readback)".into());
            crate::host::name(&zero, || "texture slots shaders sampled (zero clear)".into());
            let mut readback_raw: *mut std::ffi::c_void = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: bytes as usize };
            let gpu = unsafe {
                std::ptr::write_bytes(zero_ptr, 0, bytes as usize);
                if let Err(e) = readback.Map(0, Some(&range), Some(&mut readback_raw)) {
                    tracing::warn!(error = %e, "could not map sampled marks readback buffer");
                    return None;
                }
                buffer.GetGPUVirtualAddress()
            };
            tracing::info!(
                sweep_every = SWEEP_EVERY,
                "texture slots shaders sample are marked in VRAM DEFAULT heap (LEILA_SAMPLED_MARKS=1)"
            );
            Some(Marks {
                buffer,
                readback,
                readback_ptr: readback_raw.cast(),
                zero,
                gpu,
                history: ReadbackHistory::new(SAMPLED_MARKS as usize * 32),
                pending_fence: AtomicU64::new(0),
                pending_frame: AtomicU64::new(0),
                last_copy_frame: AtomicU64::new(0),
            })
        })
        .as_ref()
}

pub(crate) fn gpu() -> Option<u64> {
    Some(marks()?.gpu)
}

const PARTS: usize = 8;

fn used_words() -> usize {
    used_words_for(leila_shader::emit::view_heap_limit())
}

fn used_words_for(null: u32) -> usize {
    let slots = match null {
        0 => SAMPLED_MARKS as usize * 32,
        null => null as usize + 1,
    };
    slots.div_ceil(32).next_multiple_of(4 * PARTS).min(SAMPLED_MARKS as usize)
}

pub(crate) fn evict_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        leila_shader::emit::sampled_marks_on() && std::env::var_os("LEILA_SAMPLED_EVICT").is_some_and(|v| v == "1")
    })
}

static EVICTED: std::sync::Mutex<std::collections::BTreeMap<u32, Vec<usize>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
static EVICTED_ANY: AtomicBool = AtomicBool::new(false);

static PENDING_AGAIN: std::sync::Mutex<Vec<(usize, u32)>> = std::sync::Mutex::new(Vec::new());
static PENDING_AGAIN_ANY: AtomicBool = AtomicBool::new(false);

pub(crate) static AGAIN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn evicted(heap: usize, index: u32) {
    let mut e = EVICTED.lock().unwrap_or_else(|e| e.into_inner());
    let heaps = e.entry(index).or_default();
    if !heaps.contains(&heap) {
        heaps.push(heap);
        EVICTED_ANY.store(true, Relaxed);
        AGAIN[0].fetch_add(1, Relaxed);
    }
}

pub(crate) fn wake_pending() {
    if !PENDING_AGAIN_ANY.swap(false, Relaxed) {
        return;
    }
    let pending = std::mem::take(&mut *PENDING_AGAIN.lock().unwrap_or_else(|e| e.into_inner()));
    for (heap, index) in pending {
        crate::descriptor::sampled_again(heap, index);
        AGAIN[1].fetch_add(1, Relaxed);
    }
}

fn barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

pub(crate) fn on_present(host: &crate::host::Host, list: &ID3D12GraphicsCommandList, frame: u64) -> bool {
    let Some(m) = MARKS.get().and_then(|o| o.as_ref()) else {
        return false;
    };
    let pending = m.pending_fence.load(Acquire);
    if pending != 0 {
        if !host.fence_reached(pending) {
            return false;
        }
        let copy_frame = m.pending_frame.load(Relaxed);
        consume_readback(m, copy_frame);
        m.pending_fence.store(0, Release);
    }
    let cadence = if let Some(every) = crate::resource::tex_residency_marks_cadence(frame) {
        if crate::descriptor::host::any_held_textures() { every.min(HELD_SWEEP_EVERY) } else { every }
    } else if crate::resource::tex_residency_two() && crate::resource::tex_residency_watching() {
        RESIDENCY_SWEEP_EVERY
    } else {
        sweep_cadence(crate::descriptor::host::any_held_textures() || crate::resource::tex_residency_watching())
    };
    let last = m.last_copy_frame.load(Relaxed);
    if frame < last.saturating_add(cadence) {
        return false;
    }
    m.last_copy_frame.store(frame, Relaxed);
    unsafe {
        { let _m = crate::marks::copy(list, "ours: sampled marks"); list.CopyResource(&m.readback, &m.buffer); }
        let to_dest = barrier(&m.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        list.ResourceBarrier(&[to_dest]);
        list.CopyResource(&m.buffer, &m.zero);
        let to_common = barrier(&m.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        list.ResourceBarrier(&[to_common]);
    }
    true
}

pub(crate) fn sent(fence: u64, frame: u64) {
    let Some(m) = MARKS.get().and_then(|o| o.as_ref()) else {
        return;
    };
    if fence == 0 {
        consume_readback(m, frame);
    } else {
        m.pending_frame.store(frame, Relaxed);
        m.pending_fence.store(fence, Release);
    }
}

fn consume_readback(m: &Marks, frame: u64) {
    let began = std::time::Instant::now();
    let watched = EVICTED_ANY.load(Relaxed);
    let mut again = Vec::new();
    let words = unsafe { std::slice::from_raw_parts(m.readback_ptr, used_words()) };
    let prev = m.history.completed.load(Acquire);
    let marked = m.history.consume(frame, words, |slot| {
        if watched {
            again.push(slot);
        }
    });
    if !again.is_empty() {
        let back: Vec<(u32, Vec<usize>)> = {
            let mut e = EVICTED.lock().unwrap_or_else(|e| e.into_inner());
            let found = again.iter().filter_map(|&i| Some((i, e.remove(&i)?))).collect();
            if e.is_empty() {
                EVICTED_ANY.store(false, Relaxed);
            }
            found
        };
        if !back.is_empty() {
            let mut pending = PENDING_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
            for (index, heaps) in back {
                for heap in heaps {
                    pending.push((heap, index));
                }
            }
            PENDING_AGAIN_ANY.store(true, Relaxed);
        }
    }
    if crate::resource::tex_residency_three() {
        let fresh = m.history.fresh.load(Relaxed);
        let nanos = began.elapsed().as_nanos() as u64;
        crate::resource::tex_residency_marks_read(frame, crate::frame::current(), marked, fresh, nanos);
    }
    crate::resource::tex_residency_poke();
    let now = crate::host::now_ms();
    if now >= LAST_LOG_MS.load(Relaxed) + 5000 {
        LAST_LOG_MS.store(now, Relaxed);
        let [blocked, cold, bytes] = COLD.each_ref().map(|c| c.load(Relaxed));
        let [noted, queued] = AGAIN.each_ref().map(|c| c.load(Relaxed));
        let waiting = EVICTED.lock().unwrap_or_else(|e| e.into_inner()).len();
        let span = if prev == 0 { SWEEP_EVERY } else { frame.saturating_sub(prev).max(1) };
        tracing::info!(
            "texture slots shaders sampled (LEILA_SAMPLED_MARKS=1, VRAM): {marked} marked over the last {span} frames; \
             slot eviction's last pass: of {blocked} textures shown by a slot shaders pick by index, \
             {cold} were marked by no shader within its idle time ({} MB){}",
            bytes >> 20,
            if evict_on() {
                format!(
                    "; let go with them (LEILA_SAMPLED_EVICT=1), since the start: {noted} slots picked by index put back to null, \
                     {queued} of them queued again as a shader read them, {waiting} null now"
                )
            } else {
                String::new()
            }
        );
    }
}

struct ReadbackHistory {
    completed: AtomicU64,
    seen: Box<[AtomicU32]>,
    fresh: AtomicU64,
}

impl ReadbackHistory {
    fn new(slots: usize) -> Self {
        Self { completed: AtomicU64::new(0), seen: (0..slots).map(|_| AtomicU32::new(0)).collect(), fresh: AtomicU64::new(0) }
    }

    fn consume(&self, frame: u64, words: &[u32], mut on_mark: impl FnMut(u32)) -> u64 {
        let stamp = (frame as u32).max(1);
        let before = (self.completed.load(Relaxed) as u32).max(1);
        let mut marked = 0;
        let mut fresh = 0;
        for (w, &word) in words.iter().enumerate() {
            if word == 0 {
                continue;
            }
            let mut bits = word;
            marked += u64::from(bits.count_ones());
            while bits != 0 {
                let slot = w * 32 + bits.trailing_zeros() as usize;
                if self.seen[slot].swap(stamp, Relaxed) != before {
                    fresh += 1;
                }
                on_mark(slot as u32);
                bits &= bits - 1;
            }
        }
        self.fresh.store(fresh, Relaxed);
        self.completed.store(frame, Release);
        marked
    }

    fn last_marked(&self, index: u32, from: u64) -> Option<Option<u64>> {
        let completed = self.completed.load(Acquire);
        if completed == 0 || completed < from {
            return None;
        }
        let stamp = self.seen.get(index as usize)?.load(Relaxed);
        if stamp == 0 {
            return Some(None);
        }
        let age = (completed as u32).max(1).wrapping_sub(stamp);
        if (age as i32) < 0 {
            return None;
        }
        Some(Some(completed.saturating_sub(u64::from(age))))
    }

    fn marked_since(&self, index: u32, cutoff: impl FnOnce(u64) -> u64) -> Option<bool> {
        let completed = self.completed.load(Acquire);
        let cutoff = cutoff(completed);
        if completed == 0 || cutoff > completed {
            return None;
        }
        let stamp = self.seen.get(index as usize)?.load(Relaxed);
        if stamp != 0 && (stamp.wrapping_sub((completed as u32).max(1)) as i32) > 0 {
            return None;
        }
        Some(seen_since(stamp, cutoff))
    }
}

pub(crate) fn sampled_since(index: u32, cutoff: u64) -> Option<bool> {
    MARKS.get()?.as_ref()?.history.marked_since(index, |_| cutoff)
}

pub(crate) fn last_marked(index: u32, from: u64) -> Option<Option<u64>> {
    MARKS.get()?.as_ref()?.history.last_marked(index, from)
}

pub(crate) fn sampled_lately(index: u32, frames: u64) -> Option<bool> {
    MARKS.get()?.as_ref()?.history.marked_since(index, |last| last.saturating_sub(frames))
}

fn seen_since(stamp: u32, cutoff: u64) -> bool {
    stamp != 0 && stamp.wrapping_sub(cutoff as u32) < 1 << 31
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_used_words_cover_the_heap_in_whole_parts() {
        use super::{PARTS, SAMPLED_MARKS, used_words_for};
        for null in [0, 999_999, (1 << 21) - 1, (1 << 22) - 1, 31] {
            let w = used_words_for(null);
            assert!(w.is_multiple_of(4 * PARTS) && w <= SAMPLED_MARKS as usize, "{null}");
            assert!(null == 0 || w * 32 > null as usize, "{null}");
        }
        assert_eq!(used_words_for(0), SAMPLED_MARKS as usize);
    }

    #[test]
    fn only_consumed_samples_can_classify_slots() {
        let history = super::ReadbackHistory::new(64);
        let latest = |slot| history.marked_since(slot, |frame| frame.saturating_sub(10));
        assert_eq!(latest(0), None);
        assert_eq!(history.marked_since(0, |_| 0), None);
        assert_eq!(history.consume(30, &[1, 2], |_| {
            assert_eq!(latest(0), None);
            assert_eq!(latest(33), None);
        }), 2);
        assert_eq!(latest(0), Some(true));
        assert_eq!(latest(33), Some(true));
        assert_eq!(latest(4), Some(false));
        assert_eq!(latest(64), None);
        assert_eq!(history.marked_since(4, |_| 40), None);
        assert_eq!(latest(0), Some(true));
        history.consume(60, &[1 << 4, 0], |_| {
            assert_eq!(latest(0), Some(true));
            assert_eq!(latest(4), None);
        });
        assert_eq!(latest(0), Some(false));
        assert_eq!(latest(4), Some(true));
        assert_eq!(history.marked_since(33, |_| 20), Some(true));
    }

    #[test]
    fn the_last_mark_is_the_frame_of_its_readback() {
        let history = super::ReadbackHistory::new(64);
        assert_eq!(history.last_marked(0, 0), None, "no readback yet");
        history.consume(30, &[1, 0], |_| {});
        assert_eq!(history.last_marked(0, 0), Some(Some(30)));
        assert_eq!(history.last_marked(1, 0), Some(None));
        assert_eq!(history.last_marked(0, 31), None, "a readback this old cannot speak for frame 31 on");
        history.consume(60, &[2, 0], |_| {});
        assert_eq!(history.last_marked(0, 0), Some(Some(30)));
        assert_eq!(history.last_marked(1, 40), Some(Some(60)));
        assert_eq!(history.last_marked(64, 0), None, "past the marks");
    }

    #[test]
    fn an_empty_completed_sample_is_distinct_from_no_sample() {
        let history = super::ReadbackHistory::new(32);
        assert_eq!(history.consume(30, &[0], |_| unreachable!()), 0);
        assert_eq!(history.marked_since(0, |_| 0), Some(false));
    }

    #[test]
    fn a_scheduled_first_copy_cannot_classify_a_texture_slot() {
        const CHILD: &str = "LEILA_TEST_PENDING_SAMPLED_COPY";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "sampled::tests::a_scheduled_first_copy_cannot_classify_a_texture_slot"])
                .env(CHILD, "1")
                .env("LEILA_SAMPLED_MARKS", "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            return;
        }
        let Some(marks) = super::marks() else { return };
        marks.last_copy_frame.store(30, super::Relaxed);
        super::sent(1, 30);
        assert_eq!(super::sampled_lately(0, 120), None, "upload eligibility before the fence");
        assert_eq!(super::sampled_since(0, 0), None, "eviction eligibility before the fence");
    }

    #[test]
    fn a_stamp_counts_from_the_cutoff_on() {
        use super::seen_since;
        assert!(!seen_since(0, 0));
        assert!(seen_since(10, 10));
        assert!(seen_since(11, 10));
        assert!(!seen_since(9, 10));
        assert!(seen_since(3, u64::from(u32::MAX) - 2));
        assert!(!seen_since(u32::MAX - 3, (1u64 << 32) + 2));
    }

    #[test]
    fn sweep_cadence_accelerates_while_slots_are_held() {
        use super::{HELD_SWEEP_EVERY, SWEEP_EVERY, sweep_cadence};
        assert_eq!(sweep_cadence(false), SWEEP_EVERY);
        assert_eq!(sweep_cadence(true), HELD_SWEEP_EVERY);
        assert!(sweep_cadence(true) < sweep_cadence(false));
    }
}
