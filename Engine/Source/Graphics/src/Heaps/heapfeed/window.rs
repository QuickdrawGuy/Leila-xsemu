use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, Ordering::Relaxed};

use super::Feed;

const SPAN: usize = 4 << 10;

const PENDING: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Copy,
    Running,
}

pub(super) struct Window {
    map: usize,
    copy: Box<[u64]>,
    seen: Box<[u64]>,
}

fn stripes(from: usize, to: usize) -> std::ops::Range<usize> {
    from / SPAN..to.div_ceil(SPAN)
}

impl Window {
    fn new(map: usize, len: usize) -> Window {
        let n = len.div_ceil(SPAN);
        Window { map, copy: vec![PENDING; n].into(), seen: vec![0; n].into() }
    }

    fn held(&self, from: usize, to: usize, landed: u64, running: Option<(u64, u64)>) -> Option<Held> {
        let Some(copies) = self.copy.get(stripes(from, to)) else { return Some(Held::Copy) };
        if copies.iter().any(|&send| send > landed) {
            return Some(Held::Copy);
        }
        let (done, cut) = running?;
        self.seen[stripes(from, to)].iter().any(|&s| s > done && s <= cut).then_some(Held::Running)
    }

    fn wrote(&mut self, from: usize, to: usize, cut: u64) {
        self.seen[stripes(from, to)].fill(cut + 1);
    }

    fn queued(&mut self, from: usize, to: usize) {
        if let Some(copies) = self.copy.get_mut(stripes(from, to)) {
            copies.fill(PENDING);
        }
    }

    fn taken(&mut self, from: usize, to: usize, send: u64, number: u64) {
        if let Some(copies) = self.copy.get_mut(stripes(from, to)) {
            copies.fill(send);
            self.seen[stripes(from, to)].fill(number);
        }
    }
}

struct Landing {
    taken: u64,
    went: u64,
    signals: VecDeque<(u64, u64)>,
    landed: u64,
}

impl Landing {
    const fn new() -> Landing {
        Landing { taken: 0, went: 0, signals: VecDeque::new(), landed: 0 }
    }

    fn take(&mut self) -> u64 {
        self.taken += 1;
        self.taken
    }

    fn signalled(&mut self, value: u64) {
        if self.went > self.signals.back().map_or(self.landed, |s| s.0) {
            self.signals.push_back((self.went, value));
        }
    }

    fn landed(&mut self, ran: impl Fn(u64) -> bool) -> u64 {
        while let Some(&(send, value)) = self.signals.front() {
            if !ran(value) {
                break;
            }
            self.landed = send;
            self.signals.pop_front();
        }
        self.landed
    }
}

static LANDING: Mutex<Landing> = Mutex::new(Landing::new());

fn look() -> u64 {
    let landed = landing().landed(crate::host::copies_ran);
    LANDED.store(landed, Ordering::Release);
    landed
}

fn landing() -> std::sync::MutexGuard<'static, Landing> {
    LANDING.lock().unwrap_or_else(|e| e.into_inner())
}

static USED: AtomicBool = AtomicBool::new(false);
static LANDED: AtomicU64 = AtomicU64::new(0);
static CUT: AtomicU64 = AtomicU64::new(0);

static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
const LARGE: usize = 0;
const SMALL: usize = 2;
const COPY: usize = 4;
const RUNNING: usize = 6;
const OFF: usize = 8;
const LENT: usize = 10;

fn count(what: usize, bytes: usize) {
    COUNTS[what].fetch_add(1, Relaxed);
    COUNTS[what + 1].fetch_add(bytes as u64, Relaxed);
}

pub(super) fn in_use() -> bool {
    USED.load(Ordering::Acquire)
}

pub(super) fn on() -> bool {
    in_use() && crate::cardwindow::on()
}

pub(super) fn ends() {
    USED.store(false, Ordering::Release);
}

