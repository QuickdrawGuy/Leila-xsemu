use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
};

thread_local! {
    static LEVEL: Cell<Option<i32>> = const { Cell::new(None) };
}

pub static CHANGES: AtomicU64 = AtomicU64::new(0);

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DSTORAGE_RANK");
        tracing::info!(on, "storage threads hold no lock at a low priority (LEILA_DSTORAGE_RANK)");
        on
    })
}

pub fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::STREAM_RANK)
}

fn go(level: i32) {
    if LEVEL.get() == Some(level) {
        return;
    }
    if unsafe { SetThreadPriority(GetCurrentThread(), level) } != 0 {
        LEVEL.set(Some(level));
        CHANGES.fetch_add(1, Relaxed);
    }
}

pub fn begin(below: i32) {
    go(if on() { below.max(THREAD_PRIORITY_HIGHEST) } else { below });
}

struct Back(i32);

impl Drop for Back {
    fn drop(&mut self) {
        go(self.0);
    }
}

pub fn low<T>(f: impl FnOnce() -> T) -> T {
    let _back = match LEVEL.get() {
        Some(level) if level > THREAD_PRIORITY_NORMAL && on() => {
            go(THREAD_PRIORITY_NORMAL);
            Some(Back(level))
        }
        _ => None,
    };
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::Threading::GetThreadPriority;

    fn level() -> i32 {
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }

    #[test]
    fn a_storage_thread_is_low_only_where_it_may_be() {
        crate::host::alone_in_process::alone(module_path!(), "a_storage_thread_is_low_only_where_it_may_be", &[("LEILA_DSTORAGE_RANK", "1")], || {
            let before = level();
            assert_eq!(low(level), before, "not a storage thread: left as it is");
            begin(-1);
            assert_eq!(level(), THREAD_PRIORITY_HIGHEST);
            assert_eq!(low(|| (level(), low(level), level())), (0, 0, 0));
            assert_eq!(level(), THREAD_PRIORITY_HIGHEST);
            let _ = std::panic::catch_unwind(|| low(|| panic!("in the middle")));
            assert_eq!(level(), THREAD_PRIORITY_HIGHEST, "back after a panic");
        });
    }

    #[test]
    fn off_changes_nothing() {
        crate::host::alone_in_process::alone(module_path!(), "off_changes_nothing", &[], || {
            begin(-1);
            assert_eq!((level(), low(level), level()), (-1, -1, -1));
            begin(-1);
            assert_eq!(CHANGES.load(Relaxed), 1, "asked of the system once");
        });
    }

    #[test]
    #[ignore = "takes every processor for some seconds"]
    fn how_long_a_lock_is_waited_for() {
        fn spin(us: u64) {
            let began = Instant::now();
            while began.elapsed() < Duration::from_micros(us) {
                std::hint::spin_loop();
            }
        }
        fn at<T: Send + 'static>(level: i32, f: impl FnOnce() -> T + Send + 'static) -> std::thread::JoinHandle<T> {
            std::thread::spawn(move || {
                unsafe { SetThreadPriority(GetCurrentThread(), level) };
                f()
            })
        }
        let cores = std::thread::available_parallelism().map_or(8, |n| n.get());
        for load in [60, 85, 100] {
            for (name, hold, work) in [("below, as before", -1, -1), ("ranked", 2, 0)] {
                let stop = Arc::new(AtomicBool::new(false));
                let lock = Arc::new(Mutex::new(()));
                let mut threads = Vec::new();
                for i in 0..cores {
                    let stop = stop.clone();
                    threads.push(at(2, move || {
                        let mut n = i as u64 * 7919;
                        while !stop.load(Relaxed) {
                            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                            let busy = 200 + (n >> 33) % 2800;
                            spin(busy);
                            if load < 100 {
                                std::thread::sleep(Duration::from_micros(busy * (100 - load) / load));
                            }
                        }
                    }));
                }
                for _ in 0..4 {
                    let (stop, lock) = (stop.clone(), lock.clone());
                    threads.push(at(hold, move || {
                        let go = |level| unsafe { SetThreadPriority(GetCurrentThread(), level) };
                        while !stop.load(Relaxed) {
                            go(work);
                            spin(300);
                            go(hold);
                            for _ in 0..6 {
                                let _held = lock.lock().unwrap();
                                spin(10);
                            }
                        }
                    }));
                }
                let waiter = {
                    let lock = lock.clone();
                    at(2, move || {
                        let (began, mut waits) = (Instant::now(), Vec::new());
                        while began.elapsed() < Duration::from_secs(6) {
                            let asked = Instant::now();
                            drop(lock.lock().unwrap());
                            waits.push(asked.elapsed().as_micros() as u64);
                            spin(50);
                        }
                        waits
                    })
                };
                let mut waits = waiter.join().unwrap();
                stop.store(true, Relaxed);
                for t in threads {
                    t.join().unwrap();
                }
                waits.sort_unstable();
                let over = |ms: u64| waits.iter().filter(|w| **w >= ms * 1000).count();
                println!(
                    "{load}% {name}: {} takes, 99.9% {} us, longest {:.1} ms; over 5 ms {}, over 20 ms {}, over 50 ms {}",
                    waits.len(),
                    waits[waits.len() * 999 / 1000],
                    *waits.last().unwrap() as f64 / 1e3,
                    over(5),
                    over(20),
                    over(50),
                );
            }
        }
    }
}
