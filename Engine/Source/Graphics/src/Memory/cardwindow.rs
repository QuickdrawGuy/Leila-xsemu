use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    Off,
    Auto,
    Always,
}

fn ask_of(text: Option<&str>) -> Ask {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "auto") => Ask::Auto,
        Some("1" | "on" | "true" | "yes") => Ask::Always,
        _ => Ask::Off,
    }
}

pub(crate) fn asked() -> Ask {
    static ASKED: OnceLock<Ask> = OnceLock::new();
    *ASKED.get_or_init(|| ask_of(std::env::var("LEILA_CARD_WINDOW").ok().as_deref()))
}

pub(crate) fn wanted() -> bool {
    asked() != Ask::Off || crate::flip::switches(crate::flip::CARD_WINDOW)
}

pub(crate) fn in_upload_heaps() -> bool {
    asked() == Ask::Always || crate::heapfeed::upload_heap_by_window()
}

fn can_have_large_bar(vendor: u32, device: u32) -> bool {
    match vendor {
        0x10DE => device >= 0x2200,
        0x1002 => (0x7310..=0x75FF).contains(&device),
        0x8086 => (0x5690..=0x56FF).contains(&device) || (0xE200..=0xE2FF).contains(&device),
        _ => false,
    }
}

const HEAPS_SINCE: u32 = 26100;

fn windows_build() -> u32 {
    #[repr(C)]
    struct Version {
        size: u32,
        parts: [u32; 4],
        pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(version: *mut Version) -> i32;
    }
    let mut version = Version { size: size_of::<Version>() as u32, parts: [0; 4], pack: [0; 128] };
    if unsafe { RtlGetVersion(&mut version) } < 0 { 0 } else { version.parts[2] }
}

fn hint_of(card: Option<(u32, u32)>, shared: bool, heaps: bool, build: u32) -> Option<&'static str> {
    let (vendor, device) = card?;
    if shared || heaps || build == 0 || !can_have_large_bar(vendor, device) {
        None
    } else if build < HEAPS_SINCE {
        Some("look.card_way.windows")
    } else {
        Some("look.card_way.bios")
    }
}

pub fn hint() -> Option<&'static str> {
    static HINT: OnceLock<Option<&'static str>> = OnceLock::new();
    let host = crate::host::host_if_initialized()?;
    if crate::host::on_wine() {
        return None;
    }
    *HINT.get_or_init(|| hint_of(host.card_numbers(), host.is_uma(), host.upload_heaps_supported(), windows_build()))
}

pub(crate) fn on() -> bool {
    (asked() != Ask::Off) != crate::flip::on(crate::flip::CARD_WINDOW)
}

pub(crate) fn first() -> bool {
    static FIRST: OnceLock<bool> = OnceLock::new();
    wanted()
        && *FIRST.get_or_init(|| {
            !std::env::var("LEILA_CARD_WINDOW_FIRST").is_ok_and(|t| matches!(t.trim(), "0" | "off" | "false" | "no"))
        })
}

const SMALL_SHARE: u64 = 24 << 20;
const SMALL_SHARE_BESIDE: u64 = 8 << 20;

pub(crate) fn small_share() -> u64 {
    match asked() {
        Ask::Off => 0,
        _ if crate::carduploads::in_window() => SMALL_SHARE_BESIDE,
        _ if KEPT.load(Relaxed) => 0,
        _ => SMALL_SHARE,
    }
}

const SLOW_MOST: u32 = 3;
const EVERY_MS: u64 = 10_000;
const SOON_MS: u64 = 1_000;
const LINK_LEAST: f64 = 4.0;
const START_TRIES: usize = 3;
const START_WAKES: std::time::Duration = std::time::Duration::from_millis(300);

const PART: u64 = 512 << 10;
const BUS_PART: u64 = 128 << 10;
const TURNS: usize = 8;
const REGION: u64 = PART * TURNS as u64;
const PLACES: usize = 5;
const OWN: usize = 3;
const BUS: usize = 4;
const STAMPS: usize = TURNS * PLACES + 1;

