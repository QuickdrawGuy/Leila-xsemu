use std::ffi::c_void;

use crate::memcalls::sys::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

use super::*;
use crate::object::{HRESULT, IUNKNOWN, S_OK, This, slot};

const WRITE_WATCH: u32 = 0x20_0000;

pub(super) static RELAY_FETCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const MB: u64 = 1 << 20;

const SRC: usize = 8 << 20;
const DST: usize = 4 << 20;
const BIG: usize = 32 << 20;
const COPY: usize = 16 << 10;
const BIG_COPY: usize = 256 << 10;
const COPIES: usize = 8;
const READ: u64 = 64 << 10;
const WINDOW: usize = 4 << 20;
const WINDOWS: usize = 8;
const READ_AT: usize = 0x28_0000;
const INNER_KEY: usize = 0x6d65_6d62_656e_6368;
const INNER_AT: usize = 1 << 20;
const INNER_LEN: usize = 1 << 20;
const GRAPHICS_LISTS: usize = 6;
const COMPUTE_LISTS: usize = 2;
const SPIKE_LISTS: usize = 64;
const SPIKE_COPIES: usize = 2000;
const SPIKE_BIG: usize = 8 << 20;

extern "system" fn title_alloc(size: usize, _attributes: u64) -> *mut c_void {
    unsafe {
        VirtualAlloc(
            std::ptr::null(),
            size,
            MEM_RESERVE | MEM_COMMIT | WRITE_WATCH,
            PAGE_READWRITE,
        )
    }
}

extern "system" fn title_free(at: *mut c_void, _attributes: u64) {
    unsafe { VirtualFree(at, 0, MEM_RELEASE) };
}

fn release(object: This) -> u32 {
    slot::<extern "system" fn(This) -> u32>(object, 0x10)(object)
}

struct Queue {
    this: This,
    newer: bool,
}

impl Queue {
    fn new(kind: u32) -> Queue {
        let desc: [u32; 4] = [kind, 0, 0, 1];
        let mut this = std::ptr::null();
        assert_eq!(
            crate::queue::create(std::ptr::null(), desc.as_ptr().cast(), &IUNKNOWN, &mut this),
            S_OK
        );
        Queue {
            this,
            newer: crate::device::newer(),
        }
    }

    fn execute(&self, lists: &[This]) {
        slot::<extern "system" fn(This, u32, *const This)>(self.this, 0x50)(
            self.this,
            lists.len() as u32,
            lists.as_ptr(),
        );
    }

    fn signal(&self, fence: This, value: u64) {
        let at = if self.newer { 0x80 } else { 0x70 };
        assert_eq!(
            slot::<extern "system" fn(This, This, u64) -> HRESULT>(self.this, at)(
                self.this, fence, value
            ),
            S_OK
        );
    }

    fn wait(&self, fence: This, value: u64) {
        let at = if self.newer { 0x88 } else { 0x78 };
        assert_eq!(
            slot::<extern "system" fn(This, This, u64) -> HRESULT>(self.this, at)(
                self.this, fence, value
            ),
            S_OK
        );
    }
}

struct List {
    this: This,
    allocator: This,
    open: bool,
}

impl List {
    fn new(kind: u32) -> List {
        let null = std::ptr::null();
        let (mut allocator, mut this) = (null, null);
        assert_eq!(
            crate::list::create_allocator(null, kind, &IUNKNOWN, &mut allocator),
            S_OK
        );
        assert_eq!(
            crate::list::create_list(null, 0, kind, allocator, null, &IUNKNOWN, &mut this),
            S_OK
        );
        List {
            this,
            allocator,
            open: true,
        }
    }

    fn begin(&mut self) {
        if !self.open {
            let reset = slot::<extern "system" fn(This, This, This) -> HRESULT>(self.this, 0x50);
            assert_eq!(reset(self.this, self.allocator, std::ptr::null()), S_OK);
            self.open = true;
        }
    }

