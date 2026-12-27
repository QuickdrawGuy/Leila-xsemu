use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub(crate) const HEAP: usize = 0;
pub(crate) const EVENTS: usize = 9;
pub(crate) const QUEUE: usize = HEAP + EVENTS;
pub(crate) const CLASSES: usize = 4;
pub(crate) const IN_PLACE: usize = QUEUE + CLASSES;
pub(crate) const PAGES_SAME: usize = IN_PLACE + 1;
pub(crate) const PAGES_SEEN: usize = PAGES_SAME + 1;
pub(crate) const CUT: usize = PAGES_SEEN + 1;
pub(crate) const SENDS: usize = CUT + 1;
pub(crate) const RUNS: usize = SENDS + 1;
pub(crate) const SCRATCH_PC: usize = RUNS + 1;
pub(crate) const SCRATCH_CARD: usize = SCRATCH_PC + 1;
pub(crate) const TABLES: usize = SCRATCH_CARD + 1;
pub(crate) const TEXTURES: usize = TABLES + 1;
pub(crate) const PIECES: usize = TEXTURES + 1;
pub(crate) const RT_TABLES: usize = PIECES + 1;
pub(crate) const REFRESHED: usize = RT_TABLES + 1;
pub(crate) const BACK: usize = REFRESHED + 1;
pub(crate) const COMPARED: usize = BACK + 1;
pub(crate) const VIDEO_READ: usize = COMPARED + 1;
pub(crate) const VIDEO_DIRECT: usize = VIDEO_READ + 1;
pub(crate) const VIDEO_UP: usize = VIDEO_DIRECT + 1;
pub(crate) const VIDEO_BACKS: usize = VIDEO_UP + 1;
pub(crate) const VIDEO_AGAIN: usize = VIDEO_BACKS + 1;
pub(crate) const ARENA_NEW: usize = VIDEO_AGAIN + 1;
pub(crate) const ARENA_WARM: usize = ARENA_NEW + 1;
pub(crate) const STORAGE: usize = ARENA_WARM + 1;
pub(crate) const WINDOW: usize = STORAGE + crate::pager::STORAGES;
const N: usize = WINDOW + 1;

static BYTES: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

#[inline]
pub(crate) fn add(path: usize, n: u64) {
    if crate::feed::clock_log() {
        BYTES[path].fetch_add(n, Relaxed);
    }
}

#[inline]
pub(crate) fn add_scratch(on_card: bool, n: u64) {
    thread_local! {
        static HELD: [std::cell::Cell<u64>; 2] = const { [const { std::cell::Cell::new(0) }; 2] };
    }
    if !crate::feed::clock_log() {
        return;
    }
    HELD.with(|held| {
        let held = &held[usize::from(on_card)];
        let sum = held.get() + n;
        if sum < OFTEN {
            held.set(sum);
        } else {
            held.set(0);
            add(if on_card { SCRATCH_CARD } else { SCRATCH_PC }, sum);
        }
    });
}

const OFTEN: u64 = 64 << 10;

#[inline]
pub(crate) fn same_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_TRAFFIC_SAME") && crate::feed::clock_log())
}

pub(crate) type Print = [u64; 4];

const MULTIPLY: Print = [0x9e37_79b1_85eb_ca87, 0xc2b2_ae3d_27d4_eb4f, 0x1656_67b1_9e37_79f9, 0x27d4_eb2f_1656_67c5];

fn mix(print: &mut Print, bytes: &[u8]) {
    let mut step = |stripe: &[u8; 32]| {
        for (i, lane) in print.iter_mut().enumerate() {
            let mut word = [0u8; 8];
            word.copy_from_slice(&stripe[i * 8..i * 8 + 8]);
            *lane = (*lane ^ u64::from_le_bytes(word)).wrapping_mul(MULTIPLY[i]).rotate_left(29);
        }
    };
    let (stripes, rest) = bytes.as_chunks::<32>();
    stripes.iter().for_each(&mut step);
    if !rest.is_empty() {
        let mut last = [0u8; 32];
        last[..rest.len()].copy_from_slice(rest);
        step(&last);
    }
}

