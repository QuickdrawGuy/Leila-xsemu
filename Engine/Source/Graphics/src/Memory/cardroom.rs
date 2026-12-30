use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Heap};

use crate::hostmem::{Place, Pool};

pub(crate) const BUFFER_HEAP: u64 = 32 << 20;
const SMALL_CARD: u64 = 10 << 30;
pub(crate) const TEXTURE_FLOOR: u64 = 64 << 20;
const SHORT_MS: u64 = 60_000;

const LEFT_MS: u64 = 60_000;

const EVERY_MS: u64 = 30_000;
const EVERY_OFF_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Off,
    Log,
    On,
}

fn asked_of(value: Option<&str>) -> Asked {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Asked::Off,
        Some("log") => Asked::Log,
        _ => Asked::On,
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let value = std::env::var("LEILA_CARD_ROOM").ok();
        let asked = if cfg!(test) && value.is_none() { Asked::Off } else { asked_of(value.as_deref()) };
        tracing::info!(?asked, "card memory: free space inside heaps goes back to the system while the card is over its target (LEILA_CARD_ROOM)");
        asked
    })
}

pub(crate) fn part(name: &str) -> Option<bool> {
    let value = std::env::var_os(name)?;
    (!value.to_string_lossy().trim().is_empty()).then(|| leila_core::switch::on(name))
}

pub(crate) fn wanted() -> bool {
    asked() == Asked::On
}

pub(crate) fn says() -> bool {
    asked() != Asked::Off
}

pub(crate) fn on() -> bool {
    wanted() && crate::evict::pages()
}

static SHORT: AtomicBool = AtomicBool::new(false);
static LAST_OVER: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn short() -> bool {
    SHORT.load(Relaxed)
}

pub(crate) fn buffer_heap(size: u64, physical: u64) -> u64 {
    if on() { buffer_heap_for(size, physical, short()) } else { size }
}

fn buffer_heap_for(size: u64, physical: u64, short: bool) -> u64 {
    if short || (physical != 0 && physical <= SMALL_CARD) { size.min(BUFFER_HEAP) } else { size }
}

pub(crate) fn stays(device: &ID3D12Device, heap: &ID3D12Heap) {
    if ranked() {
        crate::residency::rank_with_targets(device, heap);
    }
}

pub(crate) fn ranked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let asked = *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_CARD_STAYS");
        if on {
            tracing::info!("card memory: the title's graphics heap, the pool's targets and those made alone have one high rank (LEILA_CARD_STAYS=1)");
        }
        on
    });
    asked && crate::evict::pages()
}

fn still_short(last_over: u64, now: u64) -> bool {
    last_over != 0 && now.saturating_sub(last_over) < SHORT_MS
}

pub(crate) fn tick() {
    crate::residency::sweep_idle();
    if !on() {
        return;
    }
    let now = crate::host::now_ms().max(1);
    if crate::cardmem::over_target() {
        LAST_OVER.store(now, Relaxed);
    }
    SHORT.store(still_short(LAST_OVER.load(Relaxed), now), Relaxed);
}

static GIVEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn given(bytes: u64) {
    GIVEN[0].fetch_add(1, Relaxed);
    GIVEN[1].fetch_add(bytes, Relaxed);
}

static PIPELINES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pipeline_used() {
    PIPELINES.fetch_add(1, Relaxed);
}

static MOST_USED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn second() {
    crate::cardmem::reserve::second();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let says = says();
    let over = crate::cardmem::over_target();
    if !(short() || over || crate::cardpack::buffers()) {
        return;
    }
    let now = crate::host::now_ms().max(1);
    let last = LAST.load(Relaxed);
    if last != 0 && now.saturating_sub(last) < if says { EVERY_MS } else { EVERY_OFF_MS } {
        return;
    }
    let Some(host) = crate::host::host_if_initialized() else { return };
    let Some([own, shared]) = host.video_memory_groups() else { return };
    LAST.store(now, Relaxed);
    let said = account(own, over);
    if !says {
        tracing::info!("{said}");
        return;
    }
    let said = said + &targets();
    static ASKING: AtomicBool = AtomicBool::new(false);
    if ASKING.swap(true, Relaxed) {
        return;
    }
    let luid = unsafe { host.device.GetAdapterLuid() };
    let of = (luid.HighPart as u32, luid.LowPart);
    let asked = std::thread::Builder::new().name("leila-card-room".into()).spawn(move || {
        let _free = crate::heaps::ResetOnDrop(&ASKING);
        match resident(of) {
            Some([card, pc]) => tracing::info!(
                "{said}; by the system's count {} MB of the game are on the card now and {} MB wait in the PC's memory",
                card >> 20,
                pc.saturating_sub(shared[1]) >> 20
            ),
            None => tracing::info!("{said}"),
        }
    });
    if asked.is_err() {
        ASKING.store(false, Relaxed);
    }
}

fn targets() -> String {
    let [all, left] = crate::evict::left_alone(LEFT_MS);
    format!(
        "; targets with memory of their own {} of {} MB, of them unused for {} s {} of {} MB",
        all[0],
        all[1] >> 20,
        LEFT_MS / 1000,
        left[0],
        left[1] >> 20
    )
}