    fn copy(&self, dst: This, dst_offset: usize, src: This, src_offset: usize, len: usize) {
        let copy = slot::<extern "system" fn(This, This, u64, This, u64, u64)>(self.this, 0x78);
        copy(
            self.this,
            dst,
            dst_offset as u64,
            src,
            src_offset as u64,
            len as u64,
        );
    }

    fn draw_reads(&self, address: usize) {
        crate::list::with_state(self.this, |list, _| {
            let shadow =
                crate::shadow::find(address as u64, 1).expect("a host copy of title memory");
            shadow.refresh(list, address as u64, READ.min(shadow.left(address as u64)));
        });
    }

    fn end(&mut self) {
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(self.this, 0x48)(self.this),
            S_OK
        );
        self.open = false;
    }
}

impl Drop for List {
    fn drop(&mut self) {
        release(self.this);
        release(self.allocator);
    }
}

struct Rig {
    graphics: Queue,
    compute: Queue,
    fence: This,
    drawn: Vec<List>,
    computed: Vec<List>,
    src: (This, usize),
    dst: (This, usize),
    big: (This, usize),
    heap: usize,
    frame: u64,
}

impl Rig {
    fn new() -> Option<Rig> {
        host()?;
        crate::resource::use_allocator(title_alloc, title_free);
        let mut fence = std::ptr::null();
        assert_eq!(
            crate::fence::create(
                std::ptr::null(),
                0,
                0,
                &crate::fence::FENCE_IIDS[0],
                &mut fence
            ),
            S_OK
        );
        let buffer = |size: usize| {
            let resource = crate::resource::test_buffer(size as u64);
            let (at, len) = crate::resource::buffer_bytes(resource).expect("a buffer");
            assert_eq!(len, size as u64);
            (resource, at as usize)
        };
        let (src, dst, big) = (buffer(SRC), buffer(DST), buffer(BIG));
        crate::shadow::find(dst.1 as u64, 1).expect("the destination's host copy");
        let carded = crate::shadow::find(big.1 as u64, 1)
            .expect("the big buffer's host copy")
            .carded();
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                WINDOWS * WINDOW + WINDOW,
                MEM_RESERVE | MEM_COMMIT | WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(base, 0);
        let heap = base.next_multiple_of(WINDOW);
        crate::shadow::register(INNER_KEY, (heap + INNER_AT) as u64, INNER_LEN as u64);
        crate::shadow::find((heap + INNER_AT) as u64, 1).expect("the placed buffer's host copy");
        println!(
            "memory bench: relay {}, flights (late) {}, the present settles {}, the big buffer's copy on the card {carded}",
            relay(),
            late(),
            !late_free_present()
        );
        Some(Rig {
            graphics: Queue::new(0),
            compute: Queue::new(2),
            fence,
            drawn: (0..GRAPHICS_LISTS).map(|_| List::new(0)).collect(),
            computed: (0..COMPUTE_LISTS).map(|_| List::new(2)).collect(),
            src,
            dst,
            big,
            heap,
            frame: 0,
        })
    }

    fn read_at(&self, w: usize) -> usize {
        self.heap + w * WINDOW + READ_AT + (self.frame as usize % 16) * READ as usize
    }

    fn title_writes(&self, windows: usize) {
        let f = self.frame as usize;
        unsafe {
            let src = self.src.1 as *mut u64;
            for k in 0..64 {
                src.add((f * 977 + k * 4111) % (SRC / 8))
                    .write_volatile((f << 16 | k) as u64);
            }
            for w in 0..windows {
                (self.read_at(w) as *mut u64)
                    .add(f % 512)
                    .write_volatile(f as u64);
            }
        }
    }

