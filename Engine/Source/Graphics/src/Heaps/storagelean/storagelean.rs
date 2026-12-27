use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub mod held;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_STORAGE_LEAN");
        tracing::info!(on, "streamed blocks loaded again pass through memory fewer times (LEILA_STORAGE_LEAN)");
        on
    });
    configured != crate::flip::on(crate::flip::STORAGE_LEAN)
}

fn streams() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub unsafe fn copy_past(from: &[u8], to: *mut u8) {
    #[cfg(target_arch = "x86_64")]
    if from.len() >= 256 && streams() {
        unsafe { past(from.as_ptr(), to, from.len()) };
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to, from.len()) };
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn past(from: *const u8, to: *mut u8, len: usize) {
    use std::arch::x86_64::{__m256i, _mm_sfence, _mm256_loadu_si256, _mm256_stream_si256};
    let head = to.align_offset(64).min(len);
    let lines = (len - head) / 64;
    let tail = head + lines * 64;
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, head);
        for i in 0..lines {
            let at = head + i * 64;
            let a = _mm256_loadu_si256(from.add(at).cast::<__m256i>());
            let b = _mm256_loadu_si256(from.add(at + 32).cast::<__m256i>());
            _mm256_stream_si256(to.add(at).cast::<__m256i>(), a);
            _mm256_stream_si256(to.add(at + 32).cast::<__m256i>(), b);
        }
        _mm_sfence();
        std::ptr::copy_nonoverlapping(from.add(tail), to.add(tail), len - tail);
    }
}

pub(crate) const LEAST: usize = 256 << 10;
const REST: usize = 64 << 10;

#[derive(Default)]
struct Pages {
    chunks: BTreeMap<usize, Chunk>,
    filled: BTreeMap<(usize, bool), Vec<(usize, usize)>>,
}

struct Chunk {
    len: usize,
    gpu: bool,
    left: bool,
    open: Vec<(usize, usize)>,
    queue: Option<u64>,
    loads: u32,
}

