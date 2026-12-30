use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const KEPT: usize = 256;

static NOTES: Mutex<VecDeque<(Instant, String)>> = Mutex::new(VecDeque::new());
static HITCHES: AtomicU64 = AtomicU64::new(0);

fn threshold() -> Option<Duration> {
    static AT: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let ms = std::env::var("LEILA_HITCH_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        (ms > 0).then(|| Duration::from_millis(ms))
    })
}

pub fn note(what: impl Into<String>, took: Option<Duration>) {
    if threshold().is_none() {
        return;
    }
    let mut text = what.into();
    if let Some(t) = took {
        text.push_str(&format!(" ({} ms)", t.as_millis()));
    }
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if notes.len() == KEPT {
        notes.pop_front();
    }
    notes.push_back((Instant::now(), text));
}

fn taken(notes: &mut VecDeque<(Instant, String)>, from: Instant, now: Instant) -> Vec<String> {
    let start = from.checked_sub(Duration::from_millis(5)).unwrap_or(from);
    let within: Vec<String> = notes
        .iter()
        .filter(|(t, _)| *t >= start && *t <= now)
        .map(|(t, w)| format!("+{} ms {w}", t.saturating_duration_since(from).as_millis()))
        .collect();
    notes.retain(|(t, _)| *t > now);
    within
}

#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Role {
    Update,
    Render,
    Submit,
}

const ROLES: [&str; 3] = ["update", "render", "submit"];

static THREADS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

static BEGAN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn stands(role: Role) {
    if threshold().is_some() {
        THREADS[role as usize].store(crate::stall::thread_id(), Relaxed);
        BEGAN[role as usize].store(clock_ms(Instant::now()), Relaxed);
    }
}

static STORAGE: OnceLock<fn() -> Option<(u32, u32)>> = OnceLock::new();

pub fn storage_with(state: fn() -> Option<(u32, u32)>) {
    let _ = STORAGE.set(state);
}

fn named(id: u32) -> String {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, GetThreadPriority, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if thread.is_null() {
            return format!("thread {id}");
        }
        let mut text = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
            let len = (0..256).take_while(|&i| *text.add(i) != 0).count();
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
        }
        let priority = GetThreadPriority(thread);
        CloseHandle(thread);
        if name.is_empty() {
            name = format!("thread {id}");
        }
        format!("{name}, priority {priority}")
    }
}

static STACK_OF: OnceLock<fn(u32) -> Vec<String>> = OnceLock::new();

pub fn look_with(look: fn(u32) -> Vec<String>) {
    let _ = STACK_OF.set(look);
}

fn looks_at_threads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_HITCH_LOOK"))
}

fn clock_ms(now: Instant) -> u64 {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    now.saturating_duration_since(*FIRST.get_or_init(Instant::now)).as_millis() as u64 + 1
}

static PRESENTED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Totals {
    pages: u32,
    read: u64,
    written: u64,
    ran: u64,
}

fn totals() -> Totals {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, out: *mut std::ffi::c_void, bytes: u32, used: *mut u32) -> i32;
    }
    const CLASS: u32 = 2;
    const PAGES_AT: usize = 80;
    #[repr(align(8))]
    struct Room([u8; 1024]);
    let mut room = Room([0; 1024]);
    let mut used = 0;
    let ok = unsafe { NtQuerySystemInformation(CLASS, room.0.as_mut_ptr().cast(), room.0.len() as u32, &mut used) } >= 0;
    let pages = if ok { u32::from_le_bytes(std::array::from_fn(|i| room.0[PAGES_AT + i])) } else { 0 };
    let io = unsafe {
        let mut io: IO_COUNTERS = std::mem::zeroed();
        GetProcessIoCounters(GetCurrentProcess(), &mut io);
        io
    };
    let ran = {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;
        let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [made, ended, kernel, user] = &mut times;
        unsafe { GetProcessTimes(GetCurrentProcess(), made, ended, kernel, user) };
        times[2..].iter().map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)).sum()
    };
    Totals { pages, read: io.ReadTransferCount, written: io.WriteTransferCount, ran }
}

#[derive(Default)]
struct Late {
    after: u64,
    before: Totals,
    before_at: u64,
    looks: u32,
    found: [Vec<(String, u32)>; 3],
    storage: (u32, u32),
}

static LATE: Mutex<Option<Late>> = Mutex::new(None);

const LOOK_MS: u64 = 15;
const LOOKS: u32 = 40;
const PLACES: usize = 6;

fn told(stack: &[String]) -> String {
    let mut places: Vec<&str> = Vec::new();
    for (i, place) in stack.iter().enumerate() {
        if places.len() < PLACES && (i == 0 || place.starts_with("title+")) {
            places.push(place);
        }
    }
    places.join(" < ")
}

