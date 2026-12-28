use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const PAGE: usize = 4 << 10;
const MOST_PAGES: usize = 64;
const MOST: usize = 512;
const VAIN_MOST: u8 = 4;

pub type Key = (u64, u64, u32, u32);

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_STORAGE_HELD");
        tracing::info!(on, "streamed blocks still in the memory they are loaded into again are not decoded (LEILA_STORAGE_HELD)");
        on
    })
}

pub(crate) fn may() -> bool {
    configured() || crate::flip::switches_more(crate::flip::STORAGE_HELD)
}

pub fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::STORAGE_HELD) && super::on()
}

struct Held {
    key: Key,
    len: usize,
    asked: u64,
    kept: BTreeMap<usize, Box<[u8]>>,
}

#[derive(Default)]
struct Known {
    pages: Vec<usize>,
    vain: u8,
}

#[derive(Default)]
struct Table {
    held: BTreeMap<usize, Held>,
    known: HashMap<Key, Known>,
    places: BTreeMap<(usize, bool), usize>,
}

impl Table {
    fn drop_meeting(&mut self, at: usize, len: usize) {
        let end = at.saturating_add(len);
        let first = self.held.range(..at).next_back().filter(|(a, h)| *a + h.len > at).map(|(&a, _)| a);
        let gone: Vec<usize> = first.into_iter().chain(self.held.range(at..end).map(|(&a, _)| a)).collect();
        for a in gone {
            self.held.remove(&a);
        }
    }
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);
static ANY: AtomicBool = AtomicBool::new(false);

fn table<T>(f: impl FnOnce(&mut Table) -> T) -> T {
    let mut g = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let t = g.get_or_insert_with(Table::default);
    let done = f(t);
    ANY.store(!t.held.is_empty(), Relaxed);
    done
}

static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const FOUND: usize = 0;
const FOUND_BYTES: usize = 1;
const PUT_BACK: usize = 2;
const ELSEWHERE: usize = 3;
const WRITTEN: usize = 4;
const REFUSED: usize = 5;
const UNHASHED: usize = 6;
static EVER: AtomicBool = AtomicBool::new(false);

fn count(what: usize, n: usize) {
    COUNTS[what].fetch_add(n as u64, Relaxed);
}

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::STORAGE_HELD != 0 && !EVER.load(Relaxed))
        .then_some("no streamed block was still in the memory it was loaded into again (LEILA_STORAGE_LEAN=1 is needed)")
}

fn pages(runs: &[(usize, usize)]) -> impl Iterator<Item = usize> {
    runs.iter().flat_map(|&(a, b)| (a / PAGE..b.div_ceil(PAGE)).map(|p| p * PAGE))
}

fn part(page: usize, at: usize, len: usize) -> (usize, usize) {
    (page.max(at), (page + PAGE).min(at + len))
}

pub fn there(at: usize, len: usize, key: Key) -> bool {
    let Some(mut held) = table(|t| t.held.remove(&at).filter(|h| h.key == key && h.len == len)) else {
        count(ELSEWHERE, 1);
        table(|t| t.known.get_mut(&key).into_iter().for_each(|k| k.vain = k.vain.saturating_add(1)));
        return false;
    };
    let mut runs = Vec::new();
    let Some((asked, _)) = crate::watch::changed_since(at, at + len, held.asked, &mut runs) else {
        count(REFUSED, 1);
        return false;
    };
    let written: usize = runs.iter().map(|(a, b)| (b - a) / PAGE).sum();
    let known = written <= MOST_PAGES && pages(&runs).all(|page| held.kept.contains_key(&part(page, at, len).0));
    if !known {
        count(WRITTEN, 1);
        table(|t| {
            let known = t.known.entry(key).or_default();
            let base = at / PAGE * PAGE;
            if written <= MOST_PAGES {
                known.pages.extend(pages(&runs).map(|page| page - base));
                known.pages.sort_unstable();
                known.pages.dedup();
            }
            if written > MOST_PAGES || known.pages.len() > MOST_PAGES {
                known.vain = known.vain.saturating_add(1);
                known.pages.clear();
            }
        });
        return false;
    }
    for page in pages(&runs) {
        let (a, _) = part(page, at, len);
        let bytes = &held.kept[&a];
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, bytes.len()) };
        count(PUT_BACK, bytes.len());
    }
    held.asked = asked;
    table(|t| {
        t.held.insert(at, held);
        t.known.get_mut(&key).into_iter().for_each(|k| k.vain = 0);
    });
    count(FOUND, 1);
    count(FOUND_BYTES, len);
    EVER.store(true, Relaxed);
    true
}