fn places(bytes: u64) -> ([u64; 3], u64) {
    let size = (bytes / 3 >> 16 << 16).min(REGION);
    let last = bytes.saturating_sub(size) >> 16 << 16;
    ([0, last / 2 >> 16 << 16, last], size)
}

fn order(turn: usize, n: usize) -> usize {
    (turn + n) % PLACES
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Speeds {
    window: f64,
    own: f64,
    bus: f64,
}

impl Speeds {
    pub(crate) fn said(&self) -> String {
        format!("{:.0} GB/s, ordinary card memory at {:.0}, the PC's at {:.0}", self.window, self.own, self.bus)
    }
}

fn speeds_of(stamps: &[u64; STAMPS], ticks: f64) -> Speeds {
    let mut best = [0f64; PLACES];
    for (i, pair) in stamps.windows(2).enumerate() {
        let place = order(i / PLACES, i % PLACES);
        let bytes = if place == BUS { BUS_PART } else { PART };
        if pair[1] > pair[0] {
            best[place] = best[place].max(bytes as f64 / 1e9 / ((pair[1] - pair[0]) as f64 / ticks));
        }
    }
    Speeds { window: best[..OWN].iter().copied().fold(f64::MAX, f64::min), own: best[OWN], bus: best[BUS] }
}

pub(crate) fn told(s: Speeds) -> Option<bool> {
    (s.bus > 0.0 && s.own >= 2.0 * s.bus).then(|| s.window * s.window >= s.own * s.bus)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fits {
    Yes,
    No,
    SlowBus,
    Unknown,
}

fn fits(s: Speeds) -> Fits {
    match told(s) {
        Some(true) if s.bus < LINK_LEAST => Fits::SlowBus,
        Some(true) => Fits::Yes,
        Some(false) => Fits::No,
        None => Fits::Unknown,
    }
}

fn asks_on(fits: Fits, tries: usize, since: std::time::Duration) -> bool {
    match fits {
        Fits::Yes => false,
        Fits::No => tries < START_TRIES,
        Fits::SlowBus | Fits::Unknown => tries < START_TRIES || since < START_WAKES,
    }
}

pub(crate) struct Probe {
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    stamps: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: usize,
    fence: ID3D12Fence,
    sent: u64,
    from: [ID3D12Resource; PLACES],
    region: u64,
    to: ID3D12Resource,
    ticks: f64,
}

fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

impl Probe {
    pub(crate) fn new(device: &ID3D12Device, heap: &ID3D12Heap, bytes: u64) -> windows::core::Result<Probe> {
        let committed = |kind, size, state| -> windows::core::Result<ID3D12Resource> {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let mut made = None;
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(size), state, None, &mut made)? };
            made.ok_or_else(windows::core::Error::empty)
        };
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &alloc, None)?;
            list.Close()?;
            let mut stamps = None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS as u32, NodeMask: 0 }, &mut stamps)?;
            let back = committed(D3D12_HEAP_TYPE_READBACK, 8 * STAMPS as u64, D3D12_RESOURCE_STATE_COPY_DEST)?;
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at))?;
            let placed = |heap: &ID3D12Heap, place: u64, size: u64| -> windows::core::Result<ID3D12Resource> {
                let mut made = None;
                device.CreatePlacedResource(heap, place, &buffer_desc(size), D3D12_RESOURCE_STATE_COMMON, None, &mut made)?;
                made.ok_or_else(windows::core::Error::empty)
            };
            let own = {
                let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let flags = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS;
                let desc = D3D12_HEAP_DESC { SizeInBytes: REGION + PART, Properties: properties, Alignment: 0, Flags: flags };
                let mut made: Option<ID3D12Heap> = None;
                device.CreateHeap(&desc, &mut made)?;
                made.ok_or_else(windows::core::Error::empty)?
            };
            crate::residency::rank_with_targets(device, &own);
            let ([a, b, c], region) = places(bytes);
            let from = [
                placed(heap, a, region)?,
                placed(heap, b, region)?,
                placed(heap, c, region)?,
                placed(&own, 0, REGION)?,
                committed(D3D12_HEAP_TYPE_UPLOAD, TURNS as u64 * BUS_PART, D3D12_RESOURCE_STATE_GENERIC_READ)?,
            ];
            Ok(Probe {
                ticks: queue.GetTimestampFrequency()?.max(1) as f64,
                queue,
                alloc,
                list,
                stamps: stamps.ok_or_else(windows::core::Error::empty)?,
                back,
                at: at as usize,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                sent: 0,
                from,
                region,
                to: placed(&own, REGION, PART)?,
            })
        }
    }

    fn done(&self) -> bool {
        unsafe { self.fence.GetCompletedValue() >= self.sent }
    }

    fn send(&mut self) -> windows::core::Result<()> {
        unsafe {
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, None)?;
            self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            let turn_over = |before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&self.to),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            let over = [
                turn_over(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                turn_over(D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
            ];
            for turn in 0..TURNS {
                for n in 0..PLACES {
                    let place = order(turn, n);
                    let (at, len) = match place {
                        BUS => (turn as u64 * BUS_PART, BUS_PART),
                        OWN => (turn as u64 * PART, PART),
                        _ => (turn as u64 % (self.region / PART).max(1) * PART, PART.min(self.region)),
                    };
                    self.list.CopyBufferRegion(&self.to, 0, &self.from[place], at, len);
                    self.list.ResourceBarrier(&over[..1]);
                    self.list.ResourceBarrier(&over[1..]);
                    self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, (turn * PLACES + n + 1) as u32);
                }
            }
            self.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, STAMPS as u32, &self.back, 0);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.sent += 1;
            self.queue.Signal(&self.fence, self.sent)
        }
    }

    fn speeds(&self) -> Speeds {
        speeds_of(&unsafe { (self.at as *const [u64; STAMPS]).read_volatile() }, self.ticks)
    }

    pub(crate) fn ask(&mut self) -> Option<Speeds> {
        self.send().ok()?;
        let since = std::time::Instant::now();
        while !self.done() {
            if since.elapsed().as_secs() >= 2 {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        Some(self.speeds())
    }
}

pub(crate) fn takes(device: &ID3D12Device, heap: &ID3D12Heap, bytes: u64) -> bool {
    let mut probe = match Probe::new(device, heap, bytes) {
        Ok(probe) => probe,
        Err(e) => {
            tracing::warn!(error = %e, "card window (LEILA_CARD_WINDOW): the heap could not be timed; not used");
            return false;
        }
    };
    let mut speeds = probe.ask();
    let since = std::time::Instant::now();
    for tries in 1.. {
        speeds = speeds.and_then(|_| probe.ask());
        if speeds.is_none_or(|s| !asks_on(fits(s), tries, since.elapsed())) {
            break;
        }
    }
    let Some(s) = speeds else {
        tracing::warn!("card window (LEILA_CARD_WINDOW): the card did not answer; not used");
        std::mem::forget((probe, heap.clone()));
        return false;
    };
    let beside = s.said();
    let mib = bytes >> 20;
    match fits(s) {
        Fits::Yes => {
            tracing::info!("card window (LEILA_CARD_WINDOW): {mib} MiB of card memory the processor writes, read by the card at {beside}");
            store(s);
            *WATCH.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Watch { probe, heap: heap.clone(), bytes, last: crate::host::now_ms(), since: crate::host::now_ms(), waits: false, slow: 0 });
            return true;
        }
        Fits::No => tracing::info!(
            "card window (LEILA_CARD_WINDOW): {mib} MiB do not fit, the driver put them into the PC's memory ({beside}): freed, the heap is fed through the copy queue"
        ),
        Fits::SlowBus => tracing::info!(
            "card window (LEILA_CARD_WINDOW): the bus is too slow to write {mib} MiB of card memory in place ({beside}): the heap is fed through the copy queue"
        ),
        Fits::Unknown => tracing::info!(
            "card window (LEILA_CARD_WINDOW): where {mib} MiB lie cannot be told ({beside}): freed, the heap is fed through the copy queue"
        ),
    }
    false
}

