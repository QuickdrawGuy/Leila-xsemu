use std::sync::atomic::AtomicU64;
use std::thread::Thread;

use super::*;

const WINDOWS: usize = 8;

const WINDOW: Duration = Duration::from_secs(1);

const IDLE: Duration = Duration::from_millis(50);

const RETRY: Duration = Duration::from_millis(250);

const SAY_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Scratch,
    Shared,
    Card,
}

const LANES: [(Kind, u64, u64); 5] = [
    (Kind::Scratch, SCRATCH_FIRST, 4 << 20),
    (Kind::Scratch, SCRATCH_CHUNK, 32 << 20),
    (Kind::Shared, SCRATCH_FIRST, 4 << 20),
    (Kind::Shared, SCRATCH_CHUNK, 32 << 20),
    (Kind::Card, crate::ahead::SIZE, 4 << 20),
];

pub(super) struct Lane<T> {
    size: u64,
    most: usize,
    ready: Vec<T>,
    asked: u32,
    windows: [u32; WINDOWS],
    at: usize,
}

impl<T> Lane<T> {
    pub(super) const fn new(size: u64, most_bytes: u64) -> Self {
        Lane {
            size,
            most: (most_bytes / size) as usize,
            ready: Vec::new(),
            asked: 0,
            windows: [0; WINDOWS],
            at: 0,
        }
    }

    pub(super) fn take(&mut self) -> Option<T> {
        self.asked = self.asked.saturating_add(1);
        self.ready.pop()
    }

    pub(super) fn tick(&mut self) {
        self.windows[self.at] = self.asked;
        self.at = (self.at + 1) % WINDOWS;
        self.asked = 0;
    }

    pub(super) fn target(&self) -> usize {
        let busiest = self.windows.iter().copied().max().unwrap_or(0).max(self.asked);
        (busiest as usize).min(self.most)
    }

    pub(super) fn short(&self) -> usize {
        self.target().saturating_sub(self.ready.len())
    }

    pub(super) fn give(&mut self, thing: T) -> Option<T> {
        if self.ready.len() >= self.target() {
            return Some(thing);
        }
        self.ready.push(thing);
        None
    }

    pub(super) fn over(&mut self) -> Vec<T> {
        let past = self.ready.len().saturating_sub(self.target());
        self.ready.drain(..past).collect()
    }

    pub(super) fn all(&mut self) -> Vec<T> {
        std::mem::take(&mut self.ready)
    }

    pub(super) fn bytes(&self) -> u64 {
        self.ready.len() as u64 * self.size
    }
}

fn on() -> bool {
    if cfg!(test) {
        return false;
    }
    crate::toggled!("LEILA_RESIDENT_AHEAD")
}

static CHUNKS: Mutex<[Lane<Chunk>; 4]> = Mutex::new([
    Lane::new(LANES[0].1, LANES[0].2),
    Lane::new(LANES[1].1, LANES[1].2),
    Lane::new(LANES[2].1, LANES[2].2),
    Lane::new(LANES[3].1, LANES[3].2),
]);

static CARDS: Mutex<Lane<ID3D12Resource>> = Mutex::new(Lane::new(LANES[4].1, LANES[4].2));

static FILLER: OnceLock<Thread> = OnceLock::new();

static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
mod at {
    pub(super) const TAKEN: usize = 0;
    pub(super) const OWN: usize = 1;
    pub(super) const OWN_US: usize = 2;
    pub(super) const OWN_LONGEST: usize = 3;
    pub(super) const MADE: usize = 4;
    pub(super) const MADE_US: usize = 5;
    pub(super) const MADE_LONGEST: usize = 6;
    pub(super) const LET_GO: usize = 7;
    pub(super) const RESIDENT: usize = 8;
    pub(super) const RESIDENT_US: usize = 9;
    pub(super) const MAPPED: usize = 10;
    pub(super) const MAPPED_US: usize = 11;
}