pub fn decoded(at: usize, len: usize, key: Key) {
    let Some(known) = table(|t| {
        t.drop_meeting(at, len);
        if t.held.len() >= MOST || t.known.len() >= MOST {
            t.held.clear();
            t.known.clear();
        }
        let known = t.known.entry(key).or_default();
        (known.vain < VAIN_MOST).then(|| known.pages.clone())
    }) else {
        return;
    };
    let mut runs = Vec::new();
    let Some((asked, _)) = crate::watch::changed_since(at, at + len, 0, &mut runs) else { return };
    let base = at / PAGE * PAGE;
    let kept = known
        .into_iter()
        .map(|page| part(base + page, at, len))
        .filter(|(a, b)| a < b)
        .map(|(a, b)| (a, unsafe { std::slice::from_raw_parts(a as *const u8, b - a) }.into()))
        .collect();
    table(|t| t.held.insert(at, Held { key, len, asked, kept }));
}

pub(crate) fn emptied(at: usize, len: usize) {
    if may() {
        forget(at, len);
        crate::watch::emptied(at, len);
    }
}

pub fn forget(at: usize, len: usize) {
    if ANY.load(Relaxed) {
        table(|t| t.drop_meeting(at, len));
    }
}

pub(super) fn left(at: usize, len: usize, gpu: bool) {
    if may() && on() {
        table(|t| {
            if t.places.len() >= MOST {
                t.places.clear();
            }
            t.places.insert((len, gpu), at);
        });
    }
}

pub(crate) fn place(len: usize, gpu: bool) -> Option<usize> {
    if len < super::LEAST || !may() || !on() {
        return None;
    }
    table(|t| t.places.remove(&(len, gpu)))
}

pub(crate) fn clear() {
    *TABLE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    ANY.store(false, Relaxed);
}

pub(crate) const ASK_LEAST: usize = 64 << 10;

pub(crate) fn unwritten(at: usize, len: usize, since: u64) -> Option<(u64, bool)> {
    let mut runs = Vec::new();
    let (asked, _) = crate::watch::changed_since(at, at + len, since, &mut runs)?;
    let same = since != 0 && runs.is_empty();
    if same {
        count(UNHASHED, len);
    }
    Some((asked, same))
}