pub(crate) fn print(at: usize, len: usize) -> Option<Print> {
    let mut print = MULTIPLY;
    let mut part = [0u8; 4096];
    let mut done = 0;
    while done < len {
        let n = part.len().min(len - done);
        if !crate::safecopy::copy_known((at + done) as *const u8, part.as_mut_ptr(), n) {
            return None;
        }
        mix(&mut print, &part[..n]);
        done += n;
    }
    Some(print)
}

struct Seen {
    last: HashMap<(usize, usize), Print>,
    bytes: [[u64; 2]; KINDS],
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
const SEEN_MOST: usize = 1 << 18;

pub(crate) const TAKEN: usize = EVENTS;
pub(crate) const PLANES: usize = TAKEN + 1;
const KINDS: usize = PLANES + 1;

pub(crate) fn seen(kind: usize, at: usize, len: usize) {
    let Some(print) = print(at, len) else { return };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_with(|| Seen { last: HashMap::new(), bytes: [[0; 2]; KINDS] }).note(kind, at, len, print);
}

impl Seen {
    fn note(&mut self, kind: usize, at: usize, len: usize, print: Print) {
        if self.last.len() >= SEEN_MOST {
            self.last.clear();
        }
        let same = self.last.insert((at, len), print) == Some(print);
        self.bytes[kind][0] += len as u64;
        self.bytes[kind][1] += if same { len as u64 } else { 0 };
    }
}

const NAMES: [&str; KINDS] = [
    "cache write-backs",
    "the flip",
    "transient releases",
    "transient kicks",
    "retired transient pages",
    "material constants",
    "the record pool",
    "instance lists",
    "writes of ours",
    "taken buffers",
    "video planes",
];

fn faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    faults_since(LAST.swap(u64::from(c.PageFaultCount), Relaxed), c.PageFaultCount)
}

fn faults_since(last: u64, now: u32) -> u64 {
    if last == u64::MAX { 0 } else { u64::from(now.wrapping_sub(last as u32)) }
}