    fn frame(&mut self, windows: usize) {
        let f = self.frame as usize;
        self.title_writes(windows);
        let (src, dst, big) = (self.src.0, self.dst.0, self.big.0);
        let reads: Vec<usize> = (0..GRAPHICS_LISTS + COMPUTE_LISTS)
            .map(|i| self.read_at(i % windows))
            .collect();
        for (i, list) in self.drawn.iter_mut().enumerate() {
            list.begin();
            for k in 0..COPIES {
                let to = (f * 31 + i * COPIES + k) % (DST / COPY) * COPY;
                let from = (f * 17 + k * 7 + i) % (SRC / COPY) * COPY;
                list.copy(dst, to, src, from, COPY);
            }
            list.copy(
                big,
                (f * GRAPHICS_LISTS + i) % (BIG / BIG_COPY) * BIG_COPY,
                src,
                i * BIG_COPY,
                BIG_COPY,
            );
            list.draw_reads(reads[i]);
            list.draw_reads(self.dst.1 + (f + i) % (DST / COPY) * COPY);
            list.end();
        }
        let drawn: Vec<This> = self.drawn.iter().map(|l| l.this).collect();
        let half = GRAPHICS_LISTS / 2;
        self.graphics.execute(&drawn[..half]);
        self.graphics.execute(&drawn[half..]);
        let value = self.frame + 1;
        self.compute.wait(self.fence, value);
        for (j, list) in self.computed.iter_mut().enumerate() {
            list.begin();
            for k in 0..COPIES / 2 {
                let to = (f * 13 + j * COPIES + k + DST / COPY / 2) % (DST / COPY) * COPY;
                list.copy(dst, to, src, (f + k) % (SRC / COPY) * COPY, COPY);
            }
            list.draw_reads(reads[GRAPHICS_LISTS + j]);
            list.end();
        }
        let computed: Vec<This> = self.computed.iter().map(|l| l.this).collect();
        self.compute.execute(&computed);
        self.graphics.signal(self.fence, value);
        present();
        self.frame += 1;
    }

    fn spike(&mut self) {
        let value = self.frame + 1;
        let (src, dst, big) = (self.src.0, self.dst.0, self.big.0);
        let mut heavy = List::new(0);
        for k in 0..BIG / SPIKE_BIG {
            heavy.copy(big, k * SPIKE_BIG, src, 0, SPIKE_BIG);
        }
        heavy.end();
        self.compute.wait(self.fence, value);
        let mut lists: Vec<List> = (0..SPIKE_LISTS).map(|_| List::new(2)).collect();
        for (i, list) in lists.iter_mut().enumerate() {
            for k in 0..SPIKE_COPIES {
                list.copy(dst, (k * 4096 + i * 256) % DST, src, (k * 512) % SRC, 256);
            }
            list.end();
        }
        self.graphics.execute(&[heavy.this]);
        self.compute
            .execute(&lists.iter().map(|l| l.this).collect::<Vec<_>>());
        self.graphics.signal(self.fence, value);
        present();
        self.frame += 1;
        quiesce();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        quiesce();
        self.drawn.clear();
        self.computed.clear();
        crate::shadow::unregister(INNER_KEY, (self.heap + INNER_AT) as u64);
        for object in [
            self.src.0,
            self.dst.0,
            self.big.0,
            self.graphics.this,
            self.compute.this,
            self.fence,
        ] {
            release(object);
        }
    }
}

fn present() {
    if late() && !late_free_present() {
        settle_for_present();
        crate::queue::release_held(false);
        settle_for_present();
    } else if late() {
        crate::queue::release_held(false);
    }
    crate::queue::release_held(true);
    crate::frame::test_advance();
}

fn quiesce() {
    settle_now(WHY_SYNC);
    crate::queue::release_held(true);
    settle_now(WHY_SYNC);
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Count,
    Bytes,
}

#[derive(Clone, Copy)]
enum Flat {
    Any,
    Within(u64),
}

#[derive(Clone)]
struct Item {
    class: &'static str,
    what: &'static str,
    unit: Unit,
    flat: Flat,
    value: u64,
}

