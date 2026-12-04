use std::sync::{Mutex, OnceLock};

const BLOCK: usize = 64 << 10;
const ARENA: usize = 4 << 20;

struct Arena {
    at: usize,
    ends: Vec<usize>,
}

impl Arena {
    fn take(&mut self, first: usize, blocks: usize, len: usize) {
        let end = first * BLOCK + len;
        self.ends[first..first + blocks].fill(end + 1);
    }

    fn block_at(&self, address: usize) -> Option<(usize, usize)> {
        let offset = address.checked_sub(self.at)?;
        let first = offset / BLOCK;
        let end = self.ends.get(first)?.checked_sub(1)?;
        if offset >= end {
            return None;
        }
        let start = first * BLOCK;
        Some((self.at + start, end - start))
    }
}

static ARENAS: Mutex<Vec<Arena>> = Mutex::new(Vec::new());

pub(crate) struct Upload(Kind);

enum Kind {
    Low(usize, usize),
    Heap(Vec<u8>),
}

fn low() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_UPLOAD_LOW").is_none_or(|v| v != "0"))
}

fn gap(ends: &[usize], n: usize) -> Option<usize> {
    let mut free = 0;
    for (i, &end) in ends.iter().enumerate() {
        free = if end == 0 { free + 1 } else { 0 };
        if free == n {
            return Some(i + 1 - n);
        }
    }
    None
}

const MEM_WRITE_WATCH: u32 = 0x20_0000;
const MEM_TOP_DOWN: u32 = 0x10_0000;

fn allocate_in_window(len: usize, kind: u32) -> Result<usize, u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use crate::memcalls::sys::{
        MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MemExtendedParameterAddressRequirements, PAGE_READWRITE, VirtualAlloc2,
    };
    const TOP: usize = (1usize << 37) - (64 << 10);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: (1usize << 32) as *mut _,
        HighestEndingAddress: (TOP - 1) as *mut _,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let at = unsafe { VirtualAlloc2(std::ptr::null_mut(), std::ptr::null(), len, kind, PAGE_READWRITE, &mut parameter, 1) }
        as usize;
    if at == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(at)
    }
}

static EARLY: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const EARLY_PIECE: usize = 64 << 20;

pub(crate) fn reserve_early() {
    use crate::memcalls::sys::MEM_RESERVE;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let builder = std::env::var_os("LEILA_BVH_BUILDER").is_some_and(|v| v == "1");
        let mb = std::env::var("LEILA_LOW_EARLY_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(if builder { 3200 } else { 0 });
        let mut early = EARLY.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..(mb << 20) / EARLY_PIECE {
            let Ok(at) = allocate_in_window(EARLY_PIECE, MEM_RESERVE | MEM_WRITE_WATCH) else {
                break;
            };
            early.push(at);
        }
        early.sort_unstable_by(|a, b| b.cmp(a));
        if mb > 0 {
            tracing::info!(mb, pieces = early.len(), "low memory reserved early (LEILA_LOW_EARLY_MB)");
        }
    });
}

fn from_early(len: usize) -> Option<usize> {
    use crate::memcalls::sys::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
    if len != EARLY_PIECE {
        return None;
    }
    commit_early_piece(&EARLY, |at| {
        (unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) } as usize) == at
    })
}

fn commit_early_piece(pieces: &Mutex<Vec<usize>>, commit: impl FnOnce(usize) -> bool) -> Option<usize> {
    let mut pieces = pieces.lock().unwrap_or_else(|e| e.into_inner());
    let &at = pieces.last()?;
    if commit(at) {
        return pieces.pop();
    }
    None
}

const POOL_PIECES: usize = 32;

static POOL: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

pub fn reserve_space() {
    use crate::memcalls::sys::MEM_RESERVE;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("LEILA_UPLOAD_SPACE").is_some_and(|v| v == "0") {
            return;
        }
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..POOL_PIECES {
            let Ok(at) = allocate_in_window(EARLY_PIECE, MEM_RESERVE | MEM_WRITE_WATCH | MEM_TOP_DOWN) else {
                break;
            };
            pool.push((at, 0));
        }
    });
}