impl Feed {
    pub(super) fn window_starts(&mut self, map: *mut u8, len: usize) {
        self.window = Some(Window::new(map as usize, len));
        USED.store(true, Ordering::Release);
    }

    pub(super) fn window_place(&mut self, from: usize, to: usize, large: bool) -> Option<*mut u8> {
        let window = self.window.as_mut()?;
        if !crate::cardwindow::on() {
            count(OFF, to - from);
            return None;
        }
        let cut = CUT.load(Ordering::Acquire);
        let running = large.then(|| (crate::host::finished(), cut));
        let known = LANDED.load(Ordering::Acquire);
        let mut held = window.held(from, to, known, running);
        if held == Some(Held::Copy) {
            held = window.held(from, to, look(), running);
        }
        match held {
            Some(why) => {
                count(if why == Held::Copy { COPY } else { RUNNING }, to - from);
                None
            }
            None => {
                window.wrote(from, to, cut);
                count(if large { LARGE } else { SMALL }, to - from);
                Some((window.map + from) as *mut u8)
            }
        }
    }

    pub(super) fn window_queued(&mut self, at: u64, len: u64, lent: bool) {
        if let Some(window) = &mut self.window {
            window.queued(at as usize, (at + len) as usize);
            if lent {
                count(LENT, len as usize);
            }
        }
    }

    pub(super) fn window_taken(&mut self, number: u64, copies: impl ExactSizeIterator<Item = (u64, u64)>) {
        if let Some(window) = self.window.as_mut().filter(|_| copies.len() != 0) {
            let send = landing().take();
            for (at, len) in copies {
                window.taken(at as usize, (at + len) as usize, send, number);
            }
        }
    }
}

pub(super) fn landed() {
    std::sync::atomic::fence(Ordering::SeqCst);
}

pub(super) fn went() {
    if in_use() {
        let mut l = landing();
        l.went = l.taken;
    }
}

pub(super) fn signalled(value: u64) {
    if in_use() {
        landing().signalled(value);
        look();
    }
}

pub(super) fn cut(number: u64) {
    if in_use() {
        CUT.fetch_max(number, Ordering::Release);
    }
}

pub(super) fn idle() -> Option<&'static str> {
    if !in_use() {
        Some("the graphics heap is not in card memory the processor writes")
    } else {
        super::check_active().then_some("LEILA_HEAP_CHECK reads what is queued")
    }
}