fn account(own: [u64; 4], over: bool) -> String {
    let [budget, used, ..] = own;
    let most = MOST_USED.fetch_max(used, Relaxed).max(used);
    let a = crate::hostmem::now();
    let card = Place::Card as usize;
    let [buffer_heaps, buffers] = crate::hostmem::card_buffer_heaps();
    let streamed = a.pools[Pool::Streamed as usize][card];
    let named: u64 = a.total(Place::Card);
    let pools = a
        .largest(Place::Card)
        .into_iter()
        .take(7)
        .map(|(p, b)| format!("{} {}", p.name(), b >> 20))
        .collect::<Vec<_>>()
        .join(", ");
    let [dropped, again] = crate::mips::levels_dropped();
    format!(
        "card room: {} MB in use of a budget of {} ({} at most so far{}); texture heaps {} MB, free in them {}; buffer heaps \
         {} MB, free in them {}; in use, MB: {pools}; render targets placed and alive {}; in no pool {}, pipelines used so far {}; given \
         back since the start: {} buffer heaps, {} MB, and {} texture heaps moved out of; texture levels the title let go \
         {dropped}, asked for again within {} s {again}",
        used >> 20,
        budget >> 20,
        most >> 20,
        if over { ", over the target" } else { "" },
        (streamed + a.streamed_free) >> 20,
        a.streamed_free >> 20,
        buffer_heaps >> 20,
        buffer_heaps.saturating_sub(buffers) >> 20,
        crate::hostmem::placed_targets() >> 20,
        (used as i64 - named as i64) >> 20,
        PIPELINES.load(Relaxed),
        GIVEN[0].load(Relaxed),
        GIVEN[1].load(Relaxed) >> 20,
        crate::mips::compact::emptied(),
        crate::mips::AGAIN_MS / 1000,
    )
}

fn instance(pid: u32, (high, low): (u32, u32)) -> String {
    format!("\\GPU Process Memory(pid_{pid}_luid_0x{high:08X}_0x{low:08X}_phys_0)")
}

pub(crate) fn where_it_lies(host: &crate::host::Host) -> Option<[u64; 2]> {
    let shared = host.video_memory_groups()?[1][1];
    let luid = unsafe { host.device.GetAdapterLuid() };
    let [card, pc] = resident((luid.HighPart as u32, luid.LowPart))?;
    Some([card, pc.saturating_sub(shared)])
}

fn resident(luid: (u32, u32)) -> Option<[u64; 2]> {
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery,
        PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
    };
    struct Query(PDH_HQUERY);
    impl Drop for Query {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.0) };
        }
    }
    let mut raw: PDH_HQUERY = std::ptr::null_mut();
    if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut raw) } != 0 {
        return None;
    }
    let query = Query(raw);
    let of = instance(std::process::id(), luid);
    let mut counters: [PDH_HCOUNTER; 2] = [std::ptr::null_mut(); 2];
    for (counter, what) in counters.iter_mut().zip(["Dedicated Usage", "Shared Usage"]) {
        let path: Vec<u16> = format!("{of}\\{what}").encode_utf16().chain([0]).collect();
        if unsafe { PdhAddEnglishCounterW(query.0, path.as_ptr(), 0, counter) } != 0 {
            return None;
        }
    }
    if unsafe { PdhCollectQueryData(query.0) } != 0 {
        return None;
    }
    let mut bytes = [0; 2];
    for (counter, bytes) in counters.into_iter().zip(&mut bytes) {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        if unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_LARGE, std::ptr::null_mut(), &mut value) } != 0 {
            return None;
        }
        *bytes = u64::try_from(unsafe { value.Anonymous.largeValue }).ok()?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_short_for_a_while_after_it_was_over() {
        assert!(!still_short(0, 5), "never over");
        assert!(still_short(1_000, 1_000));
        assert!(still_short(1_000, 1_000 + SHORT_MS - 1));
        assert!(!still_short(1_000, 1_000 + SHORT_MS));
        assert!(still_short(1_000, 900), "a clock read earlier");
    }

    #[test]
    fn the_log_alone_changes_nothing() {
        assert_eq!([None, Some(""), Some("1"), Some("on"), Some("what")].map(asked_of), [Asked::On; 5]);
        assert_eq!([Some(" LOG "), Some("0"), Some("Off")].map(asked_of), [Asked::Log, Asked::Off, Asked::Off]);
        assert!(!says() && !on() && !short());
    }

    #[test]
    fn a_small_card_gets_small_buffer_heaps_from_the_start() {
        const LARGE: u64 = 128 << 20;
        assert_eq!(buffer_heap_for(LARGE, 8006 << 20, false), BUFFER_HEAP);
        assert_eq!(buffer_heap_for(LARGE, 16 << 30, false), LARGE);
        assert_eq!(buffer_heap_for(LARGE, 0, false), LARGE, "a card of unknown size");
        assert_eq!(buffer_heap_for(LARGE, 16 << 30, true), BUFFER_HEAP);
    }

    #[test]
    fn the_counter_is_named_as_the_system_names_it() {
        assert_eq!(instance(4120, (0, 0x1_2ab4)), "\\GPU Process Memory(pid_4120_luid_0x00000000_0x00012AB4_phys_0)");
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn the_system_counts_this_process_on_the_card() {
        let host = crate::host::host().expect("D3D12 host");
        let luid = unsafe { host.device.GetAdapterLuid() };
        let held = crate::heaps::card_heap_for_test(&host.device);
        let [card, pc] = resident((luid.HighPart as u32, luid.LowPart)).expect("the counters");
        println!("{} MB on the card, {} MB in the PC's memory; {}", card >> 20, pc >> 20, account(host.video_memory_groups().unwrap()[0], false));
        assert!(card > 0);
        drop(held);
    }
}