fn look(late: &mut Late) {
    late.looks += 1;
    late.storage = STORAGE.get().and_then(|state| state()).unwrap_or_default();
    for (thread, found) in THREADS.iter().zip(&mut late.found) {
        let id = thread.load(Relaxed);
        if id == 0 {
            continue;
        }
        let mut text = crate::stall::waits_for(id).unwrap_or_default().to_owned();
        if let Some(stack_of) = STACK_OF.get()
            && looks_at_threads()
        {
            let place = told(&stack_of(id));
            if !text.is_empty() && !place.is_empty() {
                text.push_str(" at ");
            }
            text.push_str(&place);
        }
        if let Some(holder) = crate::stall::holder(id) {
            text.push_str(&format!(" (last taken by {})", named(holder)));
        }
        if text.is_empty() {
            continue;
        }
        match found.iter_mut().find(|f| f.0 == text) {
            Some(f) => f.1 += 1,
            None => found.push((text, 1)),
        }
    }
}

fn watch(at: Duration) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let late_ms = (at.as_millis() as u64 * 3 / 4).max(1);
        let _ = std::thread::Builder::new().name("leila-hitch".into()).spawn(move || {
            let (mut before, mut before_at) = (totals(), clock_ms(Instant::now()));
            loop {
                let after = PRESENTED.load(Relaxed);
                let now = clock_ms(Instant::now());
                let age = now.saturating_sub(after);
                if age < late_ms {
                    (before, before_at) = (totals(), now);
                    std::thread::sleep(Duration::from_millis((late_ms - age).max(5)));
                    continue;
                }
                let looks = {
                    let mut late = LATE.lock().unwrap_or_else(|e| e.into_inner());
                    if late.as_ref().is_none_or(|l| l.after != after) {
                        *late = Some(Late { after, before, before_at, ..Late::default() });
                    }
                    late.as_ref().map_or(0, |l| l.looks)
                };
                if looks < LOOKS {
                    let mut one = Late::default();
                    look(&mut one);
                    let mut late = LATE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(late) = late.as_mut().filter(|l| l.after == after) {
                        late.add(one);
                    }
                }
                std::thread::sleep(Duration::from_millis(if looks < LOOKS { LOOK_MS } else { 100 }));
            }
        });
    });
}

impl Late {
    fn add(&mut self, one: Late) {
        self.looks += one.looks;
        self.storage = (self.storage.0.max(one.storage.0), self.storage.1.max(one.storage.1));
        for (all, new) in self.found.iter_mut().zip(one.found) {
            for (text, n) in new {
                match all.iter_mut().find(|f| f.0 == text) {
                    Some(f) => f.1 += n,
                    None => all.push((text, n)),
                }
            }
        }
    }

    fn said(&self, now: Totals, at: u64, began: [u64; 3]) -> String {
        let mut parts = Vec::new();
        if began.iter().all(|&b| b != 0) {
            let [update, render, submit] = began.map(|b| at.saturating_sub(b));
            parts.push(format!(
                "before its end the title last began a game tick {update} ms, handed a frame on from its render thread \
                 {render} ms, began one on its submit thread {submit} ms"
            ));
        }
        for (role, found) in ROLES.iter().zip(&self.found) {
            if let Some((text, n)) = found.iter().max_by_key(|f| f.1) {
                parts.push(format!("the title's {role} thread in {n} of {} looks: {text}", self.looks));
            }
        }
        let mb = |bytes: u64| bytes as f64 / 1e6;
        let pages = now.pages.wrapping_sub(self.before.pages);
        parts.push(format!(
            "in the {} ms to its end the PC read {pages} pages ({:.1} MB) from its disks, for files and memory alike, the game read {:.1} MB of files \
             and wrote {:.1}",
            at.saturating_sub(self.before_at),
            mb(u64::from(pages) * 4096),
            mb(now.read.saturating_sub(self.before.read)),
            mb(now.written.saturating_sub(self.before.written)),
        ));
        let took = at.saturating_sub(self.before_at).max(1);
        parts.push(format!(
            "its threads kept {:.1} processors busy; at most {} batches of storage requests waited, the oldest {} ms",
            now.ran.saturating_sub(self.before.ran) as f64 / 1e4 / took as f64,
            self.storage.0,
            self.storage.1,
        ));
        parts.join("; ")
    }
}

fn card_past(used: u64, budget: u64) -> Option<String> {
    (budget != 0 && used > budget)
        .then(|| format!("the card's memory is {} MB past its budget of {} MB", (used - budget) >> 20, budget >> 20))
}