pub(crate) fn holds(device: &ID3D12Device, heap: &ID3D12Heap, bytes: u64) -> Result<(), crate::carduploads::Refused> {
    use crate::carduploads::Refused::{Full, Never};
    let Ok(mut probe) = Probe::new(device, heap, bytes) else { return Err(Never) };
    let mut speeds = probe.ask();
    let since = std::time::Instant::now();
    for tries in 1.. {
        speeds = speeds.and_then(|_| probe.ask());
        if speeds.is_none_or(|s| !asks_on(fits(s), tries, since.elapsed())) {
            break;
        }
    }
    let Some(s) = speeds else {
        std::mem::forget((probe, heap.clone()));
        return Err(Never);
    };
    let fits = fits(s);
    tracing::info!(
        "{}: {} MiB read by the card at {:.0} GB/s, ordinary card memory at {:.0}, the PC's at {:.0}: {}",
        if crate::carduploads::in_window() { "card uploads (LEILA_CARD_UPLOADS)" } else { "card window (LEILA_CARD_WINDOW), beside the graphics heap" },
        bytes >> 20,
        s.window,
        s.own,
        s.bus,
        match fits {
            Fits::Yes => "used",
            Fits::No => "no room for them, the driver put them into the PC's memory, not used",
            Fits::SlowBus => "the bus is too slow, not used",
            Fits::Unknown => "where they lie cannot be told, not used",
        },
    );
    match fits {
        Fits::Yes => Ok(()),
        Fits::No => Err(Full),
        Fits::SlowBus | Fits::Unknown => Err(Never),
    }
}