fn from_pool(len: usize) -> Option<usize> {
    use crate::memcalls::sys::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
    static TOLD: std::sync::Once = std::sync::Once::new();
    let len = len.div_ceil(BLOCK).checked_mul(BLOCK)?;
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    TOLD.call_once(|| {
        let lowest = pool.iter().map(|p| p.0).min().unwrap_or(0);
        tracing::info!(
            pieces = pool.len(),
            lowest = format_args!("{lowest:#x}"),
            "address space for memory shaders read by address, reserved at the start"
        );
    });
    let (start, used) = pool.iter_mut().find(|(_, used)| EARLY_PIECE - *used >= len)?;
    let want = *start + *used;
    let at = unsafe { VirtualAlloc(want as *const _, len, MEM_COMMIT, PAGE_READWRITE) } as usize;
    (at == want).then(|| {
        *used += len;
        at
    })
}

fn search_after_backoff<T>(
    last_failure: &Mutex<u64>,
    now: impl Fn() -> u64,
    search: impl FnOnce() -> Option<T>,
) -> Option<T> {
    let mut last = last_failure.lock().unwrap_or_else(|e| e.into_inner());
    if *last != 0 && now().saturating_sub(*last) < 1000 {
        return None;
    }
    let result = search();
    if result.is_none() {
        *last = now();
    }
    result
}

pub(crate) fn reserve(len: usize) -> Option<usize> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE};
    static FAILED_AT_MS: Mutex<u64> = Mutex::new(0);
    static FAILURES: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    reserve_space();
    if let Some(at) = from_early(len).or_else(|| from_pool(len)) {
        return Some(at);
    }
    let now = || START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    search_after_backoff(&FAILED_AT_MS, now, || match allocate_in_window(len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH) {
        Ok(at) => Some(at),
        Err(error) => {
            let n = FAILURES.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    bytes = len,
                    error,
                    times = n,
                    "no room left below 2^37 for memory shaders read by address; none looked for again for a second"
                );
            }
            None
        }
    })
}

impl Upload {
    fn from_heap(len: usize) -> Option<Self> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        bytes.resize(len, 0);
        Some(Upload(Kind::Heap(bytes)))
    }

    pub(crate) fn new(len: usize) -> Option<Upload> {
        if !low() {
            return Self::from_heap(len);
        }
        let n = len.max(1).div_ceil(BLOCK);
        let mut arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
        let found = arenas.iter().enumerate().find_map(|(a, arena)| Some((a, gap(&arena.ends, n)?)));
        let (a, first) = match found {
            Some(place) => place,
            None => {
                let blocks = n.max(ARENA / BLOCK);
                let bytes = blocks.checked_mul(BLOCK)?;
                let Some(at) = reserve(bytes) else {
                    static TOLD: std::sync::Once = std::sync::Once::new();
                    TOLD.call_once(|| tracing::warn!(bytes = len, "an upload from the process heap instead: ray tracing may miss some of it"));
                    return Self::from_heap(len);
                };
                crate::shadow::register(at, at as u64, bytes as u64);
                tracing::info!(at = format_args!("{at:#x}"), bytes, "memory for lists' uploads, where shaders reach it by address");
                arenas.push(Arena { at, ends: vec![0; blocks] });
                (arenas.len() - 1, 0)
            }
        };
        let arena = &mut arenas[a];
        arena.take(first, n, len);
        let at = arena.at + first * BLOCK;
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, len) };
        Some(Upload(Kind::Low(at, len)))
    }

    pub(crate) fn start(&mut self) -> *mut u8 {
        match &mut self.0 {
            Kind::Low(at, _) => *at as *mut u8,
            Kind::Heap(block) => block.as_mut_ptr(),
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        let Kind::Low(at, len) = self.0 else { return };
        let mut arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(arena) = arenas.iter_mut().find(|a| (a.at..a.at + a.ends.len() * BLOCK).contains(&at)) {
            let first = (at - arena.at) / BLOCK;
            arena.ends[first..first + len.max(1).div_ceil(BLOCK)].fill(0);
        }
    }
}

