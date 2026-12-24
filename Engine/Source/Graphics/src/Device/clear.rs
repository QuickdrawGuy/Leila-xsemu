use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessorNumber, GetCurrentThread, SetThreadAffinityMask, SetThreadIdealProcessor,
};

use crate::flip;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
}

#[derive(Clone, Copy, Debug)]
pub struct Home {
    mask: usize,
    ideal: u32,
}

impl Home {
    pub fn leave(thread: usize, mask: usize) -> Option<Self> {
        const ASK: u32 = usize::BITS;
        let (ideal, was) = unsafe {
            (SetThreadIdealProcessor(thread as HANDLE, ASK), SetThreadAffinityMask(thread as HANDLE, mask))
        };
        (was != 0).then_some(Self { mask: was, ideal })
    }

    pub fn back(self, thread: usize) -> bool {
        unsafe {
            let done = SetThreadAffinityMask(thread as HANDLE, self.mask) != 0;
            if done && self.ideal < usize::BITS {
                SetThreadIdealProcessor(thread as HANDLE, self.ideal);
            }
            done
        }
    }
}

struct Translator {
    thread: usize,
    home: Option<Home>,
}

static TRANSLATORS: Mutex<Vec<Translator>> = Mutex::new(Vec::new());
static SLOWER: AtomicUsize = AtomicUsize::new(0);
static RAN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn translator() {
    if !flip::switches(flip::CLEAR_LISTS_MOST) {
        return;
    }
    let mut own: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        let process = GetCurrentProcess();
        DuplicateHandle(process, GetCurrentThread(), process, &raw mut own, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok != 0 {
        let one = Translator { thread: own as usize, home: None };
        TRANSLATORS.lock().unwrap_or_else(|e| e.into_inner()).push(one);
    }
}

fn most(lists: usize, slower: usize) -> usize {
    slower.min(lists.saturating_sub(2))
}

pub fn translators(slower: usize) -> usize {
    SLOWER.store(slower, Relaxed);
    let mut all = TRANSLATORS.lock().unwrap_or_else(|e| e.into_inner());
    let kept = if flip::on(flip::CLEAR_LISTS_MOST) { most(all.len(), slower.count_ones() as usize) } else { 0 };
    for (i, t) in all.iter_mut().enumerate() {
        match t.home {
            None if i < kept => {
                t.home = Home::leave(t.thread, slower);
                flip::CLEARED[1].fetch_add(usize::from(t.home.is_some()), Relaxed);
            }
            Some(home) if i >= kept && home.back(t.thread) => t.home = None,
            _ => {}
        }
    }
    all.iter().filter(|t| t.home.is_some()).count()
}

pub fn ran() -> [u64; 3] {
    std::array::from_fn(|i| RAN[i].swap(0, Relaxed))
}

fn cycles() -> u64 {
    let mut cycles = 0;
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &raw mut cycles) };
    cycles
}

fn on_slower(slower: usize) -> bool {
    let cpu = unsafe { GetCurrentProcessorNumber() };
    1usize.checked_shl(cpu).is_some_and(|bit| slower & bit != 0)
}

#[inline]
pub(crate) fn timed<R>(counts: bool, work: impl FnOnce() -> R) -> R {
    let slower = if counts { SLOWER.load(Relaxed) } else { 0 };
    if slower == 0 {
        return work();
    }
    let (from, before) = (on_slower(slower), cycles());
    let done = work();
    let place = match (from, on_slower(slower)) {
        (false, false) => 0,
        (true, true) => 1,
        _ => 2,
    };
    RAN[place].fetch_add(cycles().saturating_sub(before), Relaxed);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_translators_stay_free() {
        assert_eq!([most(6, 4), most(8, 8), most(4, 4), most(2, 4), most(0, 4), most(6, 0)], [4, 6, 2, 0, 0, 0]);
    }

    #[test]
    fn without_an_arm_nothing_is_noted_or_counted() {
        translator();
        assert!(TRANSLATORS.lock().unwrap().is_empty());
        assert_eq!(timed(true, || 7), 7);
        assert_eq!(ran(), [0; 3]);
    }

    #[test]
    fn a_thread_comes_back_to_where_it_was() {
        std::thread::spawn(|| {
            let (me, ask) = unsafe { (GetCurrentThread(), || SetThreadIdealProcessor(GetCurrentThread(), 64)) };
            let all = unsafe { SetThreadAffinityMask(me, 1) };
            assert_ne!(all, 0);
            unsafe { SetThreadAffinityMask(me, all) };
            let ideal = ask();
            let home = Home::leave(me as usize, 1).unwrap();
            assert_eq!((home.mask, home.ideal), (all, ideal));
            assert!(home.back(me as usize));
            assert_eq!(unsafe { SetThreadAffinityMask(me, all) }, all);
            assert_eq!(ask(), ideal);
        })
        .join()
        .unwrap();
    }
}
