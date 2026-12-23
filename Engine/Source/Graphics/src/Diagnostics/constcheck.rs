use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::host::{FastSet, Reuse};

static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

mod at {
    pub(super) const COMPARED: usize = 0;
    pub(super) const NOT_READ: usize = 1;
    pub(super) const DIFFERENT_TRANSIENT: usize = 2;
    pub(super) const DIFFERENT_ELSEWHERE: usize = 3;
    pub(super) const DIFFERENT_OFF_256: usize = 4;
    pub(super) const DIFFERENT_BYTES: usize = 5;
    pub(super) const LISTS: usize = 6;
    pub(super) const FRAMES: usize = 7;
}

static PAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static PAST_SAID: [Mutex<Vec<(usize, u8, u32)>>; 2] = [const { Mutex::new(Vec::new()) }; 2];

const PAST_SAID_MOST: [usize; 2] = [64, 32];

static LAST_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

static SIZES: Mutex<Vec<(u32, bool, u64, u32)>> = Mutex::new(Vec::new());

const SAID_PER_SIZE: u32 = 6;
const SAID_IN_ALL: u32 = 96;

fn add(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

#[derive(Default)]
pub(crate) struct Held {
    ranges: Vec<(u64, u32, usize)>,
    seen: FastSet<(u64, u32)>,
    bytes: Vec<u8>,
    taken: Option<(u64, std::time::Instant)>,
}

fn readable(from: u64, to: u64) -> Option<crate::watch::Reading> {
    let (at, len) = (from as usize, (to - from) as usize);
    let held = crate::watch::title_memory_reading_now(at, len)?;
    crate::titleviews::shown(at, len).then_some(held)
}

unsafe fn append(to: &mut Vec<u8>, address: u64, len: usize) {
    to.reserve(len);
    unsafe {
        std::ptr::copy_nonoverlapping(address as *const u8, to.as_mut_ptr().add(to.len()), len);
        to.set_len(to.len() + len);
    }
}

impl Held {
    pub(crate) fn note(&mut self, address: u64, size: u32, pipeline: usize) {
        if size != 0 && self.taken.is_none() && self.seen.insert((address, size)) {
            self.ranges.push((address, size, pipeline));
        }
    }

    fn span(&self) -> (u64, u64) {
        self.ranges.iter().fold((u64::MAX, 0), |(from, to), &(address, size, _)| {
            (from.min(address), to.max(address + u64::from(size)))
        })
    }

    pub(crate) fn take(&mut self) {
        if self.ranges.is_empty() || self.taken.is_some() {
            return;
        }
        self.taken = Some((crate::frame::current(), std::time::Instant::now()));
        self.bytes.clear();
        let (from, to) = self.span();
        let Some(_held) = readable(from, to) else {
            return;
        };
        for &(address, size, _) in &self.ranges {
            unsafe { append(&mut self.bytes, address, size as usize) };
        }
    }

    pub(crate) fn compare(&mut self) {
        let Some((frame, when)) = self.taken.take() else {
            return;
        };
        let (from, to) = self.span();
        let held = if self.bytes.is_empty() { None } else { readable(from, to) };
        if held.is_none() {
            add(at::NOT_READ, self.ranges.len() as u64);
        } else {
            add(at::COMPARED, self.ranges.len() as u64);
            let mut offset = 0;
            let mut any = false;
            let mut now = Vec::new();
            for &(address, size, pipeline) in &self.ranges {
                let then = &self.bytes[offset..offset + size as usize];
                offset += size as usize;
                now.clear();
                unsafe { append(&mut now, address, size as usize) };
                if then == now.as_slice() {
                    continue;
                }
                any = true;
                differs(address, size, pipeline, then, &now, frame, when);
            }
            if any {
                add(at::LISTS, 1);
                if LAST_FRAME.swap(frame, Relaxed) != frame {
                    add(at::FRAMES, 1);
                }
            }
        }
        drop(held);
        self.ranges.clear();
        self.seen.clear();
        self.bytes.clear();
    }

    pub(crate) fn reuse(&mut self) {
        self.ranges.reuse();
        self.seen.reuse();
        self.bytes.reuse();
        self.taken = None;
    }
}

fn differs(address: u64, size: u32, pipeline: usize, then: &[u8], now: &[u8], frame: u64, when: std::time::Instant) {
    let differ = then.iter().zip(now).filter(|(a, b)| a != b).count();
    let first = then.iter().zip(now).position(|(a, b)| a != b).unwrap_or(0) & !3;
    let transient = crate::regions::in_execute_read(address as usize, size as usize);
    add(if transient { at::DIFFERENT_TRANSIENT } else { at::DIFFERENT_ELSEWHERE }, 1);
    add(at::DIFFERENT_OFF_256, u64::from(!address.is_multiple_of(256)));
    add(at::DIFFERENT_BYTES, differ as u64);
    if !said(size, transient) {
        return;
    }
    let dwords = |bytes: &[u8]| {
        bytes[first..]
            .chunks_exact(4)
            .take(4)
            .map(|d| format!("{:08x}", u32::from_le_bytes([d[0], d[1], d[2], d[3]])))
            .collect::<Vec<_>>()
            .join(" ")
    };
    tracing::warn!(
        "table constants: those read in the heap view changed between their list's submission and its run: {address:#x}+{size:#x} \
         ({} 256 bytes; {}), named by a bind of pipeline {pipeline:#x}; {differ} bytes differ, from +{first:#x}: {} at \
         the submission, {} now; submitted in frame {frame}, {:.1} ms ago, now frame {}",
        if address.is_multiple_of(256) { "on" } else { "off" },
        crate::regions::describe(crate::regions::base_of(address as usize)),
        dwords(then),
        dwords(now),
        when.elapsed().as_secs_f64() * 1e3,
        crate::frame::current(),
    );
}

fn said(size: u32, transient: bool) -> bool {
    let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
    let all: u32 = sizes.iter().map(|s| s.3).sum();
    let at = match sizes.iter().position(|s| s.0 == size && s.1 == transient) {
        Some(at) => at,
        None => {
            sizes.push((size, transient, 0, 0));
            sizes.len() - 1
        }
    };
    let entry = &mut sizes[at];
    entry.2 += 1;
    let say = entry.3 < SAID_PER_SIZE && all < SAID_IN_ALL;
    entry.3 += u32::from(say);
    say
}

pub(crate) fn read_past(
    place: (usize, u8, u32),
    address: u64,
    size: u32,
    end: u32,
    computed: u32,
    program: impl FnOnce() -> String,
) {
    PAST[0].fetch_add(1, Relaxed);
    let past = end > size;
    let past_room = end > size.next_multiple_of(256);
    PAST[1].fetch_add(u64::from(past), Relaxed);
    PAST[2].fetch_add(u64::from(past_room), Relaxed);
    PAST[3].fetch_add(u64::from(computed != 0), Relaxed);
    if !past && computed == 0 {
        return;
    }
    let which = usize::from(!past);
    {
        let mut said = PAST_SAID[which].lock().unwrap_or_else(|e| e.into_inner());
        if said.len() >= PAST_SAID_MOST[which] || said.contains(&place) {
            return;
        }
        said.push(place);
    }
    tracing::debug!(
        "table constants: a stage reads them in the heap view at offsets that can pass their size: program {} table \
         s{}+{}, {size} bytes at {address:#x} ({} 256 bytes), read to byte {end} at fixed offsets{}, {computed} reads \
         at offsets the code computes",
        program(),
        place.1,
        place.2,
        if address.is_multiple_of(256) { "on" } else { "off" },
        if past_room {
            " (past the room on 256 bytes)"
        } else if past {
            " (past the size)"
        } else {
            ""
        },
    );
}

pub(crate) fn line(frames: f64) {
    let c: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect();
    let f = |i: usize| c[i] as f64 / frames;
    let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    sizes.sort_unstable_by_key(|s| std::cmp::Reverse(s.2));
    let by_size: Vec<String> = sizes
        .iter()
        .take(16)
        .map(|&(size, transient, n, _)| format!("{n} of {size} bytes {}", if transient { "in the transient pool" } else { "elsewhere" }))
        .collect();
    tracing::debug!(
        "  constants read in the heap view, their bytes at the list's submission against those when it has run, per \
         frame: {:.0} ranges compared, {:.0} not read; {:.2} differ in the transient pool, {:.2} elsewhere ({:.2} of \
         both off 256 bytes, {:.0} bytes); {:.2} lists with one; since the last line {} frames with such a list; \
         ranges that differ since the start, by size: {}",
        f(at::COMPARED),
        f(at::NOT_READ),
        f(at::DIFFERENT_TRANSIENT),
        f(at::DIFFERENT_ELSEWHERE),
        f(at::DIFFERENT_OFF_256),
        f(at::DIFFERENT_BYTES),
        f(at::LISTS),
        c[at::FRAMES],
        if by_size.is_empty() { "none".to_owned() } else { by_size.join(", ") },
    );
    let p: Vec<f64> = PAST.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    tracing::debug!(
        "  constant views in the heap view that binds' stages read, per frame: {:.0}; read at fixed offsets past \
         their size {:.1}, {:.1} of them past their room on 256 bytes; read at offsets the code computes {:.1}; \
         places said since the start: {} read past their size, {} read at computed offsets only",
        p[0],
        p[1],
        p[2],
        p[3],
        PAST_SAID[0].lock().unwrap_or_else(|e| e.into_inner()).len(),
        PAST_SAID[1].lock().unwrap_or_else(|e| e.into_inner()).len(),
    );
}