pub(crate) fn block(address: usize) -> Option<(usize, usize)> {
    let arenas = ARENAS.lock().unwrap_or_else(|e| e.into_inner());
    arenas.iter().find_map(|arena| arena.block_at(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_starts_when_the_failed_search_finishes() {
        let last = Mutex::new(0);
        let clock = std::cell::Cell::new(1);
        assert_eq!(search_after_backoff::<usize>(&last, || clock.get(), || {
            clock.set(5001);
            None
        }), None);
        clock.set(6000);
        assert_eq!(search_after_backoff::<usize>(&last, || clock.get(), || panic!("still cooling down")), None);
        clock.set(6001);
        assert_eq!(search_after_backoff(&last, || clock.get(), || Some(42)), Some(42));
    }

    #[test]
    fn simultaneous_failed_searches_enter_the_kernel_only_once() {
        let last = Mutex::new(0);
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    assert_eq!(search_after_backoff::<usize>(&last, || 1, || {
                        attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        None
                    }), None);
                });
            }
        });
        assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn a_failed_commit_can_retry_the_same_reservation() {
        let pieces = Mutex::new(vec![0x10000, 0x20000]);
        assert_eq!(
            commit_early_piece(&pieces, |at| {
                assert_eq!(at, 0x20000);
                false
            }),
            None,
        );
        assert_eq!(commit_early_piece(&pieces, |at| at == 0x20000), Some(0x20000));
        assert_eq!(commit_early_piece(&pieces, |_| true), Some(0x10000));
    }

    #[test]
    fn an_unrepresentable_upload_returns_none() {
        assert!(Upload::new(usize::MAX).is_none());
    }

    #[test]
    fn an_unrepresentable_pool_size_returns_none() {
        assert!(from_pool(usize::MAX).is_none());
    }

    #[test]
    fn the_heap_fallback_allocates_zeroed_bytes_and_rejects_unrepresentable_capacity() {
        let upload = Upload::from_heap(100).unwrap();
        let Kind::Heap(bytes) = &upload.0 else {
            panic!("expected a heap upload");
        };
        assert_eq!(bytes.as_slice(), [0; 100]);
        assert!(Upload::from_heap(usize::MAX).is_none());
    }

    #[test]
    fn an_upload_scan_stops_before_the_next_allocation() {
        let at = 1 << 32;
        let mut arena = Arena { at, ends: vec![0; 4] };
        arena.take(0, 2, 2 * BLOCK);
        arena.take(2, 1, BLOCK);

        assert_eq!(arena.block_at(at + BLOCK + 8), Some((at + BLOCK, BLOCK)));
    }

    #[test]
    fn an_upload_scan_excludes_uninitialized_block_padding() {
        let at = 1 << 32;
        let mut arena = Arena { at, ends: vec![0; 2] };
        arena.take(0, 1, 24);

        assert_eq!(arena.block_at(at + 8), Some((at, 24)));
        assert_eq!(arena.block_at(at + 24), None);
    }

    #[test]
    fn blocks_lie_below_40_bits_and_are_used_again_zeroed() {
        let mut a = Upload::new(100).unwrap();
        let mut b = Upload::new(BLOCK + 1).unwrap();
        let (pa, pb) = (a.start(), b.start());
        assert!((pa as usize) >= 1 << 32 && (pb as usize) + 2 * BLOCK <= 1 << 40);
        assert!((pa as usize).is_multiple_of(BLOCK) && pa != pb);
        unsafe { pa.write_bytes(0xab, 100) };
        drop(a);
        let mut c = Upload::new(100).unwrap();
        assert!(unsafe { std::slice::from_raw_parts(c.start(), 100) }.iter().all(|&x| x == 0));
        let mut d = Upload::new(ARENA + 1).unwrap();
        unsafe { d.start().add(ARENA).write(1) };
        drop(b);
    }

    #[test]
    fn the_pool_is_reserved_in_the_window_and_handed_out_once() {
        reserve_space();
        assert!(!POOL.lock().unwrap().is_empty(), "the pool is reserved");
        let a = reserve(100).unwrap();
        let b = reserve(BLOCK).unwrap();
        let c = reserve(EARLY_PIECE + BLOCK).unwrap();
        for at in [a, b, c] {
            assert!(at >= 1 << 32 && at + BLOCK <= 1 << 37 && at.is_multiple_of(BLOCK));
        }
        assert!(a != b);
        unsafe {
            assert_eq!(*(a as *const u8), 0);
            (b as *mut u8).add(BLOCK - 1).write(7);
        }
    }

    #[test]
    fn a_gap_is_blocks_side_by_side() {
        assert_eq!(gap(&[1, 0, 1, 0, 0, 1], 1), Some(1));
        assert_eq!(gap(&[1, 0, 1, 0, 0, 1], 2), Some(3));
        assert_eq!(gap(&[1, 0, 1, 0, 0, 1], 3), None);
    }
}