const SAID_EACH: u32 = 10;

#[derive(Default)]
struct Row {
    frames: u32,
    ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Say {
    Nothing,
    Frame,
    Since(u64),
    Over(u32, u64),
}

impl Row {
    fn next(&mut self, late: Option<u64>) -> Say {
        let Some(ms) = late else {
            let had = std::mem::take(self);
            return if had.frames > SAID_EACH { Say::Over(had.frames, had.ms) } else { Say::Nothing };
        };
        self.frames = self.frames.saturating_add(1);
        self.ms += ms;
        match self.frames {
            n if n <= SAID_EACH => Say::Frame,
            n if n == SAID_EACH + 1 => Say::Since(self.ms),
            _ => Say::Nothing,
        }
    }
}

static ROW: Mutex<Row> = Mutex::new(Row { frames: 0, ms: 0 });

pub(crate) fn presented(now: Instant, gap: Duration) {
    let Some(at) = threshold() else { return };
    let ms = clock_ms(now);
    let before = PRESENTED.swap(ms, Relaxed);
    watch(at);
    let late = gap >= at;
    if late {
        HITCHES.fetch_add(1, Relaxed);
    }
    match ROW.lock().unwrap_or_else(|e| e.into_inner()).next(late.then_some(gap.as_millis() as u64)) {
        Say::Frame => {}
        Say::Nothing => {
            if late {
                LATE.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            return;
        }
        Say::Since(ms) => tracing::warn!(
            "hitch: slow since {:.1} s: the last {} frames each took {} ms or more; no line for each from here on",
            ms as f64 / 1e3,
            SAID_EACH + 1,
            at.as_millis()
        ),
        Say::Over(frames, ms) => {
            tracing::warn!(
                "hitch: frames come in time again: {frames} in a row were late, {:.1} s in all, {} ms each on average",
                ms as f64 / 1e3,
                ms / u64::from(frames)
            );
            return;
        }
    }
    let around = {
        let late = LATE.lock().unwrap_or_else(|e| e.into_inner()).take();
        let began = BEGAN.each_ref().map(|b| b.load(Relaxed));
        let mut parts: Vec<String> = late.filter(|l| l.after == before).map(|l| l.said(totals(), ms, began)).into_iter().collect();
        parts.extend(crate::cardmem::figures().and_then(|f| card_past(f.used, f.system)));
        if parts.is_empty() { String::new() } else { format!("; around it: {}", parts.join("; ")) }
    };
    let since = now.checked_sub(gap).unwrap_or(now);
    let what = {
        let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        taken(&mut notes, since, now)
    };
    let n = HITCHES.load(Relaxed);
    let frame = crate::frame::current();
    if what.is_empty() {
        tracing::warn!(
            ms = gap.as_millis() as u64,
            frame,
            hitch = n,
            "hitch: no present for this long, and the layer noted nothing it did meanwhile (the title's own work, \
             the card, or loading){around}"
        );
    } else {
        tracing::warn!(
            ms = gap.as_millis() as u64,
            frame,
            hitch = n,
            "hitch: no present for this long; meanwhile: {}{around}",
            what.join("; ")
        );
    }
}

pub fn count() -> u64 {
    HITCHES.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::{Late, Row, Say, Totals, card_past, taken, told, totals};
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    #[test]
    fn notes_made_during_a_gap_are_named_and_older_or_later_ones_kept_as_they_should_be() {
        let base = Instant::now() + Duration::from_millis(100);
        let mut notes: VecDeque<(Instant, String)> = VecDeque::new();
        notes.push_back((base - Duration::from_millis(50), "before the gap".to_owned()));
        notes.push_back((base - Duration::from_millis(2), "just before (slack)".to_owned()));
        notes.push_back((base + Duration::from_millis(10), "inside the gap".to_owned()));
        notes.push_back((base + Duration::from_millis(300), "after the gap".to_owned()));
        let now = base + Duration::from_millis(100);
        let from = base;
        let named = taken(&mut notes, from, now);
        assert_eq!(named, ["+0 ms just before (slack)", "+10 ms inside the gap"]);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].1, "after the gap");
    }

    #[test]
    fn no_notes_gives_an_empty_list() {
        let now = Instant::now();
        let mut notes: VecDeque<(Instant, String)> = VecDeque::new();
        notes.push_back((now - Duration::from_secs(5), "old".to_owned()));
        assert!(taken(&mut notes, now, now).is_empty());
        assert!(notes.is_empty(), "an old note is forgotten once a present passes it");
    }