pub(super) fn say() {
    if !may() {
        return;
    }
    table(|t| t.known.values_mut().for_each(|k| k.vain = 0));
    let [found, bytes, back, elsewhere, written, refused, unhashed] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    tracing::info!(
        "streamed blocks loaded again (LEILA_STORAGE_HELD), in a minute: {found} of {:.0} MB were still in place, {:.2} MB of \
         their pages put back; decoded: {elsewhere} as another place or the first time there, {written} as too much was written, \
         {refused} with no answer; buffers known without a hash {:.0} MB",
        bytes as f64 / 1e6,
        back as f64 / 1e6,
        unhashed as f64 / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Watched(usize, usize);

    impl Watched {
        fn new(len: usize) -> Watched {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
            const MEM_WRITE_WATCH: u32 = 0x20_0000;
            let at = unsafe {
                VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            };
            assert!(!at.is_null());
            Watched(at as usize, len)
        }

        fn bytes(&self) -> &'static mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.0 as *mut u8, self.1) }
        }
    }

    impl Drop for Watched {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            forget(self.0, self.1);
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    fn load(m: &Watched, at: usize, block: &[u8], key: Key) -> bool {
        let to = m.0 + at;
        let found = there(to, block.len(), key);
        if !found {
            m.bytes()[at..at + block.len()].copy_from_slice(block);
            decoded(to, block.len(), key);
        }
        assert!(m.bytes()[at..at + block.len()] == *block);
        found
    }

    #[test]
    fn a_block_is_found_in_place_with_the_pages_the_title_writes_put_back() {
        crate::host::alone_in_process::alone(module_path!(), "a_block_is_found_in_place_with_the_pages_the_title_writes_put_back", &[("LEILA_STORAGE_HELD", "1")], || {
            let m = Watched::new(1 << 20);
            let block: Vec<u8> = (0..700_001u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
            let key = (901, 5, 6, 7);
            let at = 100;
            assert!(!load(&m, at, &block, key), "nothing was there");
            assert!(load(&m, at, &block, key), "nobody wrote");
            let touch = |m: &Watched| {
                for i in [0, 50, 150, 300_000, 700_050, 700_150] {
                    m.bytes()[i] ^= 0x5a;
                }
            };
            touch(&m);
            let beside = (m.bytes()[50], m.bytes()[700_150]);
            assert!(!load(&m, at, &block, key), "pages not known to be written before");
            for _ in 0..3 {
                touch(&m);
                assert!(load(&m, at, &block, key));
            }
            touch(&m);
            assert_eq!((m.bytes()[50], m.bytes()[700_150]), beside, "bytes outside are left alone");
            m.bytes()[400_000] ^= 1;
            assert!(!load(&m, at, &block, key));
            m.bytes()[400_000] ^= 1;
            touch(&m);
            assert!(load(&m, at, &block, key));
            assert!(!there(m.0 + at, block.len(), (901, 5, 6, 8)));
            assert!(!load(&m, at, &block, key));
            forget(m.0 + at + 700_000, 1);
            assert!(!load(&m, at, &block, key));
            forget(m.0 + at + 700_001, 1 << 10);
            assert!(load(&m, at, &block, key));
        });
    }

    #[test]
    fn a_block_written_over_is_decoded_and_left_alone_after_some_tries() {
        crate::host::alone_in_process::alone(module_path!(), "a_block_written_over_is_decoded_and_left_alone_after_some_tries", &[("LEILA_STORAGE_HELD", "1")], || {
            let m = Watched::new(1 << 20);
            let block = vec![3u8; 900_000];
            let key = (902, 0, 0, 0);
            for _ in 0..VAIN_MOST {
                assert!(!load(&m, 0, &block, key));
                m.bytes()[..800_000].fill(9);
            }
            assert!(!load(&m, 0, &block, key));
            assert!(!load(&m, 0, &block, key), "not noted any more");
            table(|t| t.known.remove(&key));
            assert!(!load(&m, 0, &block, key));
            assert!(load(&m, 0, &block, key));
        });
    }

    #[test]
    fn a_buffers_bytes_are_known_only_while_no_page_of_theirs_was_written() {
        crate::host::alone_in_process::alone(module_path!(), "a_buffers_bytes_are_known_only_while_no_page_of_theirs_was_written", &[("LEILA_STORAGE_HELD", "1")], || {
            let m = Watched::new(1 << 20);
            let (at, len) = (m.0 + 5000, 200_000);
            let (first, same) = unwritten(at, len, 0).unwrap();
            assert!(!same);
            let (_, same) = unwritten(at, len, first).unwrap();
            assert!(same);
            m.bytes()[9000] = 1;
            assert!(!unwritten(m.0, 1 << 20, first).unwrap().1);
            assert!(!unwritten(at, len, first).unwrap().1);
            let (now, _) = unwritten(at, len, 0).unwrap();
            crate::watch::emptied(at + 50_000, 1);
            assert!(!unwritten(at, len, now).unwrap().1, "pages that came new");
            let plain = vec![0u8; 100_000];
            assert!(unwritten(plain.as_ptr() as usize, plain.len(), 0).is_none());
        });
    }

    #[test]
    fn blocks_that_meet_a_range_are_forgotten() {
        let held = |len| Held { key: (0, 0, 0, 0), len, asked: 1, kept: BTreeMap::new() };
        let mut t = Table::default();
        for (at, len) in [(100, 50), (150, 50), (300, 100)] {
            t.held.insert(at, held(len));
        }
        t.drop_meeting(400, 10);
        t.drop_meeting(200, 100);
        assert_eq!(t.held.len(), 3);
        t.drop_meeting(149, 1);
        t.drop_meeting(399, 1);
        assert_eq!(t.held.keys().copied().collect::<Vec<_>>(), [150]);
        t.drop_meeting(0, 1000);
        assert!(t.held.is_empty());
    }
}