pub(crate) fn by_the_driver(host: &crate::host::Host) -> bool {
    host.is_discrete_nvidia() && !host.is_uma() && !host.upload_heaps_supported()
}

const GRAPHICS_HEAP: u64 = 0xae0_0000 + (2 << 16);

enum Reserve {
    None,
    Held(ID3D12Heap),
    Refused,
}

static RESERVE: Mutex<Reserve> = Mutex::new(Reserve::None);
static KEPT: AtomicBool = AtomicBool::new(false);

pub(crate) fn reserve(host: &crate::host::Host) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !(first() || crate::carduploads::in_window()) || !by_the_driver(host) || !crate::heapfeed::window_wanted() {
        return;
    }
    ONCE.call_once(|| {
        let heap = host.window_heap(crate::hostmem::Pool::FedHeap, GRAPHICS_HEAP).filter(|h| takes(&host.device, h, GRAPHICS_HEAP));
        KEPT.store(heap.is_some(), Relaxed);
        *RESERVE.lock().unwrap_or_else(|e| e.into_inner()) = heap.map_or(Reserve::Refused, Reserve::Held);
    });
}

pub(crate) fn reserved(bytes: u64) -> Option<Option<ID3D12Heap>> {
    let had = std::mem::replace(&mut *RESERVE.lock().unwrap_or_else(|e| e.into_inner()), Reserve::None);
    match had {
        Reserve::None => None,
        Reserve::Held(heap) if bytes == GRAPHICS_HEAP => Some(Some(heap)),
        Reserve::Refused if bytes == GRAPHICS_HEAP => Some(None),
        Reserve::Refused => None,
        Reserve::Held(_) => {
            tracing::info!(bytes, "card window (LEILA_CARD_WINDOW): the graphics heap has another size than the place kept for it");
            *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
            None
        }
    }
}

struct Watch {
    probe: Probe,
    heap: ID3D12Heap,
    bytes: u64,
    last: u64,
    since: u64,
    waits: bool,
    slow: u32,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
static SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static LOST: AtomicBool = AtomicBool::new(false);
static CROWDED: AtomicBool = AtomicBool::new(false);

fn store(s: Speeds) {
    SPEED[0].store(s.window as u64, Relaxed);
    SPEED[1].store(s.own as u64, Relaxed);
}

pub(crate) fn state() -> ([u64; 2], bool) {
    (SPEED.each_ref().map(|s| s.load(Relaxed)), LOST.load(Relaxed))
}

pub(crate) fn watched() -> Option<(ID3D12Heap, u64)> {
    WATCH.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|w| (w.heap.clone(), w.bytes))
}

pub(crate) fn crowded() -> bool {
    CROWDED.load(Relaxed)
}