    #[test]
    fn a_late_frame_is_looked_at_until_it_is_presented() {
        let vars = [("LEILA_HITCH_MS", "40"), ("LEILA_HITCH_LOOK", "1")];
        crate::host::alone_in_process::alone(module_path!(), "a_late_frame_is_looked_at_until_it_is_presented", &vars, || {
            let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
            super::look_with(|_| vec!["title+0x28d0e54".to_owned()]);
            super::stands(super::Role::Submit);
            for _ in 0..10 {
                super::presented(Instant::now(), Duration::from_millis(5));
                sleep(5);
            }
            assert!(super::LATE.lock().unwrap().is_none(), "frames in time are not looked at");
            super::presented(Instant::now(), Duration::from_millis(5));
            sleep(150);
            {
                let late = super::LATE.lock().unwrap();
                let late = late.as_ref().expect("looked at");
                assert!(late.looks > 2 && late.after == super::PRESENTED.load(super::Relaxed));
                assert_eq!(late.found[2][0].0, "title+0x28d0e54");
            }
            super::presented(Instant::now(), Duration::from_millis(150));
            assert!(super::LATE.lock().unwrap().is_none(), "said with its frame");
            assert_eq!(super::count(), 1);
        });
    }

    #[test]
    fn a_long_row_of_late_frames_is_said_once_and_its_end() {
        let mut row = Row::default();
        let mut said = Vec::new();
        for i in 0..400u64 {
            let late = (i >= 5 && i != 8 && i < 309).then_some(240);
            match row.next(late) {
                Say::Nothing => {}
                say => said.push((i, say)),
            }
        }
        assert_eq!(said.iter().filter(|s| s.1 == Say::Frame).count(), 3 + 10);
        assert_eq!(said[13..], [(19, Say::Since(11 * 240)), (309, Say::Over(300, 300 * 240))]);
    }

    #[test]
    fn a_stack_is_told_by_its_innermost_place_and_the_titles_own() {
        let stack = ["ntdll.dll+0x1", "KERNELBASE.dll+0x2", "title+0x4b60", "leila.exe+0x3", "title+0x28d0ec1"];
        let stack: Vec<String> = stack.map(str::to_owned).into();
        assert_eq!(told(&stack), "ntdll.dll+0x1 < title+0x4b60 < title+0x28d0ec1");
        assert_eq!(told(&vec!["title+0x1".to_owned(); 20]).matches("title").count(), super::PLACES);
        assert_eq!(told(&[]), "");
    }

    #[test]
    fn looks_add_up_and_the_most_frequent_place_is_said() {
        let one = |text: &str| {
            let mut late = Late { looks: 1, ..Late::default() };
            late.found[0].push((text.to_owned(), 1));
            late
        };
        let mut late = Late { before: Totals { pages: u32::MAX, read: 1_000_000, written: 0, ran: 0 }, before_at: 40, ..Late::default() };
        late.storage = (2, 90);
        for text in ["a", "b", "b"] {
            late.add(one(text));
        }
        let now = Totals { pages: 9, read: 3_500_000, written: 500_000, ran: 5_000_000 };
        let said = late.said(now, 240, [100, 0, 200]);
        assert_eq!(
            said,
            "the title's update thread in 2 of 3 looks: b; in the 200 ms to its end the PC read 10 pages (0.0 MB) from \
             its disks, for files and memory alike, the game read 2.5 MB of files and wrote 0.5; its threads kept 2.5 processors busy; at most 2 batches \
             of storage requests waited, the oldest 90 ms"
        );
        let stages = late.said(now, 240, [100, 150, 200]);
        assert!(stages.starts_with(
            "before its end the title last began a game tick 140 ms, handed a frame on from its render thread 90 ms, began \
             one on its submit thread 40 ms; "
        ));
    }

    #[test]
    fn the_cards_memory_is_said_only_past_its_budget() {
        assert_eq!(card_past(5 << 20, 7 << 20), None);
        assert_eq!(card_past(5 << 20, 0), None);
        assert_eq!(card_past(9 << 20, 7 << 20).unwrap(), "the card's memory is 2 MB past its budget of 7 MB");
    }

    #[test]
    fn the_systems_totals_count_what_this_process_writes() {
        let path = std::env::temp_dir().join(format!("leila-totals-{}", std::process::id()));
        let before = totals();
        std::fs::write(&path, vec![1u8; 300_000]).unwrap();
        let after = totals();
        let _ = std::fs::remove_file(&path);
        assert!(after.written - before.written >= 300_000);
        assert!(before.pages != 0, "the system's page reads are read");
        let began = std::time::Instant::now();
        for _ in 0..1000 {
            totals();
        }
        println!("{:.1} us for the totals", began.elapsed().as_secs_f64() * 1e3);
    }
}
