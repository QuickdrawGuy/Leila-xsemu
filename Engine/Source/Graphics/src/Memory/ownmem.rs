use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub(crate) fn words_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LISTS_WORDS");
        if on {
            tracing::info!("lists written down: short words, given back once translated (LEILA_LISTS_WORDS=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::LISTS_WORDS)
}

pub(crate) fn state_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let configured = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_LISTS_STATE");
        if on {
            tracing::info!("draw states: a list works with the memory of its thread's last list (LEILA_LISTS_STATE=1)");
        }
        on
    });
    configured != crate::flip::on(crate::flip::LISTS_STATE)
}

pub(crate) const PACKED: u64 = 1 << 15;
pub(crate) const MOST_ARGS: usize = 8;

pub(crate) const fn wide<const N: usize>(args: [bool; N]) -> u32 {
    assert!(N <= MOST_ARGS);
    let (mut mask, mut i) = (0, 0);
    while i < N {
        if args[i] {
            mask |= 1 << i;
        }
        i += 1;
    }
    mask
}

#[inline]
pub(crate) fn pack(words: &mut Vec<u64>, op: u64, args: &[u64], wide: u32) {
    let mut out = [0u64; MOST_ARGS];
    let (mut n, mut lane, mut first) = (0, 0, 0);
    for (i, &a) in args.iter().enumerate() {
        if wide >> i & 1 != 0 {
            out[n] = a;
            n += 1;
        }
    }
    for (i, &a) in args.iter().enumerate() {
        if wide >> i & 1 != 0 {
            continue;
        }
        let a = a & 0xffff_ffff;
        if lane == 0 {
            first = a;
        } else if lane % 2 == 1 {
            out[n] = a;
            n += 1;
        } else {
            out[n - 1] |= a << 32;
        }
        lane += 1;
    }
    words.push(op | PACKED | (n as u64) << 16 | first << 32);
    words.extend_from_slice(&out[..n]);
}

#[inline]
pub(crate) fn unpack<'a>(head: u64, w: &[u64], count: usize, wide: u32, full: &'a mut [u64; MOST_ARGS]) -> &'a [u64] {
    let (mut n, mut lane) = (0, 0);
    let halves = wide.count_ones() as usize;
    for (i, to) in full.iter_mut().enumerate().take(count) {
        *to = if wide >> i & 1 != 0 {
            n += 1;
            w[n - 1]
        } else {
            lane += 1;
            match lane {
                1 => head >> 32,
                _ => w[halves + (lane - 2) / 2] >> (32 * (lane % 2)) & 0xffff_ffff,
            }
        };
    }
    &full[..count]
}

const CHUNKS: usize = 0;
const WORDS: usize = 1;
const WORDS_FULL: usize = 2;
const FRESH: usize = 3;
const EARLY: usize = 4;
const CLOSED: usize = 5;
const BLOCKS: usize = 6;
const BLOCK_BYTES: usize = 7;
const N: usize = 8;
static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, Relaxed);
}

static DID: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

struct Touched {
    frame: u64,
    now: crate::host::FastMap<usize, u64>,
    sums: [u64; 3],
}

impl Touched {
    fn note(&mut self, frame: u64, at: usize, bytes: u64) {
        if frame != self.frame {
            self.turn();
            self.frame = frame;
        }
        let used = self.now.entry(at).or_insert(0);
        *used = (*used).max(bytes);
    }

    fn turn(&mut self) {
        for (at, bytes) in self.now.drain() {
            let pages = (at as u64 + bytes).div_ceil(4096) - at as u64 / 4096;
            for (sum, n) in self.sums.iter_mut().zip([1, bytes, pages]) {
                *sum += n;
            }
        }
    }

    fn take(&mut self) -> [u64; 3] {
        std::mem::take(&mut self.sums)
    }
}

static TOUCHED: [Mutex<Option<Touched>>; 2] = [const { Mutex::new(None) }; 2];

fn touched(which: usize, at: usize, bytes: u64) {
    TOUCHED[which]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| Touched { frame: 0, now: Default::default(), sums: [0; 3] })
        .note(crate::queue::presented(), at, bytes);
}

#[inline]
pub(crate) fn handed(words: &[u64], saved: usize) {
    if crate::feed::clock_log() {
        add(CHUNKS, 1);
        add(WORDS, words.len() as u64 * 8);
        add(WORDS_FULL, (words.len() + saved) as u64 * 8);
        if crate::feed::clock_log_all() {
            touched(0, words.as_ptr() as usize, words.len() as u64 * 8);
        }
    }
}

pub(crate) fn fresh() {
    add(FRESH, 1);
}

pub(crate) fn early() {
    add(EARLY, 1);
    DID[0].store(1, Relaxed);
}

#[inline]
pub(crate) fn closed(what: impl FnOnce() -> Option<(usize, u64)>) {
    if crate::feed::clock_log() {
        add(CLOSED, 1);
        if crate::feed::clock_log_all()
            && let Some((at, bytes)) = what()
        {
            touched(1, at, bytes);
        }
    }
}

