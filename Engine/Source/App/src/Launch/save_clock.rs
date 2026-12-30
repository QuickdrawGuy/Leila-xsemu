use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::title_guards::{Code, all_or_none, as_known, counted};

const ASKED: Code = (0x142_0EEB, &[0x8B, 0x05, 0x53, 0xE0, 0x79, 0x09]);
const ASKED_NEXT: Code = (0x142_0EF1, &[0x01, 0xE8, 0x85, 0xED, 0x0F, 0x44, 0xC5, 0x89, 0x46, 0x04]);
const LOOKED_AT: Code = (0x259_67E7, &[0x8B, 0x05, 0x57, 0x87, 0x62, 0x08]);
const LOOKED_AT_NEXT: Code = (0x259_67ED, &[0x3B, 0x46, 0x04, 0x76, 0x0C, 0x48, 0x89, 0xF1]);
const RUN_OUT: Code = (0x259_67F5, &[0xE8, 0x46, 0x31, 0x12, 0xFE]);
const DROP: usize = 0x6B_9940;
const FRAMES: usize = 0xABB_EF44;

const RATE: f64 = 30.0;

static BASE: AtomicUsize = AtomicUsize::new(0);
static RAN_OUT: AtomicU64 = AtomicU64::new(0);

struct Clock {
    count: u32,
    frame: Option<u32>,
    at: Duration,
    room: f64,
}

impl Clock {
    const fn new() -> Clock {
        Clock { count: 1, frame: None, at: Duration::ZERO, room: 0.0 }
    }

    fn read(&mut self, frame: u32, at: Duration) -> u32 {
        let frames = self.frame.map_or(0, |before| frame.checked_sub(before).unwrap_or(0));
        let passed = at.saturating_sub(self.at).as_secs_f64();
        self.room = (self.room + passed * RATE).min(f64::from(frames) + 1.0);
        let steps = frames.min(self.room as u32);
        self.room -= f64::from(steps);
        self.count = self.count.saturating_add(steps);
        (self.frame, self.at) = (Some(frame), at);
        self.count
    }
}

extern "system" fn now() -> u32 {
    static CLOCK: Mutex<Clock> = Mutex::new(Clock::new());
    static START: OnceLock<Instant> = OnceLock::new();
    let base = BASE.load(Ordering::Relaxed);
    let mut clock = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    let frame = unsafe { AtomicU32::from_ptr((base + FRAMES) as *mut u32) }.load(Ordering::Relaxed);
    clock.read(frame, START.get_or_init(Instant::now).elapsed())
}

extern "system" fn run_out(request: *mut u32) -> usize {
    if let Some(n) = counted(&RAN_OUT) {
        let request = unsafe { request.read() };
        tracing::warn!(count = n, "a request for a file ran out of time ({request:#x})");
    }
    unsafe { std::mem::transmute::<usize, extern "system" fn(*mut u32) -> usize>(BASE.load(Ordering::Relaxed) + DROP)(request) }
}