pub(super) fn line(frames: f64) {
    if !in_use() {
        return;
    }
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    crate::traffic::add(crate::traffic::WINDOW, c[LARGE + 1] + c[SMALL + 1]);
    let c = c.map(|n| n as f64 / frames);
    let mb = |i: usize| c[i + 1] / 1e6;
    let ([speed, own], lost) = crate::cardwindow::state();
    tracing::info!(
        "card window (LEILA_CARD_WINDOW), a frame: written in place {:.1} large ranges of {:.2} MB and {:.1} small ones' blocks \
         of {:.3} MB; by the copy queue behind an older copy {:.1} of {:.3} MB, behind a submission that runs {:.1} of {:.3} MB, \
         by the arm {:.1} of {:.2} MB; from title memory by the card {:.1} of {:.2} MB; the card last read the heap at {speed} GB/s, its ordinary memory at {own}{}",
        c[LARGE],
        mb(LARGE),
        c[SMALL],
        mb(SMALL),
        c[COPY],
        mb(COPY),
        c[RUNNING],
        mb(RUNNING),
        c[OFF],
        mb(OFF),
        c[LENT],
        mb(LENT),
        if lost { ", moved to the PC's memory" } else { "" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEN: usize = 16 * SPAN;

    fn filled() -> Window {
        let mut w = Window::new(0, LEN);
        assert_eq!(w.held(0, 1, u64::MAX - 1, None), Some(Held::Copy));
        w.taken(0, LEN, 1, 0);
        assert_eq!(w.held(0, LEN, 0, None), Some(Held::Copy));
        assert_eq!(w.held(0, LEN, 1, Some((0, 0))), None);
        w
    }

    #[test]
    fn a_write_waits_for_every_older_copy_it_touches() {
        let mut w = filled();
        w.queued(2 * SPAN, 6 * SPAN);
        assert_eq!(w.held(2 * SPAN - 8, 2 * SPAN, 1, None), None);
        assert_eq!(w.held(2 * SPAN - 8, 2 * SPAN + 1, 1, None), Some(Held::Copy));
        assert_eq!(w.held(6 * SPAN - 1, 6 * SPAN + 64, 1, None), Some(Held::Copy));
        assert_eq!(w.held(6 * SPAN, 6 * SPAN + 64, 1, None), None);
        w.taken(2 * SPAN, 6 * SPAN, 2, 0);
        assert_eq!(w.held(3 * SPAN, 4 * SPAN, 1, None), Some(Held::Copy));
        assert_eq!(w.held(3 * SPAN, 4 * SPAN, 2, None), None);
        assert_eq!(w.held(LEN - 8, LEN + 1, 9, None), Some(Held::Copy));
    }

    #[test]
    fn a_running_submission_holds_back_large_ranges_alone() {
        let mut w = filled();
        w.wrote(SPAN, SPAN + 8, 4);
        assert_eq!(w.held(SPAN, 2 * SPAN, 1, Some((4, 4))), None);
        assert_eq!(w.held(SPAN, 2 * SPAN, 1, Some((4, 5))), Some(Held::Running));
        assert_eq!(w.held(SPAN, 2 * SPAN, 1, None), None);
        assert_eq!(w.held(2 * SPAN, 3 * SPAN, 1, Some((4, 5))), None);
        assert_eq!(w.held(SPAN, 2 * SPAN, 1, Some((5, 5))), None);
        w.queued(4 * SPAN, 5 * SPAN);
        w.taken(4 * SPAN, 5 * SPAN, 2, 7);
        assert_eq!(w.held(4 * SPAN, 5 * SPAN, 1, Some((6, 7))), Some(Held::Copy));
        assert_eq!(w.held(4 * SPAN, 5 * SPAN, 2, Some((6, 7))), Some(Held::Running));
        assert_eq!(w.held(4 * SPAN, 5 * SPAN, 2, None), None);
        assert_eq!(w.held(4 * SPAN, 5 * SPAN, 2, Some((7, 7))), None);
    }

    #[test]
    fn a_send_has_landed_once_the_fence_behind_it_was_reached() {
        let mut l = Landing::new();
        assert_eq!((l.take(), l.take()), (1, 2));
        l.signalled(10);
        assert_eq!(l.landed(|_| true), 0, "taken only");
        l.went = l.taken;
        l.signalled(11);
        l.signalled(12);
        assert_eq!(l.signals, [(2, 11)]);
        assert_eq!(l.take(), 3);
        l.signalled(13);
        l.went = l.taken;
        l.signalled(14);
        assert_eq!(l.landed(|v| v <= 10), 0);
        assert_eq!(l.landed(|v| v <= 13), 2);
        assert_eq!(l.landed(|v| v <= 14), 3);
        l.signalled(15);
        assert!(l.signals.is_empty());
    }

    #[test]
    fn both_ways_together_end_with_the_bytes_announced_last() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        let (mut w, mut l) = (filled(), Landing { taken: 1, went: 1, signals: VecDeque::new(), landed: 1 });
        let (mut title, mut card) = (vec![0u32; LEN], vec![0u32; LEN]);
        let mut queued: Vec<(usize, Vec<u32>)> = Vec::new();
        let mut sent: VecDeque<(u64, Vec<(usize, Vec<u32>)>)> = VecDeque::new();
        let (mut fence, mut on, mut ways) = (0u64, true, [0usize; 3]);
        for turn in 1..=60_000u32 {
            match next(8) {
                0..=4 => {
                    let len = 1 + if next(4) == 0 { next(3 * SPAN) } else { next(200) };
                    let from = next(LEN - len);
                    title[from..from + len].fill(turn);
                    let frozen = len > 2 * SPAN;
                    let landed = l.landed(|v| v <= fence);
                    if !frozen && on && w.held(from, from + len, landed, None).is_none() {
                        w.wrote(from, from + len, 0);
                        card[from..from + len].fill(turn);
                        ways[0] += 1;
                    } else {
                        w.queued(from, from + len);
                        queued.push((from, title[from..from + len].to_vec()));
                        ways[1 + usize::from(frozen)] += 1;
                    }
                }
                5 if !queued.is_empty() => {
                    let send = l.take();
                    for (at, bytes) in &queued {
                        w.taken(*at, at + bytes.len(), send, 0);
                    }
                    l.went = l.taken;
                    l.signalled(send);
                    sent.push_back((send, std::mem::take(&mut queued)));
                }
                6 => {
                    if let Some((send, copies)) = sent.pop_front() {
                        for (at, bytes) in copies {
                            card[at..at + bytes.len()].copy_from_slice(&bytes);
                        }
                        fence = send;
                    }
                }
                _ => on = next(6) != 0,
            }
            if queued.is_empty() && sent.is_empty() {
                assert_eq!(card, title, "turn {turn}");
            }
        }
        for (at, bytes) in sent.into_iter().flat_map(|(_, copies)| copies).chain(queued) {
            card[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        assert_eq!(card, title);
        assert!(ways.iter().all(|&n| n > 1000), "{ways:?}");
    }

    #[test]
    fn a_heap_elsewhere_is_fed_as_before() {
        assert!(!in_use() && !on());
        assert_eq!(idle(), Some("the graphics heap is not in card memory the processor writes"));
    }

    fn send(host: &crate::host::Host, number: u64) -> Option<impl Sized + use<>> {
        let (queued, to) = super::super::take_for_send(number)?;
        let copies: Vec<crate::host::CopyRef<'_>> = queued
            .iter()
            .map(|q| crate::host::CopyRef { class: crate::host::CopyClass::Heap, to: &to, from: &q.buffer, offset: q.offset, at: q.at, len: q.len })
            .collect();
        host.copy_send_refs(number, &copies);
        super::super::copies_went();
        host.signal_copies();
        drop(copies);
        Some((queued, to))
    }

    #[test]
    #[ignore = "needs an NVIDIA card without a large BAR"]
    fn the_cards_heap_holds_what_was_announced_last() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "the_cards_heap_holds_what_was_announced_last",
            &[("LEILA_CARD_WINDOW", "auto"), ("LEILA_HEAP_COALESCE", "1"), ("LEILA_HEAP_SMALL_LANES", "1"), ("LEILA_HEAP_STREAM", "1")],
            the_cards_heap_holds_what_was_announced_last_body,
        );
    }

    #[test]
    #[ignore = "needs an NVIDIA card without a large BAR"]
    fn a_heap_that_leaves_holds_what_was_announced_last() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_heap_that_leaves_holds_what_was_announced_last",
            &[("LEILA_CARD_WINDOW", "auto"), ("LEILA_HEAP_COALESCE", "1"), ("LEILA_HEAP_SMALL_LANES", "1"), ("LEILA_HEAP_STREAM", "1")],
            || announced_last(true),
        );
    }

    fn the_cards_heap_holds_what_was_announced_last_body() {
        announced_last(false);
    }

    fn announced_last(moves: bool) {
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

        use crate::cardhome::To;
        const SIZE: usize = 8 << 20;
        let host = crate::host::host().expect("a D3D12 device");
        let title = vec![0x11u8; SIZE].leak();
        let start = title.as_ptr() as usize;
        super::super::hooked();
        let fed = crate::shadow::Shadow::test_fed(start as u64, SIZE as u64).expect("the fed heap");
        assert!(fed.fed_in_window(), "the heap is not in the window");
        assert!(super::super::fill(&fed) && on());
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        let (mut number, mut kept, mut grids) = (0, Vec::new(), Vec::new());
        for turn in 0..20_000usize {
            let len = if next(16) == 0 { 4097 + next(200 << 10) } else { 1 + next(700) };
            if next(60) == 0 {
                crate::flip::switch(if next(3) == 0 { crate::flip::CARD_WINDOW } else { 0 });
            }
            let from = if next(2) == 0 { next(64 << 10) } else { next(SIZE - len) };
            unsafe { std::ptr::write_bytes((start + from) as *mut u8, turn as u8, len) };
            super::super::written(start + from, len, super::super::Event::WriteBack);
            let to = match turn {
                9_000 | 12_000 => Some(To::Own),
                15_000 => Some(To::Window),
                _ => None,
            };
            if let Some(to) = to.filter(|_| moves) {
                let address = |b: &ID3D12Resource| unsafe { b.GetGPUVirtualAddress() };
                let grid = fed.on_element(start as u64 + 4, 12).expect("a buffer on another grid");
                let before = [address(&fed.buffer), address(&grid.0)];
                let since = std::time::Instant::now();
                super::super::leave_for_test(host, &fed, to);
                println!("the heap left for {to:?} in {:.1} ms", since.elapsed().as_secs_f64() * 1e3);
                let again = fed.on_element(start as u64 + 4, 12).expect("the same buffer");
                assert!(!in_use() && fed.leaves_with().is_some() && [address(&fed.buffer), address(&again.0)] == before);
                grids.push(grid);
                number += 1;
                kept.push(send(host, number));
                assert!(host.quiet_for_test());
                assert_eq!(differs(host, &fed.buffer, 0, title_of(start, SIZE)), None, "the first byte that differs in {to:?}");
            }
            if next(40) == 0 {
                number += 1;
                kept.push(send(host, number));
            }
        }
        kept.push(send(host, number + 1));
        if moves {
            assert!(!in_use(), "the heap has left");
        }
        let c = COUNTS.each_ref().map(|c| c.load(Relaxed));
        println!("in place {} large, {} small; behind copies {}, by the arm {}", c[LARGE], c[SMALL], c[COPY], c[OFF]);
        assert!(c[LARGE] > 100 && c[SMALL] > 1000 && c[COPY] > 100 && c[OFF] > 1000, "{c:?}");
        let last = landing().signals.back().map(|s| s.1);
        while !last.is_none_or(crate::host::copies_ran) {
            std::thread::yield_now();
        }
        assert!(host.quiet_for_test());
        drop(kept);
        assert_eq!(differs(host, &fed.buffer, 0, title_of(start, SIZE)), None, "the first byte that differs");
        for (grid, offset, _) in &grids {
            assert_eq!(differs(host, grid, *offset, title_of(start + 4, 1 << 20)), None, "by the other grid");
        }
    }

    fn title_of(at: usize, len: usize) -> &'static [u8] {
        unsafe { std::slice::from_raw_parts(at as *const u8, len) }
    }

    fn differs(host: &crate::host::Host, buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, offset: u64, want: &[u8]) -> Option<usize> {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::core::Interface;
        let back = host.read_back_buffer(crate::hostmem::Pool::FedHeap, want.len() as u64).expect("a buffer to read");
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let queue: ID3D12CommandQueue =
                host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap();
            let alloc: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind).unwrap();
            let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &alloc, None).unwrap();
            list.CopyBufferRegion(&back, 0, buffer, offset, want.len() as u64);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).unwrap();
            let card = std::slice::from_raw_parts(at as *const u8, want.len());
            card.iter().zip(want).position(|(a, b)| a != b)
        }
    }
}