pub(crate) fn borrowed() {
    DID[1].store(1, Relaxed);
}

static PASSED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn passed() {
    PASSED.fetch_add(1, Relaxed);
    DID[2].store(1, Relaxed);
}

pub(crate) fn block(bytes: usize) {
    if crate::feed::clock_log() {
        add(BLOCKS, 1);
        add(BLOCK_BYTES, bytes as u64);
    }
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    use crate::flip::{LISTS_STATE, LISTS_UNBOUND, LISTS_WORDS};
    let without = |bit: u64, did: usize| arm & bit != 0 && DID[did].load(Relaxed) == 0;
    if without(LISTS_WORDS, 0) {
        return Some("no list call was written down short (LEILA_DEFER_LISTS=1 is needed)");
    }
    if without(LISTS_STATE, 1) {
        return Some("no list was opened that could borrow a draw state's memory");
    }
    if without(LISTS_UNBOUND, 2) {
        return Some("no draw was passed over (LEILA_DEFER_LISTS=1 is needed)");
    }
    None
}

pub(crate) fn line(frames: f64) {
    let frames = frames.max(1.0);
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let [streams, states] = TOUCHED.each_ref().map(|t| {
        let sums = t.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map_or([0; 3], Touched::take);
        sums.map(|n| n as f64 / frames)
    });
    tracing::info!(
        "the lists' own memory, a frame: calls written down in {:.3} MB ({:.3} MB with a word an argument), written once and read \
         once, in {:.0} pieces on {:.0} different places, {:.3} MB and {:.0} pages; {:.0} pieces given back as \
         soon as they were translated, {:.1} made anew; {:.1} lists closed that worked in {:.1} different sets of a draw \
         state's memory, at most {:.3} MB; {:.1} blocks handed to the title, {:.3} MB made and zeroed; {:.0} draws \
         passed over (LEILA_LISTS_WORDS {}, LEILA_LISTS_STATE {} from now){}",
        c[WORDS] / 1e6,
        c[WORDS_FULL] / 1e6,
        c[CHUNKS],
        streams[0],
        streams[1] / 1e6,
        streams[2],
        c[EARLY],
        c[FRESH],
        c[CLOSED],
        states[0],
        states[1] / 1e6,
        c[BLOCKS],
        c[BLOCK_BYTES] / 1e6,
        PASSED.swap(0, Relaxed) as f64 / frames,
        if words_on() { "on" } else { "off" },
        if state_on() { "on" } else { "off" },
        if crate::feed::clock_log_all() { "" } else { "; places and sets are counted with LEILA_CARD_CLOCK_LOG=2 only" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packed_call_comes_back_as_it_was_written() {
        let values = [0xffff_fff0u64, 1, 0xdead_beef, 7, 0x8000_0000, 5, 0xffff_ffff, 9];
        for count in 1..=MOST_ARGS {
            for wide in 0..1u32 << count {
                let args: Vec<u64> = (0..count)
                    .map(|i| if wide >> i & 1 != 0 { values[i] | 0x1234_5678 << 32 } else { values[i] })
                    .collect();
                let mut words = vec![0xaa];
                pack(&mut words, 0x2b, &args, wide);
                let head = words[1];
                assert_eq!(head & 0xffff, 0x2b | PACKED);
                assert_eq!((head >> 16 & 0xffff) as usize, words.len() - 2);
                assert!(words.len() - 1 <= count + 1);
                let mut full = [!0; MOST_ARGS];
                assert_eq!(unpack(head, &words[2..], count, wide, &mut full), args, "{count} {wide:b}");
            }
        }
    }

    #[test]
    fn an_indexed_draw_takes_half_its_words() {
        let mut words = Vec::new();
        let args = [36, 1, 0, -4i32 as u64, 0];
        pack(&mut words, 1, &args, wide([false; 5]));
        assert_eq!(words.len(), 3);
        let mut full = [0; MOST_ARGS];
        let back = unpack(words[0], &words[1..], 5, 0, &mut full);
        assert_eq!((back[0], back[3] as i32), (36, -4));
        assert_eq!(wide([true, false, true]), 0b101);
    }

    #[test]
    fn a_place_counts_once_a_frame() {
        let mut t = Touched { frame: 0, now: Default::default(), sums: [0; 3] };
        t.note(1, 0x1000, 100);
        t.note(1, 0x1000, 4097);
        t.note(1, 0x5ff8, 16);
        assert_eq!(t.take(), [0; 3]);
        t.note(2, 0x1000, 8);
        assert_eq!(t.take(), [2, 4113, 4]);
        t.note(3, 0x1000, 8);
        assert_eq!(t.take(), [1, 8, 1]);
    }

    #[test]
    fn unset_changes_nothing() {
        assert!(!words_on() && !state_on());
        assert_eq!(flip_idle(0), None);
        handed(&[1, 2], 3);
        assert_eq!(COUNTS[CHUNKS].load(Relaxed), 0);
    }
}