fn judged(slow: u32, lost: bool, told: Option<bool>) -> (u32, Option<bool>) {
    match told {
        None => (slow, None),
        Some(true) => (0, lost.then_some(false)),
        Some(false) => {
            let slow = slow.saturating_add(1);
            (slow, (!lost && slow >= SLOW_MOST).then_some(true))
        }
    }
}

fn pause(slow: u32) -> u64 {
    if slow == 0 || slow >= SLOW_MOST { EVERY_MS } else { SOON_MS }
}

pub(crate) fn left(left: bool, new: crate::cardhome::Trial, waited: std::time::Duration, all: std::time::Duration) {
    use crate::cardhome::To;
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    let (to, read, asks) = (new.to, new.speeds.said(), new.asks);
    if left {
        store(new.speeds);
        LOST.store(false, Relaxed);
        CROWDED.store(true, Relaxed);
        let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = watch.as_ref().map_or(GRAPHICS_HEAP, |w| w.bytes);
        let next = Watch { probe: new.probe, heap: new.heap, bytes, last: 0, since: crate::host::now_ms(), waits: false, slow: 0 };
        if let Some(watch) = watch.replace(next)
            && !watch.probe.done()
        {
            std::mem::forget(watch);
        }
    }
    crate::cardhome::moved(to, left);
    if left {
        tracing::info!(
            "card window (LEILA_CARD_WINDOW): the graphics heap left its place for {} in {:.1} ms, {:.1} of them waiting for the \
             card; the card read the new place at {read} before ({asks} answers), and it is watched from here on; it is fed \
             through the copy queue",
            if to == To::Own { "ordinary card memory" } else { "a new heap of the window's kind" },
            ms(all),
            ms(waited)
        );
    } else {
        tracing::warn!(
            "card window (LEILA_CARD_WINDOW): the graphics heap could not leave its place ({:.1} ms, {:.1} of them waiting for \
             the card); it stays where it lies",
            ms(all),
            ms(waited)
        );
    }
}