#[rustfmt::skip]
fn census() -> Vec<Item> {
    use Flat::{Any, Within};
    use Unit::{Bytes, Count};
    use std::sync::atomic::Ordering::Relaxed;
    let mut items = Vec::new();
    let mut add = |class, what, unit, flat, value| {
        items.push(Item { class, what, unit, flat, value });
    };
    let (working, private) = process_memory();
    add("process", "private bytes", Bytes, Within(16 * MB), private);
    add("process", "working set", Bytes, Any, working);
    let [own, shared] = host().and_then(|h| h.video_memory_groups()).unwrap_or_default();
    add("card", "its own memory in use", Bytes, Within(16 * MB), own[1]);
    add("card", "PC memory shared with it in use", Bytes, Within(16 * MB), shared[1]);
    let alive = ALIVE.each_ref().map(|a| a.load(Relaxed));
    let lists = LISTS.each_ref().map(|l| l.load(Relaxed));
    let made = MADE.each_ref().map(|m| m.load(Relaxed));
    let (idle, idle_bytes) = crate::list::idle();
    let (landed, landed_scratch) = {
        let line = line();
        let lists = line.landed.iter().flat_map(|(l, _)| l.iter());
        let scratch = lists.clone().map(|l| l.host().scratch_kept()).sum::<u64>();
        (lists.count() as u64, scratch)
    };
    add("host lists", "alive", Count, Within(16), alive[0]);
    add("host lists", "idle in the pool", Count, Within(16), idle as u64);
    add("host lists", "scratch the idle ones keep", Bytes, Within(8 * MB), idle_bytes);
    add("host lists", "landed, waiting for the bury lag", Count, Within(64), landed);
    add("host lists", "scratch the landed ones keep", Bytes, Within(32 * MB), landed_scratch);
    add("host lists", "made since the start", Count, Within(8), lists[0]);
    add("host lists", "preludes made", Count, Within(8), lists[1]);
    add("host lists", "never reset", Count, Any, lists[3]);
    add("list scratch", "chunks alive", Count, Within(16), alive[1]);
    add("list scratch", "their bytes", Bytes, Within(32 * MB), alive[2]);
    add("list scratch", "spare chunks", Count, Within(16), alive[3]);
    add("list scratch", "spare bytes", Bytes, Within(32 * MB), alive[4]);
    add("list scratch", "taken from the spare ones", Count, Any, alive[5]);
    add("list uploads", "alive", Count, Within(16), alive[6]);
    add("list uploads", "their bytes", Bytes, Within(32 * MB), alive[7]);
    let copies = crate::shadow::memory();
    let on_card = crate::shadow::live_span_bytes();
    add("host copies", "alive", Count, Within(4), copies[0]);
    add("host copies", "title bytes they copy", Bytes, Within(8 * MB), copies[1]);
    add("host copies", "on the card (copies, windows)", Bytes, Within(8 * MB), on_card);
    add("windows", "alive", Count, Within(2), copies[2]);
    add("windows", "their bytes", Bytes, Within(8 * MB), copies[3]);
    add("windows", "bytes over title buffers", Bytes, Within(8 * MB), windows_over_buffers());
    add("windows", "let go since the start", Count, Any, crate::shadow::windows()[0]);
    add("snapshots", "kept for reuse", Count, Within(16), copies[4]);
    add("snapshots", "bytes they reserve", Bytes, Within(32 * MB), copies[5]);
    let (fetch, preludes) = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(
        (0, 0),
        |w| (w.fetched.as_ref().map_or(0, |f| f.2), (w.sync.len() + w.check.len()) as u64),
    );
    add("card copies", "fetch buffer (no relay)", Bytes, Within(0), fetch);
    add("card copies", "fetch buffer (relay)", Bytes, Within(0), RELAY_FETCH.load(Relaxed));
    add("card copies", "send and compare lists kept", Count, Within(4), preludes);
    let staged = crate::texture::memory();
    let blocks = crate::pool::memory();
    add("staging", "alive", Count, Within(4), staged[0]);
    add("staging", "their bytes", Bytes, Within(8 * MB), staged[1]);
    add("staging", "let go since the start", Count, Any, crate::texture::let_go()[0]);
    add("blocks", "of textures", Bytes, Within(0), blocks[0] * MB);
    add("blocks", "of staging", Bytes, Within(0), blocks[1] * MB);
    let textures = crate::resource::HOST_TEXTURES[0].load(Relaxed);
    add("host textures", "alive", Count, Within(0), textures);
    let retired: usize = RETIRED.iter().map(|shard| shard.lock().unwrap_or_else(|e| e.into_inner()).len()).sum();
    add("retired", "waiting for the bury lag", Count, Within(256), retired as u64);
    add("made", "upload buffers", Count, Within(8), made[0]);
    add("made", "upload bytes", Bytes, Any, made[1]);
    add("made", "shared buffers", Count, Within(8), made[2]);
    add("made", "shared bytes", Bytes, Any, made[3]);
    add("made", "card buffers", Count, Within(8), made[4]);
    add("made", "card bytes", Bytes, Any, made[5]);
    items
}