fn joined(parts: &[(usize, usize)], more: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut all = [parts, more].concat();
    all.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(all.len());
    for (a, b) in all {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn bytes(parts: &[(usize, usize)]) -> usize {
    parts.iter().map(|(a, b)| b - a).sum()
}

impl Pages {
    fn at(&mut self, at: usize) -> Option<(usize, &mut Chunk)> {
        let (&start, chunk) = self.chunks.range_mut(..=at).next_back()?;
        (at < start + chunk.len).then_some((start, chunk))
    }

    fn queued(&mut self, queue: u64, at: usize, len: usize) {
        let end = at.saturating_add(len);
        let Some((_, chunk)) = self.at(at) else { return };
        chunk.queue = Some(queue);
        let mut open = Vec::with_capacity(chunk.open.len() + 1);
        for &(a, b) in &chunk.open {
            for part in [(a, b.min(at)), (a.max(end), b)] {
                if part.0 < part.1 {
                    open.push(part);
                }
            }
        }
        chunk.open = open;
    }

    fn submitted(&mut self, queue: u64) -> usize {
        let mut missed = 0;
        for (&start, chunk) in self.chunks.iter_mut().filter(|(_, c)| c.queue == Some(queue)) {
            chunk.queue = None;
            chunk.loads += 1;
            if chunk.loads > 1 {
                continue;
            }
            let size = (chunk.len, chunk.gpu);
            let open: Vec<_> = chunk.open.iter().map(|&(a, b)| (a - start, b - start)).collect();
            let known = self.filled.get(&size).map_or(&[][..], |parts| parts);
            let all = joined(known, &open);
            if chunk.left {
                missed += bytes(&all) - bytes(known);
            }
            if bytes(&all) <= REST {
                self.filled.insert(size, all);
            } else {
                self.filled.remove(&size);
            }
        }
        missed
    }

    fn gone(&mut self, at: usize) {
        if let Some(chunk) = self.chunks.remove(&at)
            && chunk.left
            && chunk.open == [(at, at + chunk.len)]
        {
            self.filled.remove(&(chunk.len, chunk.gpu));
        }
    }
}

static PAGES: Mutex<Option<Pages>> = Mutex::new(None);
static KNOWN: AtomicBool = AtomicBool::new(false);

fn pages<T>(f: impl FnOnce(&mut Pages) -> T) -> T {
    let mut g = PAGES.lock().unwrap_or_else(|e| e.into_inner());
    let pages = g.get_or_insert_with(Pages::default);
    let done = f(pages);
    KNOWN.store(!pages.chunks.is_empty(), Relaxed);
    done
}

pub(crate) fn leaves(len: usize, gpu: bool) -> Option<Vec<(usize, usize)>> {
    if len < LEAST || !on() {
        return None;
    }
    pages(|p| p.filled.get(&(len, gpu)).cloned())
}

pub(crate) fn handed(at: usize, len: usize, gpu: bool, left: bool) {
    if len >= LEAST && (left || on()) {
        pages(|p| {
            p.chunks.insert(at, Chunk { len, gpu, left, open: vec![(at, at + len)], queue: None, loads: 0 });
        });
    }
}

pub(crate) fn gone(at: usize, len: usize, gpu: bool) {
    if len >= LEAST {
        held::left(at, len, gpu);
    }
    if KNOWN.load(Relaxed) {
        pages(|p| p.gone(at));
    }
}

pub fn queued(queue: u64, at: usize, len: usize) {
    if KNOWN.load(Relaxed) {
        pages(|p| p.queued(queue, at, len));
    }
}

pub fn submitted(queue: u64) {
    if KNOWN.load(Relaxed) {
        MISSED.fetch_add(pages(|p| p.submitted(queue)) as u64, Relaxed);
    }
}

static MISSED: AtomicU64 = AtomicU64::new(0);

pub fn short(at: usize, len: usize) {
    if KNOWN.load(Relaxed) && len != 0 && pages(|p| p.at(at).is_some_and(|(_, c)| c.left && c.loads == 1)) {
        crate::kernel_write_begins(at, len);
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, len) };
        crate::kernel_wrote(at, len);
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Spared {
    Pieces = 0,
    Zeroed,
    OnCard,
}

static SPARED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static EVER: AtomicBool = AtomicBool::new(false);

pub fn spared(what: Spared, bytes: usize) {
    SPARED[what as usize].fetch_add(bytes as u64, Relaxed);
    if !EVER.load(Relaxed) {
        EVER.store(true, Relaxed);
    }
}

pub(crate) fn idle() -> Option<&'static str> {
    (!EVER.load(Relaxed)).then_some("no streamed block was loaded again within seconds")
}

pub(crate) fn tick() {
    static LAST: Mutex<Option<(Instant, Instant)>> = Mutex::new(None);
    if !EVER.load(Relaxed) {
        return;
    }
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = Instant::now();
    let (looked, said) = last.get_or_insert((now, now));
    if now.duration_since(*looked) < Duration::from_secs(1) {
        return;
    }
    *looked = now;
    crate::pieces::look();
    if now.duration_since(*said) >= Duration::from_secs(60) {
        *said = now;
        held::say();
        let mb: [f64; 3] = std::array::from_fn(|i| SPARED[i].swap(0, Relaxed) as f64 / 1e6);
        if mb.iter().any(|&mb| mb > 0.0) {
            tracing::info!(
                "streamed blocks loaded again (LEILA_STORAGE_LEAN), MB in a minute: decoded in small pieces {:.0}; pages \
                 not zeroed {:.0}; buffers whose bytes the card had {:.0}; KB nobody wrote that were not zero {:.0}",
                mb[0],
                mb[1],
                mb[2],
                MISSED.swap(0, Relaxed) as f64 / 1e3
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: usize = 1 << 20;

    #[test]
    fn a_copy_past_the_caches_has_the_same_bytes_and_touches_nothing_else() {
        let from: Vec<u8> = (0..9000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        for len in [0, 1, 63, 64, 255, 256, 257, 320, 1000, 4096, 8191] {
            for (a, b) in [(0, 0), (1, 0), (0, 1), (13, 37), (31, 63)] {
                let mut to = vec![0xa5u8; len + 200];
                unsafe { copy_past(&from[a..a + len], to.as_mut_ptr().add(b)) };
                assert_eq!(to[b..b + len], from[a..a + len], "{len} {a} {b}");
                assert!(to[..b].iter().chain(&to[b + len..]).all(|&x| x == 0xa5));
            }
        }
    }

    fn chunk(len: usize, left: bool, at: usize) -> Chunk {
        Chunk { len, gpu: true, left, open: vec![(at, at + len)], queue: None, loads: 0 }
    }

    #[test]
    fn a_size_is_left_only_after_reads_filled_it_and_what_they_left_out_is_known() {
        let mut p = Pages::default();
        p.chunks.insert(16 * M, chunk(M, false, 16 * M));
        p.queued(7, 16 * M, M - 5000);
        assert_eq!(p.submitted(8), 0, "another queue's submission");
        assert!(p.filled.is_empty());
        assert_eq!(p.submitted(7), 0, "zeroed at the hand-out");
        assert_eq!(p.filled.get(&(M, true)), Some(&vec![(M - 5000, M)]));
        assert!(!p.filled.contains_key(&(M, false)));
        p.gone(16 * M);
        for missed in [4096, 0] {
            p.chunks.insert(32 * M, chunk(M, true, 32 * M));
            p.queued(7, 32 * M, 8192);
            p.queued(7, 32 * M + 12288, M - 12288 - 100);
            assert_eq!(p.submitted(7), missed);
            assert_eq!(p.filled[&(M, true)], [(8192, 12288), (M - 5000, M)]);
            p.queued(7, 32 * M, 10);
            assert_eq!(p.submitted(7), 0);
            assert!(p.at(33 * M).is_none() && p.at(33 * M - 1).is_some());
            p.gone(32 * M);
        }
    }

    #[test]
    fn a_size_storage_does_not_fill_is_zeroed_again() {
        let mut p = Pages::default();
        p.filled.insert((M, true), Vec::new());
        p.chunks.insert(M, chunk(M, true, M));
        p.queued(1, M, M / 2);
        assert_eq!(p.submitted(1), M / 2);
        assert!(p.filled.is_empty());
        p.filled.insert((M, true), Vec::new());
        p.chunks.insert(4 * M, chunk(M, true, 4 * M));
        p.gone(4 * M);
        assert!(p.filled.is_empty(), "nobody read into it");
    }

    #[test]
    fn parts_are_joined() {
        assert_eq!(joined(&[(5, 9), (20, 30)], &[(0, 5), (8, 12), (25, 26)]), [(0, 12), (20, 30)]);
        assert_eq!(bytes(&joined(&[], &[(3, 4), (3, 4)])), 1);
    }
}