pub(crate) fn line(frames: f64) {
    let c = BYTES.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let mb = |i: usize| c[i] / 1e6;
    let events: Vec<String> =
        NAMES[..EVENTS].iter().enumerate().filter(|(i, _)| c[HEAP + i] > 0.0).map(|(i, name)| format!("{name} {:.2}", mb(HEAP + i))).collect();
    let fed: f64 = (HEAP..QUEUE).map(mb).sum();
    let queue: f64 = (QUEUE..IN_PLACE).map(mb).sum();
    tracing::info!(
        "traffic, processor, MB a frame: the fed heap's bytes read in title memory and written to upload memory {:.2} (announced: {}; {:.2} of \
         it left in title memory for the copy queue, {:.2} written into the card's memory), transient pages compared {:.2}, of it left out as the card holds it {:.2}; \
         buffer objects compared {:.2}; refreshes of copies {:.2}, copies back {:.2}; the lists' scratch memory {:.2} in the \
         PC's memory, {:.2} on the card; textures' upload memory {:.2}, pieces' {:.2}; ray tracing tables {:.3}",
        fed - mb(IN_PLACE) - mb(WINDOW),
        events.join(", "),
        mb(IN_PLACE),
        mb(WINDOW),
        mb(PAGES_SEEN),
        mb(PAGES_SAME),
        mb(COMPARED),
        mb(REFRESHED),
        mb(BACK),
        mb(SCRATCH_PC),
        mb(SCRATCH_CARD),
        mb(TEXTURES),
        mb(PIECES),
        mb(RT_TABLES),
    );
    tracing::info!(
        "traffic, card, MB a frame read from the PC's memory: by the copy queue {queue:.2} (the fed heap {:.2}, buffer \
         objects {:.2}, taken buffers {:.2}, pieces {:.2}) in {:.1} sends of {:.1} runs, {:.3} left out as written again in \
         the same send; view heap tables {:.3}; textures {:.2}; the lists' scratch memory {:.2} written there, read by \
         each draw that names it",
        mb(QUEUE),
        mb(QUEUE + 1),
        mb(QUEUE + 2),
        mb(QUEUE + 3),
        c[SENDS],
        c[RUNS],
        mb(CUT),
        mb(TABLES),
        mb(TEXTURES),
        mb(SCRATCH_PC),
    );
    crate::carduploads::line(frames);
    crate::shadow::compare_line(frames);
    let stored = |s: crate::pager::Storage| mb(STORAGE + s as usize);
    use crate::pager::Storage;
    tracing::info!(
        "traffic, streams, MB a frame: video planes read {:.2} ({:.2} of it detiled in place), written to upload memory \
         {:.2}, in {:.2} write-backs, {:.2} of them of the set written back last; the streaming arena's pages committed \
         new {:.2}, handed out warm and zeroed {:.2}; storage read from files {:.2}, of plain reads copied once more \
         {:.2}, copied from held results {:.2}, inflated for a second stage {:.2}, decoded into the destination {:.2}, \
         zeroed before it was overwritten {:.2}; page faults {:.0} a frame",
        mb(VIDEO_READ),
        mb(VIDEO_DIRECT),
        mb(VIDEO_UP),
        c[VIDEO_BACKS],
        c[VIDEO_AGAIN],
        mb(ARENA_NEW),
        mb(ARENA_WARM),
        stored(Storage::Read),
        stored(Storage::Copied),
        stored(Storage::Held),
        stored(Storage::Between),
        stored(Storage::Decoded),
        stored(Storage::Zeroed),
        faults() as f64 / frames,
    );
    if same_on()
        && let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        let of: Vec<String> = NAMES
            .iter()
            .zip(std::mem::take(&mut seen.bytes))
            .filter(|(_, [all, _])| *all > 0)
            .map(|(name, [all, same])| format!("{name} {:.2} of {:.2}", same as f64 / 1e6 / frames, all as f64 / 1e6 / frames))
            .collect();
        tracing::info!(
            "traffic (LEILA_TRAFFIC_SAME), MB a frame announced with the bytes the same range held at its last \
             announcement: {}",
            of.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_print_tells_any_one_changed_byte_and_the_length_of_the_parts_does_not_matter() {
        let mut bytes: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let was = print(bytes.as_ptr() as usize, bytes.len()).unwrap();
        let mut whole = MULTIPLY;
        mix(&mut whole, &bytes);
        assert_eq!(was, whole);
        for at in [0, 31, 32, 4095, 4096, 8191, 9_999] {
            bytes[at] ^= 1;
            assert_ne!(print(bytes.as_ptr() as usize, bytes.len()), Some(was), "{at}");
            bytes[at] ^= 1;
        }
        assert_eq!(print(bytes.as_ptr() as usize, bytes.len()), Some(was));
    }

    #[test]
    fn only_a_range_announced_with_the_same_bytes_counts_as_the_same() {
        let mut seen = Seen { last: HashMap::new(), bytes: [[0; 2]; KINDS] };
        seen.note(0, 0x1000, 64, [1; 4]);
        seen.note(0, 0x1000, 64, [1; 4]);
        seen.note(0, 0x1000, 32, [1; 4]);
        seen.note(TAKEN, 0x1000, 64, [2; 4]);
        seen.note(TAKEN, 0x1000, 64, [2; 4]);
        assert_eq!(seen.bytes[0], [160, 64]);
        assert_eq!(seen.bytes[TAKEN], [128, 64]);
        seen.note(PLANES, 0x2000, 32, [3; 4]);
        assert_eq!(seen.bytes[PLANES], [32, 0]);
    }

    #[test]
    fn the_first_count_of_faults_is_none_and_a_wrapped_one_goes_on() {
        assert_eq!(faults_since(u64::MAX, 500), 0);
        assert_eq!(faults_since(500, 700), 200);
        assert_eq!(faults_since(u64::from(u32::MAX), 9), 10);
    }

    #[test]
    fn unset_counts_nothing() {
        add(CUT, 5);
        assert_eq!(BYTES[CUT].load(Relaxed), 0);
        assert!(!same_on());
    }
}