fn process_memory() -> (u64, u64) {
    use crate::memcalls::ps::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } == 0 {
        return (0, 0);
    }
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

fn windows_over_buffers() -> u64 {
    let spans = crate::shadow::spans();
    let (windows, buffers): (Vec<_>, Vec<_>) = spans.iter().partition(|s| s.2);
    windows
        .iter()
        .map(|&&(at, len, _)| {
            buffers
                .iter()
                .map(|&&(b, n, _)| (at + len).min(b + n).saturating_sub(at.max(b)))
                .sum::<u64>()
        })
        .sum()
}

fn shown(unit: Unit, value: i128) -> String {
    match unit {
        Unit::Count => format!("{value}"),
        Unit::Bytes => format!("{:.1} MB", value as f64 / MB as f64),
    }
}

fn table(heading: &str, columns: &[(&str, &[Item])], frames: Option<u64>) {
    println!("\n{heading}");
    let mut line = format!("{:<14} {:<34}", "class", "item");
    for (name, _) in columns {
        line += &format!(" {name:>14}");
    }
    line += &format!(" {:>12}", "change");
    if frames.is_some() {
        line += &format!(" {:>12}", "per frame");
    }
    println!("{line}");
    let (first, last) = (columns[0].1, columns[columns.len() - 1].1);
    for (i, item) in first.iter().enumerate() {
        let mut line = format!("{:<14} {:<34}", item.class, item.what);
        for (_, census) in columns {
            line += &format!(" {:>14}", shown(item.unit, i128::from(census[i].value)));
        }
        let change = i128::from(last[i].value) - i128::from(item.value);
        let sign = if change > 0 { "+" } else { "" };
        line += &format!(
            " {:>12}",
            if change == 0 {
                "-".to_owned()
            } else {
                format!("{sign}{}", shown(item.unit, change))
            }
        );
        if let Some(frames) = frames {
            let per = change as f64 / frames.max(1) as f64;
            line += &format!(
                " {:>12}",
                match item.unit {
                    Unit::Count => format!("{per:.2}"),
                    Unit::Bytes => format!("{:.1} KB", per / 1024.0),
                }
            );
        }
        println!("{line}");
    }
}

fn grown(before: &[Item], after: &[Item]) -> Vec<String> {
    before
        .iter()
        .zip(after)
        .filter_map(|(a, b)| match a.flat {
            Flat::Within(most) if a.value.abs_diff(b.value) > most => Some(format!(
                "{} {}: {} to {}",
                a.class,
                a.what,
                shown(a.unit, i128::from(a.value)),
                shown(a.unit, i128::from(b.value))
            )),
            _ => None,
        })
        .collect()
}

