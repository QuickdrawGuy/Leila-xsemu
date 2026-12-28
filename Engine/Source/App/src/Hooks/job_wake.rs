use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::OnceLock;

use leila_gpu::flip;

const WAKES: usize = 0x04DA_4213;
const WAKES_BYTES: [u8; 5] = [0xE8, 0x28, 0x00, 0x00, 0x00];
const WAKE: usize = 0x04DA_4240;

const TITLES: u32 = 16;

#[repr(C)]
struct Pool {
    workers: usize,
    unread: [usize; 1],
    kind: u32,
    count: u32,
    last: i32,
    open: AtomicU32,
}

const _: () = assert!(std::mem::offset_of!(Pool, count) == 0x14);
const _: () = assert!(std::mem::offset_of!(Pool, open) == 0x1C);

#[repr(C)]
struct Worker {
    unread: [u64; 2],
    awake: AtomicU32,
    rest: [u32; 11],
}

const _: () = assert!(size_of::<Worker>() == 0x40);
const _: () = assert!(std::mem::offset_of!(Worker, awake) == 0x10);

type Wake = unsafe extern "system" fn(*const Pool, i32);

static WAKE_AT: AtomicUsize = AtomicUsize::new(0);
static WEIGHT: OnceLock<u32> = OnceLock::new();
static TALLY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn tallied() -> [u64; 2] {
    TALLY.each_ref().map(|n| n.load(Relaxed))
}

fn parse(text: &str) -> Result<Option<u32>, ()> {
    let text = text.trim().to_ascii_lowercase();
    if ["", "0", "off", "no", "false", "16"].contains(&text.as_str()) {
        return Ok(None);
    }
    match text.parse::<u32>() {
        Ok(weight) if weight < TITLES => Ok(Some(weight)),
        _ => Err(()),
    }
}

fn wanted(titles: i32, open: u32, weight: u32, count: u32) -> i32 {
    let open = if open > i32::MAX as u32 { 0 } else { open };
    titles.max(open.div_ceil(weight).min(count) as i32)
}

unsafe extern "system" fn wakes(pool: *const Pool, titles: i32) {
    let wake: Wake = unsafe { std::mem::transmute::<usize, Wake>(WAKE_AT.load(Relaxed)) };
    let mut n = titles;
    if let Some(&weight) = WEIGHT.get() {
        let pool = unsafe { &*pool };
        n = wanted(titles, pool.open.load(Relaxed), weight, pool.count);
        if n > titles && pool.workers != 0 {
            let workers = unsafe { std::slice::from_raw_parts(pool.workers as *const Worker, pool.count as usize) };
            let awake: i32 = workers.iter().map(|w| i32::from(w.awake.load(Relaxed) != 0)).sum();
            TALLY[1].fetch_add((n - titles.max(awake)).max(0) as u64, Relaxed);
        }
        TALLY[0].fetch_add(1, Relaxed);
    }
    unsafe { wake(pool, n) }
}

pub fn install(blake3_hex: &str, base: usize) {
    let text = std::env::var("LEILA_JOB_WAKE").unwrap_or_default();
    let weight = parse(&text).unwrap_or_else(|()| {
        tracing::warn!("LEILA_JOB_WAKE: {text:?} is no weight from 1 to 15, left off");
        None
    });
    let Some(weight) = weight else { return };
    if blake3_hex != crate::hooks::RETAIL_BUILD {
        tracing::warn!("LEILA_JOB_WAKE: not known for this build of the title, left off");
        return;
    }
    let _ = WEIGHT.set(weight);
    WAKE_AT.store(base + WAKE, Release);
    match unsafe { leila_loader::call_site(base + WAKES, &WAKES_BYTES, wakes as *const () as usize) } {
        Ok(()) => {
            let _ = flip::JOB_WAKES.set(tallied);
            tracing::info!(weight, "a job worker is woken for less waiting work (LEILA_JOB_WAKE)");
        }
        Err(e) => tracing::warn!("LEILA_JOB_WAKE: hook not placed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_names_the_function() {
        let away = i32::from_le_bytes(WAKES_BYTES[1..].try_into().unwrap());
        assert_eq!((WAKES_BYTES[0], (WAKES + 5).wrapping_add_signed(away as isize)), (0xE8, WAKE));
    }

    #[test]
    fn weights_are_read() {
        for off in ["", "0", "off", "16"] {
            assert_eq!(parse(off), Ok(None), "{off}");
        }
        assert_eq!((parse(" 8 "), parse("1"), parse("15")), (Ok(Some(8)), Ok(Some(1)), Ok(Some(15))));
        for wrong in ["17", "-1", "8x2", "half"] {
            assert_eq!(parse(wrong), Err(()), "{wrong}");
        }
    }

    #[test]
    fn never_fewer_than_the_title_and_never_past_the_pool() {
        assert_eq!(wanted(3, 48, 8, 8), 6);
        assert_eq!(wanted(1, 8, 8, 8), 1);
        assert_eq!(wanted(5, 1000, 8, 8), 8);
        assert_eq!(wanted(12, 190, 8, 8), 12);
        assert_eq!(wanted(2, 0, 8, 8), 2);
        assert_eq!(wanted(0, u32::MAX - 7, 8, 8), 0);
        for open in 0..400 {
            assert_eq!(wanted((open as i32 + 15) / 16, open, TITLES, 64), (open as i32 + 15) / 16);
        }
    }
}