fn stub() -> Vec<u8> {
    let mut stub = vec![0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8];
    stub.extend((now as *const () as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);
    stub
}

unsafe fn put(base: usize) -> bool {
    if !unsafe { as_known("save clock", base, &[ASKED, ASKED_NEXT, LOOKED_AT, LOOKED_AT_NEXT, RUN_OUT]) } {
        return false;
    }
    BASE.store(base, Ordering::Relaxed);
    let places = [ASKED, LOOKED_AT, RUN_OUT];
    let done = unsafe {
        all_or_none(base, places, |i, at| match i {
            2 => leila_loader::call_site(at, places[i].1.try_into().expect("a call"), run_out as *const () as usize),
            _ => leila_loader::call_stub(at, places[i].1, &stub()),
        })
    };
    match &done {
        Ok(()) => tracing::info!("save clock: requests for files run out by time, 30 frames a second at most"),
        Err(e) => tracing::warn!("save clock: the title's frames stay ({e})"),
    }
    done.is_ok()
}

pub(crate) fn install(hash: &str, base: usize) {
    if hash == crate::hooks::RETAIL_BUILD && !leila_core::switch::off("LEILA_SAVE_CLOCK") {
        unsafe { put(base) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_guards::copied;

    fn after_ten_seconds(rate: u32, every: u32) -> u32 {
        let mut clock = Clock::new();
        let first = clock.read(500, Duration::ZERO);
        assert_eq!(first, 1);
        let mut last = first;
        for frame in (every..=rate * 10).step_by(every as usize) {
            let at = Duration::from_secs_f64(f64::from(frame) / f64::from(rate));
            let now = clock.read(500 + frame, at);
            assert!(now >= last && f64::from(now - first) <= at.as_secs_f64() * RATE + 1.0);
            last = now;
        }
        last - first
    }

    #[test]
    fn thirty_a_second_at_most_and_one_for_each_frame_below() {
        assert_eq!(after_ten_seconds(20, 1), 200);
        assert_eq!(after_ten_seconds(20, 4), 200);
        for (rate, every) in [(30, 1), (60, 1), (144, 1), (300, 1), (60, 7), (300, 50)] {
            let count = after_ten_seconds(rate, every);
            let most = (rate * 10 / every * every) * 30 / rate;
            assert!((most - 1..=most).contains(&count), "{rate} {every}: {count} of {most}");
        }
    }

    #[test]
    fn uneven_frames_and_pauses_count_as_they_should() {
        let mut clock = Clock::new();
        clock.read(0, Duration::ZERO);
        let mut ms = 0;
        for frame in 1..=300 {
            ms += if frame % 2 == 0 { 20 } else { 46 };
            clock.read(frame, Duration::from_millis(ms));
        }
        assert!(clock.count >= 290, "{}", clock.count);
        let was = clock.count;
        assert_eq!(clock.read(300, Duration::from_millis(ms + 60_000)), was);
        assert!(clock.read(310, Duration::from_millis(ms + 60_034)) <= was + 2);
        let was = clock.count;
        assert_eq!(clock.read(2, Duration::from_millis(ms + 61_000)), was);
        assert_eq!(clock.read(3, Duration::from_millis(ms + 62_000)), was + 1);
    }

    #[test]
    fn both_places_or_neither() {
        for (rva, code) in [ASKED, LOOKED_AT] {
            let to = i32::from_le_bytes(code[2..].try_into().unwrap());
            assert_eq!((rva + 6).wrapping_add_signed(to as isize), FRAMES);
        }
        let to = i32::from_le_bytes(RUN_OUT.1[1..].try_into().unwrap());
        assert_eq!((RUN_OUT.0 + 5).wrapping_add_signed(to as isize), DROP);
        copied::refuses_any_other_byte(&[ASKED, ASKED_NEXT, LOOKED_AT, LOOKED_AT_NEXT, RUN_OUT], put);
    }

    #[test]
    fn a_request_runs_out_by_our_count() {
        let mut code = vec![0x56, 0x55, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x89, 0xD5];
        code.extend(ASKED.1);
        code.extend(ASKED_NEXT.1);
        code.extend([0x48, 0x83, 0xC4, 0x28, 0x5D, 0x5E, 0xC3]);
        let base = copied::image(&[(0, code.leak()), (FRAMES, &[7, 0, 0, 0])]);
        BASE.store(base, Ordering::Relaxed);
        unsafe { leila_loader::call_stub(base + 11, ASKED.1, &stub()) }.unwrap();
        let ask: extern "system" fn(*mut [u32; 2], u32) = unsafe { std::mem::transmute(base) };
        let mut request = [0u32; 2];
        ask(&mut request, 600);
        assert!((601..700).contains(&request[1]), "{request:?}");
        ask(&mut request, 0);
        assert_eq!(request[1], 0);
    }
}