thread_local! {
    static FILLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn own_wait(mapped: bool, started: Instant) -> bool {
    if !FILLING.get() {
        return false;
    }
    let us = started.elapsed().as_micros() as u64;
    let (n, t) = if mapped { (at::MAPPED, at::MAPPED_US) } else { (at::RESIDENT, at::RESIDENT_US) };
    COUNTS[n].fetch_add(1, Ordering::Relaxed);
    COUNTS[t].fetch_add(us, Ordering::Relaxed);
    true
}

pub(super) fn chunk_lane(host: &Host, size: u64, wb: bool, shared: bool, card_ok: bool) -> Option<usize> {
    if !on() {
        return None;
    }
    let kind = if shared {
        Kind::Shared
    } else if card_ok {
        if !scratch_card(host) {
            return None;
        }
        Kind::Scratch
    } else if !scratch_card(host) && wb == scratch_wb(host) {
        Kind::Scratch
    } else {
        return None;
    };
    LANES.iter().position(|&(k, s, _)| k == kind && s == size)
}

pub(super) fn take_chunk(lane: usize) -> Option<Chunk> {
    let taken = CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[lane].take();
    asked(taken.is_some());
    taken
}

pub(super) fn card_lane(size: u64) -> bool {
    on() && size == LANES[4].1
}

pub(super) fn take_card() -> Option<ID3D12Resource> {
    let taken = CARDS.lock().unwrap_or_else(|e| e.into_inner()).take();
    asked(taken.is_some());
    taken
}

fn asked(taken: bool) {
    if taken {
        COUNTS[at::TAKEN].fetch_add(1, Ordering::Relaxed);
    }
    start();
    if let Some(filler) = FILLER.get() {
        filler.unpark();
    }
}

pub(super) fn made_by_list(started: Instant) {
    let us = started.elapsed().as_micros() as u64;
    COUNTS[at::OWN].fetch_add(1, Ordering::Relaxed);
    COUNTS[at::OWN_US].fetch_add(us, Ordering::Relaxed);
    COUNTS[at::OWN_LONGEST].fetch_max(us, Ordering::Relaxed);
}

pub(super) fn let_go_chunks() -> u64 {
    let gone: Vec<Chunk> = {
        let mut lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        lanes.iter_mut().flat_map(Lane::all).collect()
    };
    let bytes = gone.iter().map(c_bytes).sum();
    COUNTS[at::LET_GO].fetch_add(gone.len() as u64, Ordering::Relaxed);
    drop(gone);
    bytes
}

fn c_bytes(chunk: &Chunk) -> u64 {
    unsafe { chunk.buffer.GetDesc() }.Width
}

fn start() {
    if cfg!(test) {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        match std::thread::Builder::new().name("leila-resident-ahead".into()).spawn(fill) {
            Ok(handle) => {
                let _ = FILLER.set(handle.thread().clone());
            }
            Err(_) => tracing::warn!("no thread for new memory made ahead: lists make their own"),
        }
    });
}

fn fill() {
    crate::cores::keep_off_the_frames_cores("leila-resident-ahead");
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    FILLING.set(true);
    let Some(host) = host() else { return };
    let mut window = Instant::now();
    let mut said = Instant::now();
    let mut said_counts = [0u64; 12];
    let mut retry = [None::<Instant>; LANES.len()];
    loop {
        if window.elapsed() >= WINDOW {
            window = Instant::now();
            tick();
        }
        if !step(host, &mut retry) {
            std::thread::park_timeout(IDLE);
        }
        if said.elapsed() >= SAY_EVERY {
            said = Instant::now();
            let counts = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
            if counts != said_counts {
                said_counts = counts;
                line(&counts);
            }
        }
    }
}

fn tick() {
    let chunks: Vec<Chunk> = {
        let mut lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        lanes.iter_mut().flat_map(|lane| {
            lane.tick();
            lane.over()
        })
        .collect()
    };
    let cards = {
        let mut lane = CARDS.lock().unwrap_or_else(|e| e.into_inner());
        lane.tick();
        lane.over()
    };
    COUNTS[at::LET_GO].fetch_add((chunks.len() + cards.len()) as u64, Ordering::Relaxed);
    drop((chunks, cards));
}