pub(crate) fn tick() {
    let Ok(mut watch) = WATCH.try_lock() else { return };
    let Some(w) = watch.as_mut() else { return };
    let mut news = None;
    if w.waits && w.probe.done() {
        w.waits = false;
        let s = w.probe.speeds();
        store(s);
        (w.slow, news) = judged(w.slow, LOST.load(Relaxed), told(s));
        let window = !crate::cardhome::has_left();
        if let Some(lost) = news {
            LOST.store(lost, Relaxed);
            if window {
                CROWDED.store(lost, Relaxed);
            }
        }
        match news {
            Some(true) => {
                tracing::warn!(
                    "card window (LEILA_CARD_WINDOW): the graphics heap was moved to the PC's memory ({}): the card reads it slower, \
                     its bytes stay right",
                    s.said()
                );
                if window {
                    crate::nvapi::small_bar_full();
                }
            }
            Some(false) => {
                tracing::info!("card window (LEILA_CARD_WINDOW): the graphics heap is in the card's memory again ({:.0} GB/s)", s.window);
            }
            None => {}
        }
    }
    let now = crate::host::now_ms();
    let asked = matches!(crate::cardhome::asked(), crate::cardhome::Leave::After(ms) if now.saturating_sub(w.since) >= ms)
        && !crate::cardhome::has_left();
    crate::cardhome::second(now, w.bytes, news, asked);
    if !w.waits && now.saturating_sub(w.last) >= pause(w.slow) {
        w.last = now;
        match w.probe.send() {
            Ok(()) => w.waits = true,
            Err(e) => {
                tracing::warn!(error = %e, "card window (LEILA_CARD_WINDOW): the heap is not timed any more");
                *watch = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_is_for_cards_that_could_and_pcs_that_do_not() {
        let hint = |card, build| hint_of(Some(card), false, false, build);
        assert_eq!(hint((0x10DE, 0x2204), 26100), Some("look.card_way.bios"));
        assert_eq!(hint((0x1002, 0x73BF), 22631), Some("look.card_way.windows"));
        assert_eq!(hint((0x8086, 0x56A0), 26300), Some("look.card_way.bios"));
        for (card, build) in [((0x10DE, 0x1F06), 26100), ((0x1002, 0x67DF), 26100), ((0x8086, 0x7D55), 26100), ((0x10DE, 0x2204), 0)] {
            assert_eq!(hint(card, build), None, "{card:x?}");
        }
        assert_eq!(hint_of(Some((0x10DE, 0x2204)), false, true, 26100), None);
        assert_eq!(hint_of(Some((0x1002, 0x7480)), true, false, 26100), None);
        assert_eq!(hint_of(None, false, false, 26100), None);
        assert!(windows_build() >= 10240);
    }

    #[test]
    fn what_was_measured_to_gain_is_the_default() {
        crate::host::alone_in_process::alone(module_path!(), "what_was_measured_to_gain_is_the_default", &[], || {
            assert!(wanted() && on() && first() && small_share() == SMALL_SHARE);
            KEPT.store(true, Relaxed);
            assert!(small_share() == 0 && crate::nvapi::small_bar_most() == 0);
            assert!(crate::cardhome::asked() == crate::cardhome::Leave::Lost && crate::cardhome::can());
            assert!(crate::heapfeed::window_wanted(), "the feed goes through its one lock");
            assert!(crate::heapfeed::in_place_wanted(), "large write-backs are left to the copy queue");
            assert!(crate::storagelean::on() && crate::listbinds::on() && crate::listbinds::ever());
            assert!(crate::perf_flags::feed_lean() && crate::perf_flags::feed_lean_wanted());
        });
    }

    #[test]
    fn each_of_them_goes_off_by_its_own_switch() {
        let off: Vec<_> = ["CARD_WINDOW", "HEAP_FROZEN", "STORAGE_LEAN", "LISTS_BINDS", "FEED_LEAN"]
            .iter()
            .map(|name| (format!("LEILA_{name}"), "0"))
            .collect();
        let off: Vec<_> = off.iter().map(|(name, value)| (name.as_str(), *value)).collect();
        crate::host::alone_in_process::alone(module_path!(), "each_of_them_goes_off_by_its_own_switch", &off, || {
            assert!(!wanted() && !on() && !first() && small_share() == 0);
            assert!(!crate::heapfeed::window_wanted() && !crate::heapfeed::in_place_wanted());
            assert!(!crate::storagelean::on() && !crate::listbinds::ever() && !crate::perf_flags::feed_lean_wanted());
        });
    }

    #[test]
    fn the_tables_come_first_where_that_is_asked() {
        let off = [("LEILA_CARD_WINDOW_FIRST", "0"), ("LEILA_CARD_WINDOW_LEAVE", "0")];
        crate::host::alone_in_process::alone(module_path!(), "the_tables_come_first_where_that_is_asked", &off, || {
            assert!(wanted() && !first() && small_share() == SMALL_SHARE);
            assert_eq!(crate::cardhome::asked(), crate::cardhome::Leave::Never);
        });
    }

    #[test]
    fn a_first_slow_answer_is_asked_about_soon() {
        assert_eq!([0, 1, 2, SLOW_MOST].map(pause), [EVERY_MS, SOON_MS, SOON_MS, EVERY_MS]);
    }

    #[test]
    fn the_window_waits_for_the_feeds_one_lock() {
        let off = [("LEILA_HEAP_COALESCE", "0"), ("LEILA_CARD_WINDOW", "1")];
        crate::host::alone_in_process::alone(module_path!(), "the_window_waits_for_the_feeds_one_lock", &off, || {
            assert!(wanted() && !crate::heapfeed::window_wanted());
        });
    }

    #[test]
    fn the_pool_has_the_windows_rest() {
        let on = [("LEILA_CARD_UPLOADS", "window")];
        crate::host::alone_in_process::alone(module_path!(), "the_pool_has_the_windows_rest", &on, || {
            assert!(wanted() && crate::carduploads::wanted() && small_share() == SMALL_SHARE_BESIDE);
            assert_eq!(crate::nvapi::small_bar_most(), SMALL_SHARE_BESIDE);
        });
    }

    #[test]
    fn it_is_on_unless_turned_off() {
        assert_eq!([Some("0"), Some("off"), Some("2")].map(ask_of), [Ask::Off; 3]);
        assert_eq!([None, Some(""), Some(" AUTO"), Some("auto")].map(ask_of), [Ask::Auto; 4]);
        assert_eq!(["1", "on"].map(|t| ask_of(Some(t))), [Ask::Always; 2]);
    }

    #[test]
    fn the_start_the_middle_and_the_end_are_read() {
        let bytes = (174 << 20) + (2 << 16);
        let ([a, b, c], size) = places(bytes);
        assert_eq!((a, c + size, size), (0, bytes, REGION));
        assert!(b > bytes / 2 - size && b < bytes / 2 + size);
        for bytes in [bytes, 8 << 20, 2 << 20] {
            let (at, size) = places(bytes);
            assert!(size >= PART && at.iter().all(|p| p % (1 << 16) == 0 && p + size <= bytes), "{bytes}");
        }
    }

    fn stamps(speed: impl Fn(usize, usize) -> f64) -> [u64; STAMPS] {
        let mut at = 7e6;
        let mut out = [at as u64; STAMPS];
        for i in 0..TURNS * PLACES {
            let place = order(i / PLACES, i % PLACES);
            at += if place == BUS { BUS_PART } else { PART } as f64 / speed(place, i / PLACES);
            out[i + 1] = at as u64;
        }
        out
    }

    #[test]
    fn a_slow_card_passes_and_the_bus_never_does() {
        let ask = |own: f64, bus: f64, window: [f64; 3]| {
            told(speeds_of(&stamps(|place, _| if place < OWN { window[place] } else { [own, bus][place - OWN] }), 1e9))
        };
        for (own, bus) in [(40.0, 6.0), (60.0, 12.0), (85.0, 25.0), (160.0, 12.0), (600.0, 50.0)] {
            assert_eq!(ask(own, bus, [own; 3]), Some(true), "{own} {bus}");
            assert_eq!(ask(own, bus, [own * 0.6; 3]), Some(true), "{own} {bus}");
            for slow in 0..3 {
                let mut window = [own; 3];
                window[slow] = bus;
                assert_eq!(ask(own, bus, window), Some(false), "{own} {bus} {slow}");
            }
        }
        assert_eq!(ask(12.0, 12.0, [12.0; 3]), None);
        assert_eq!(ask(30.0, 25.0, [30.0; 3]), None);
        assert_eq!(told(speeds_of(&[5; STAMPS], 1e9)), None);
        let fits = |own, bus, window| fits(Speeds { window, own, bus });
        assert_eq!([fits(90.0, 8.0, 90.0), fits(90.0, 8.0, 8.0), fits(9.0, 8.0, 9.0)], [Fits::Yes, Fits::No, Fits::Unknown]);
        assert_eq!([fits(90.0, 2.5, 90.0), fits(90.0, 2.5, 2.5)], [Fits::SlowBus, Fits::No]);
    }

    #[test]
    fn a_card_at_rest_gets_a_moment_to_wake() {
        let (soon, late) = (START_WAKES / 2, START_WAKES);
        assert!(!asks_on(Fits::Yes, 1, soon));
        assert!(asks_on(Fits::No, 1, late) && !asks_on(Fits::No, START_TRIES, soon));
        for fits in [Fits::SlowBus, Fits::Unknown] {
            assert!(asks_on(fits, START_TRIES, soon) && asks_on(fits, 1, late) && !asks_on(fits, START_TRIES, late));
        }
    }

    #[test]
    fn a_busy_card_is_not_taken_for_a_move() {
        let busy = |place: usize, turn: usize, full: f64| if (turn * 3 + place) % TURNS == 0 { full } else { full / 40.0 };
        let on_card = speeds_of(&stamps(|p, t| busy(p, t, if p == BUS { 12.0 } else { 160.0 })), 1e9);
        assert_eq!(told(on_card), Some(true), "{on_card:?}");
        let moved = speeds_of(&stamps(|p, t| busy(p, t, if p == OWN { 160.0 } else { 12.0 })), 1e9);
        assert_eq!(told(moved), Some(false), "{moved:?}");
    }

    #[test]
    fn a_place_is_lost_after_slow_answers_in_a_row_and_said_once() {
        let (yes, no) = (Some(true), Some(false));
        let (mut slow, mut lost, mut said) = (0, false, Vec::new());
        for (i, told) in [yes, no, no, yes, no, None, no, None, no, no, None, yes, yes].into_iter().enumerate() {
            let (n, news) = judged(slow, lost, told);
            slow = n;
            if let Some(now) = news {
                lost = now;
                said.push((i, now));
            }
        }
        assert_eq!(said, [(8, true), (11, false)]);
    }

    fn load(device: &ID3D12Device, kind: D3D12_COMMAND_LIST_TYPE, stop: &AtomicBool) {
        const SIZE: u64 = 64 << 20;
        unsafe {
            let buffer = || {
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(SIZE), D3D12_RESOURCE_STATE_COMMON, None, &mut made)
                    .unwrap();
                made.unwrap()
            };
            let (from, to) = (buffer(), buffer());
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).unwrap();
            let allocs: [ID3D12CommandAllocator; 2] = std::array::from_fn(|_| device.CreateCommandAllocator(kind).unwrap());
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocs[0], None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut sent = 0u64;
            let wait = |value: u64| {
                while fence.GetCompletedValue() < value {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            };
            while !stop.load(Relaxed) {
                wait(sent.saturating_sub(1));
                let alloc = &allocs[sent as usize % 2];
                alloc.Reset().unwrap();
                list.Reset(alloc, None).unwrap();
                for _ in 0..40 {
                    list.CopyBufferRegion(&to, 0, &from, 0, SIZE);
                }
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                sent += 1;
                queue.Signal(&fence, sent).unwrap();
            }
            wait(sent);
        }
    }

    #[test]
    #[ignore = "needs an NVIDIA card without a large BAR and nothing else in its window"]
    fn the_card_tells_the_window_from_the_pcs_memory() {
        let host = crate::host::host().expect("a D3D12 device");
        for (mib, fits) in [(175u64, true), (224, false), (176, true)] {
            let heap = crate::nvapi::create_cpu_visible_heap(&host.device, mib << 20).expect("a heap");
            let buffer = host.uav_buffer_from(&heap, 0, mib << 20).expect("a buffer in it");
            unsafe {
                let mut at = std::ptr::null_mut();
                buffer.Map(0, None, Some(&mut at)).unwrap();
                std::ptr::write_bytes(at as *mut u8, 7, (mib << 20) as usize);
            }
            let mut probe = Probe::new(&host.device, &heap, mib << 20).unwrap();
            probe.ask().unwrap();
            for busy in [false, true] {
                let stop = AtomicBool::new(false);
                let answers: Vec<Speeds> = std::thread::scope(|threads| {
                    if busy {
                        for kind in [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE] {
                            let (device, stop) = (&host.device, &stop);
                            threads.spawn(move || load(device, kind, stop));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    let answers = (0..60).filter_map(|_| probe.ask()).collect();
                    stop.store(true, Relaxed);
                    answers
                });
                let count = |what| answers.iter().filter(|&&s| told(s) == what).count();
                let range = |of: fn(&Speeds) -> f64| {
                    let all = || answers.iter().map(of);
                    format!("{:.0} to {:.0}", all().fold(f64::MAX, f64::min), all().fold(0.0, f64::max))
                };
                println!(
                    "{mib} MiB, busy {busy}: the card's {}, the PC's {}, not told {} of {}; heap {}, own {}, bus {} GB/s",
                    count(Some(true)),
                    count(Some(false)),
                    count(None),
                    answers.len(),
                    range(|s| s.window),
                    range(|s| s.own),
                    range(|s| s.bus)
                );
                assert_eq!(answers.len(), 60);
                assert_eq!(count(Some(!fits)), 0, "{mib} busy {busy}");
                assert!(count(Some(fits)) >= if busy { 1 } else { 55 }, "{mib} busy {busy}");
            }
        }
    }
}
