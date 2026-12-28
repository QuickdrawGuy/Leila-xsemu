use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
pub(crate) const LEAST: u64 = 1 << 20;
const NAMED: usize = 8;

type Chain = [usize; 10];

static IMAGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

pub fn title_at(base: usize, len: usize) {
    IMAGE[0].store(base, Relaxed);
    IMAGE[1].store(len, Relaxed);
}

fn in_title(frames: &[usize], base: usize, len: usize) -> Chain {
    let mut chain = Chain::default();
    for (slot, at) in chain.iter_mut().zip(frames.iter().filter_map(|f| f.checked_sub(base).filter(|&at| at < len))) {
        *slot = at;
    }
    chain
}

fn chain() -> Chain {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); 24];
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let frames = frames.map(|f| f as usize);
    in_title(&frames[..usize::from(n)], IMAGE[0].load(Relaxed), IMAGE[1].load(Relaxed))
}

fn chain_text(chain: &Chain) -> String {
    let named: Vec<_> = chain.iter().take_while(|&&f| f != 0).map(|f| format!("+{f:#x}")).collect();
    if named.is_empty() { "no function of the title's".to_owned() } else { named.join(" < ") }
}

#[derive(Default)]
struct Released {
    since: Option<Instant>,
    by: HashMap<(u64, Chain), u32>,
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSTORAGE_AGAIN"))
}

#[cold]
pub(crate) fn note(bytes: u64) {
    static RELEASED: Mutex<Option<Released>> = Mutex::new(None);
    let chain = chain();
    let line = {
        let mut released = RELEASED.lock().unwrap_or_else(|e| e.into_inner());
        released.get_or_insert_with(Released::default).add(bytes, chain, Instant::now())
    };
    if let Some(line) = line {
        tracing::info!("{line}");
    }
}

impl Released {
    fn add(&mut self, bytes: u64, chain: Chain, now: Instant) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        *self.by.entry((bytes, chain)).or_default() += 1;
        let took = now.saturating_duration_since(since);
        if took < EVERY {
            return None;
        }
        let mut by: Vec<_> = self.by.drain().collect();
        self.since = Some(now);
        by.sort_unstable_by_key(|&(key, times)| (std::cmp::Reverse(key.0 * u64::from(times)), key));
        let times: u32 = by.iter().map(|b| b.1).sum();
        let total: u64 = by.iter().map(|b| b.0.0 * u64::from(b.1)).sum();
        let most: Vec<String> = by
            .iter()
            .take(NAMED)
            .map(|((bytes, chain), times)| format!("{times} times {:.2} MB by {}", *bytes as f64 / 1e6, chain_text(chain)))
            .collect();
        Some(format!(
            "stream releases (LEILA_DSTORAGE_AGAIN), in {:.0} s: {times} of a megabyte or more, {:.1} MB; most: {}",
            took.as_secs_f64(),
            total as f64 / 1e6,
            most.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minute_names_the_releases_with_the_most_bytes_first() {
        let start = Instant::now();
        let mut released = Released::default();
        let chain = |f: usize| {
            let mut c = Chain::default();
            c[0] = f;
            c
        };
        for s in 0..10 {
            assert_eq!(released.add(13_000_000, chain(0x1234), start + Duration::from_secs(s)), None);
            assert_eq!(released.add(2_000_000, chain(0x99), start + Duration::from_secs(s)), None);
        }
        let line = released.add(1_500_000, chain(0x7), start + EVERY).unwrap();
        assert!(line.contains("21 of a megabyte or more, 151.5 MB"), "{line}");
        assert!(line.contains("most: 10 times 13.00 MB by +0x1234; 10 times 2.00 MB by +0x99; 1 times 1.50 MB by +0x7"), "{line}");
        assert_eq!(released.add(1_500_000, chain(0x7), start + EVERY * 2 - Duration::from_secs(1)), None);
        assert!(!on());
    }

    #[test]
    fn only_the_titles_frames_are_kept_as_offsets() {
        let chain = in_title(&[0x7ff0, 0x14_1000, 0x20_0000, 0x14_2000, 0x13_ffff], 0x14_0000, 0x1_0000);
        assert_eq!(chain_text(&chain), "+0x1000 < +0x2000");
        assert_eq!(chain_text(&Chain::default()), "no function of the title's");
    }
}