fn step(host: &Host, retry: &mut [Option<Instant>; LANES.len()]) -> bool {
    let critical = crate::residency::critical_commit();
    if critical {
        let_go_chunks();
    }
    let mut made_any = false;
    for (i, &(kind, size, _)) in LANES.iter().enumerate() {
        if kind != Kind::Card && critical {
            continue;
        }
        let short = match kind {
            Kind::Card => CARDS.lock().unwrap_or_else(|e| e.into_inner()).short(),
            Kind::Scratch | Kind::Shared => CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[i].short(),
        };
        if short == 0 || retry[i].is_some_and(|at| Instant::now() < at) {
            continue;
        }
        let started = Instant::now();
        let kept = match kind {
            Kind::Card => host.uav_buffer_now(size).map(|card| {
                name(&card, || "a card buffer made ahead".into());
                crate::cardledger::retag(&card, crate::cardledger::Kind::AheadStore);
                let back = CARDS.lock().unwrap_or_else(|e| e.into_inner()).give(card);
                back.is_none()
            }),
            Kind::Scratch | Kind::Shared => {
                let card = kind == Kind::Scratch && scratch_card(host);
                let wb = kind == Kind::Scratch && scratch_wb(host);
                new_chunk(host, size, wb, kind == Kind::Shared, card).map(|chunk| {
                    let back = CHUNKS.lock().unwrap_or_else(|e| e.into_inner())[i].give(chunk);
                    back.is_none()
                })
            }
        };
        retry[i] = kept.is_none().then(|| Instant::now() + RETRY);
        let Some(kept) = kept else { continue };
        let us = started.elapsed().as_micros() as u64;
        COUNTS[at::MADE].fetch_add(1, Ordering::Relaxed);
        COUNTS[at::MADE_US].fetch_add(us, Ordering::Relaxed);
        COUNTS[at::MADE_LONGEST].fetch_max(us, Ordering::Relaxed);
        if !kept {
            COUNTS[at::LET_GO].fetch_add(1, Ordering::Relaxed);
        }
        made_any = true;
    }
    made_any
}