fn value(census: &[Item], class: &str, what: &str) -> u64 {
    census
        .iter()
        .find(|i| i.class == class && i.what == what)
        .map_or(0, |i| i.value)
}

fn frames(rig: &mut Rig, n: u64, windows: usize, least: std::time::Duration) {
    for _ in 0..n {
        let started = std::time::Instant::now();
        rig.frame(windows);
        if let Some(rest) = least.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

fn frames_for(rig: &mut Rig, ms: u64, windows: usize) -> u64 {
    let started = std::time::Instant::now();
    let mut n = 0;
    while started.elapsed().as_millis() < u128::from(ms) || n < 8 {
        frames(rig, 1, windows, std::time::Duration::from_millis(16));
        n += 1;
    }
    n
}

#[test]
#[ignore = "on the card; a process of its own: cargo test -p leila-gpu --lib memory_bench_steady_state -- --ignored --nocapture"]
fn memory_bench_steady_state() {
    const WARM: u64 = 60;
    const MEASURED: u64 = 240;
    let Some(mut rig) = Rig::new() else {
        eprintln!("no host GPU: nothing measured");
        return;
    };
    let pace = std::time::Duration::from_millis(8);
    let started = std::time::Instant::now();
    frames(&mut rig, WARM, WINDOWS, pace);
    quiesce();
    let warm = census();
    let measured = std::time::Instant::now();
    frames(&mut rig, MEASURED, WINDOWS, pace);
    quiesce();
    let end = census();
    println!(
        "memory bench, steady state: {WARM} frames of warm-up, {MEASURED} measured in {:.1} s ({:.1} s in all)",
        measured.elapsed().as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
    table(
        "what each class holds",
        &[("after warm-up", &warm), ("at the end", &end)],
        Some(MEASURED),
    );
    let grown = grown(&warm, &end);
    drop(rig);
    assert!(
        grown.is_empty(),
        "memory grew in the steady state: {grown:#?}"
    );
    if super::scratch_at_landing() {
        let kept = value(&end, "host lists", "scratch the landed ones keep");
        assert_eq!(kept, 0, "landed lists keep {kept} bytes of scratch");
    }
}

#[test]
#[ignore = "on the card; a process of its own: cargo test -p leila-gpu --lib memory_bench_pressure_lets_idle_go -- --ignored --nocapture"]
fn memory_bench_pressure_lets_idle_go() {
    use std::sync::atomic::Ordering::Relaxed;
    const WARM: u64 = 40;
    const IDLE_MS: u64 = 3_500;
    let Some(mut rig) = Rig::new() else {
        eprintln!("no host GPU: nothing measured");
        return;
    };
    let pace = std::time::Duration::from_millis(16);
    frames(&mut rig, WARM, WINDOWS, pace);
    quiesce();
    let warm = census();
    rig.spike();
    frames(&mut rig, 32, WINDOWS, pace);
    quiesce();
    let spiked = census();
    let free = available_physical_ram().unwrap_or(0);
    let calm = frames_for(&mut rig, IDLE_MS, 1);
    quiesce();
    let roomy = census();
    FREE_RAM_SAID.store((1u64 << 30) + 1, Relaxed);
    let pressed = frames_for(&mut rig, IDLE_MS, 1);
    quiesce();
    let short = census();
    FREE_RAM_SAID.store(0, Relaxed);
    println!(
        "memory bench, pressure: {WARM} frames, the spike ({SPIKE_LISTS} lists of {SPIKE_COPIES} copies, {} MB fetched back), \
         32 frames; idle {calm} frames with {} MB free, {pressed} frames told 1024 MB",
        BIG >> 20,
        free >> 20
    );
    table(
        "what each class holds",
        &[
            ("before spike", &warm),
            ("after spike", &spiked),
            ("idle, roomy", &roomy),
            ("idle, short", &short),
        ],
        None,
    );
    let windows = |c: &[Item]| value(c, "windows", "alive");
    if free >= 13u64 << 30 {
        assert_eq!(
            windows(&roomy),
            windows(&spiked),
            "idle windows are kept while the PC has room"
        );
    } else {
        println!(
            "(only {} MB free: the retention by free RAM is not looked at)",
            free >> 20
        );
    }
    assert!(
        windows(&short) <= 1,
        "idle windows are let go under pressure: {} alive",
        windows(&short)
    );
    let kept: Vec<(&str, &str)> = [
        ("host lists", "idle in the pool"),
        ("list scratch", "spare bytes"),
        ("card copies", "fetch buffer (no relay)"),
        ("card copies", "fetch buffer (relay)"),
        ("process", "private bytes"),
    ]
    .into_iter()
    .filter(|&(class, what)| {
        value(&short, class, what) > value(&warm, class, what)
            && value(&short, class, what) >= value(&spiked, class, what)
    })
    .collect();
    for &(class, what) in &kept {
        println!(
            "kept under pressure since the spike: {class} {what}: {} before it, {} under pressure",
            value(&warm, class, what),
            value(&short, class, what)
        );
    }
    drop(rig);
    if std::env::var_os("LEILA_MEMBENCH_STRICT").is_some_and(|v| v == "1") {
        assert!(
            kept.is_empty(),
            "pressure keeps what a spike made: {kept:?}"
        );
    }
}

#[test]
#[ignore = "on the card; a process of its own; exercise reclamation and regrowth"]
fn memory_bench_reclaims_and_regrows_with_correct_bytes() {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(mut rig) = Rig::new() else {
        eprintln!("no host GPU: nothing measured");
        return;
    };
    struct Pressure;
    impl Drop for Pressure {
        fn drop(&mut self) { FREE_RAM_SAID.store(0, Relaxed); }
    }
    let _pressure = Pressure;
    let pace = std::time::Duration::from_millis(16);
    frames(&mut rig, 40, WINDOWS, pace);
    for round in 0..2 {
        FREE_RAM_SAID.store(0, Relaxed);
        crate::residency::refresh();
        quiesce();
        unsafe { std::slice::from_raw_parts_mut(rig.src.1 as *mut u8, SRC).fill(0x35 + round); }
        rig.spike();
        let active_fetch = if relay() { "fetch buffer (relay)" } else { "fetch buffer (no relay)" };
        let fetched = value(&census(), "card copies", active_fetch);
        assert!(fetched >= BIG as u64, "round {round}: the burst fetched only {fetched} bytes of capacity" );
        unsafe {
            let want = std::slice::from_raw_parts(rig.src.1 as *const u8, SPIKE_BIG);
            let got = std::slice::from_raw_parts(rig.big.1 as *const u8, BIG);
            for (chunk, bytes) in got.chunks_exact(SPIKE_BIG).enumerate() {
                assert!(bytes == want, "round {round}, fetched chunk {chunk} differs");
            }
        }
        frames(&mut rig, 32, WINDOWS, pace);
        quiesce();
        let peak = census();

        FREE_RAM_SAID.store((1u64 << 30) + 1, Relaxed);
        frames_for(&mut rig, 3_500, 1);
        quiesce();
        let short = census();
        assert!(value(&short, "host lists", "idle in the pool") < value(&peak, "host lists", "idle in the pool"),
            "round {round}: old idle lists were retained");
        for what in ["fetch buffer (no relay)", "fetch buffer (relay)"] {
            let before = value(&peak, "card copies", what);
            if before > 16 << 20 {
                assert!(value(&short, "card copies", what) < before, "round {round}: {what} retained its peak");
            }
        }
        println!("reclaim/regrow round {round}: copied bytes match; idle lists and peak fetch capacity reclaimed");
    }
}