fn line(counts: &[u64; 12]) {
    let ms = |i: usize| counts[i] as f64 / 1000.0;
    let (chunks, chunk_bytes) = {
        let lanes = CHUNKS.lock().unwrap_or_else(|e| e.into_inner());
        (lanes.iter().map(|l| l.ready.len()).sum::<usize>(), lanes.iter().map(Lane::bytes).sum::<u64>())
    };
    let cards = CARDS.lock().unwrap_or_else(|e| e.into_inner()).ready.len();
    let uav = uav_pool::UAV_SPARE_STATS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let placed = super::place::PLACED_POOL.each_ref().map(|c| c.load(Ordering::Relaxed));
    tracing::info!(
        "new memory for lists made ahead (LEILA_RESIDENT_AHEAD), since the start: {} taken, {} made by lists that found none \
         ready ({:.1} ms, the longest {:.1} ms); made here {} ({:.1} ms, the longest {:.1} ms; waited for {} times resident, \
         {:.1} ms, and {} times mapped, {:.1} ms), {} let go unused; ready now {chunks} scratch chunks ({} MB) and {cards} card \
         buffers. The card's scratch pool: {} taken from it, {} not found there; placed constants' buffers {} back to it, {} let go as a slot still showed them",
        counts[at::TAKEN],
        counts[at::OWN],
        ms(at::OWN_US),
        ms(at::OWN_LONGEST),
        counts[at::MADE],
        ms(at::MADE_US),
        ms(at::MADE_LONGEST),
        counts[at::RESIDENT],
        ms(at::RESIDENT_US),
        counts[at::MAPPED],
        ms(at::MAPPED_US),
        counts[at::LET_GO],
        chunk_bytes >> 20,
        uav[0],
        uav[1],
        placed[0],
        placed[1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_keeps_what_the_busiest_recent_window_asked() {
        let mut lane: Lane<u32> = Lane::new(4 << 20, 32 << 20);
        assert_eq!((lane.target(), lane.short()), (0, 0));
        assert_eq!(lane.give(1), Some(1), "nothing is kept for a lane no one asked of");
        for _ in 0..3 {
            assert_eq!(lane.take(), None);
        }
        assert_eq!((lane.target(), lane.short()), (3, 3));
        lane.tick();
        assert_eq!(lane.target(), 3);
        for id in 10..13 {
            assert_eq!(lane.give(id), None);
        }
        assert_eq!((lane.short(), lane.bytes()), (0, 12 << 20));
        assert_eq!(lane.give(13), Some(13), "a full lane gives the new one back");
        assert_eq!(lane.take(), Some(12));
        assert_eq!(lane.short(), 1);
    }

    #[test]
    fn a_lane_lets_go_past_its_target_once_asking_falls() {
        let mut lane: Lane<u32> = Lane::new(64 << 10, 4 << 20);
        for _ in 0..5 {
            lane.take();
        }
        lane.tick();
        for id in 0..5 {
            assert_eq!(lane.give(id), None);
        }
        for k in 0..WINDOWS - 1 {
            assert_eq!(lane.take(), Some(if k == 0 { 4 } else { 9 }));
            lane.tick();
            assert_eq!(lane.target(), 5, "the busy window is still one of the last eight");
            assert!(lane.over().is_empty());
            assert_eq!(lane.give(9), None);
        }
        assert_eq!(lane.ready, vec![0, 1, 2, 3, 9]);
        assert_eq!(lane.take(), Some(9));
        lane.tick();
        assert_eq!(lane.target(), 1);
        assert_eq!(lane.over(), vec![0, 1, 2]);
        assert_eq!(lane.ready, vec![3]);
        for _ in 0..WINDOWS {
            lane.tick();
        }
        assert_eq!(lane.target(), 0);
        assert_eq!(lane.over(), vec![3]);
    }

    #[test]
    fn a_lane_keeps_no_more_than_its_bytes() {
        let mut lane: Lane<u32> = Lane::new(SCRATCH_CHUNK, 32 << 20);
        for _ in 0..1000 {
            lane.take();
        }
        assert_eq!((lane.target(), lane.short()), (8, 8));
        for id in 0..8 {
            assert_eq!(lane.give(id), None);
        }
        assert_eq!(lane.give(8), Some(8));
        assert_eq!(lane.bytes(), 32 << 20);
        assert_eq!(lane.all().len(), 8);
        assert_eq!(lane.short(), 8);
    }

    #[test]
    fn the_lanes_are_the_sizes_lists_ask_for() {
        let sizes: Vec<(Kind, u64)> = LANES.iter().map(|&(k, s, _)| (k, s)).collect();
        assert_eq!(sizes, vec![
            (Kind::Scratch, 256 << 10),
            (Kind::Scratch, 4 << 20),
            (Kind::Shared, 256 << 10),
            (Kind::Shared, 4 << 20),
            (Kind::Card, 64 << 10),
        ]);
        assert_eq!(uav_pool::uav_bucket_size(crate::ahead::SIZE), LANES[4].1);
        let most: Vec<usize> = LANES.iter().map(|&(_, s, b)| Lane::<()>::new(s, b).most).collect();
        assert_eq!(most, vec![16, 8, 16, 8, 64]);
        assert!(LANES.iter().map(|&(_, _, b)| b).sum::<u64>() <= 80 << 20);
    }

    #[test]
    fn off_no_lane_serves() {
        assert!(!card_lane(crate::ahead::SIZE));
        if let Some(host) = host() {
            assert_eq!(chunk_lane(host, SCRATCH_CHUNK, scratch_wb(host), false, scratch_card(host)), None);
        }
    }

    #[test]
    fn a_step_makes_what_was_asked_for_and_it_is_taken_next() {
        let Some(host) = host() else { return };
        if crate::residency::critical_commit() {
            return;
        }
        let _ = let_go_chunks();
        drop(CARDS.lock().unwrap_or_else(|e| e.into_inner()).all());
        let made = COUNTS[at::MADE].load(Ordering::Relaxed);
        assert!(take_card().is_none());
        assert!(take_chunk(0).is_none());
        let mut retry = [None; LANES.len()];
        assert!(step(host, &mut retry));
        assert_eq!(retry, [None; LANES.len()], "nothing failed");
        assert_eq!(COUNTS[at::MADE].load(Ordering::Relaxed) - made, 2);
        assert!(!step(host, &mut retry), "nothing is short any more");
        let card = take_card().expect("a card buffer made ahead");
        let (desc, gpu) = unsafe { (card.GetDesc(), card.GetGPUVirtualAddress()) };
        assert_eq!((desc.Width, desc.Flags), (64 << 10, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        assert_ne!(gpu, 0);
        let chunk = take_chunk(0).expect("a scratch chunk made ahead");
        let (width, gpu) = unsafe { (chunk.buffer.GetDesc().Width, chunk.buffer.GetGPUVirtualAddress()) };
        assert_eq!((width, gpu), (SCRATCH_FIRST, chunk.gpu));
        assert_ne!(chunk.data, 0);
        unsafe { std::ptr::write_bytes(chunk.data as *mut u8, 0xA5, SCRATCH_FIRST as usize) };
        assert_eq!(CARDS.lock().unwrap_or_else(|e| e.into_inner()).short(), 2);
        let _ = let_go_chunks();
        drop(CARDS.lock().unwrap_or_else(|e| e.into_inner()).all());
    }

    #[test]
    fn only_the_filling_threads_waits_are_counted_here() {
        let before = COUNTS[at::RESIDENT].load(Ordering::Relaxed);
        assert!(!own_wait(false, Instant::now()));
        let counted = std::thread::spawn(|| {
            FILLING.set(true);
            own_wait(false, Instant::now()) && own_wait(true, Instant::now())
        })
        .join()
        .unwrap();
        assert!(counted);
        assert!(COUNTS[at::RESIDENT].load(Ordering::Relaxed) > before);
    }
}
