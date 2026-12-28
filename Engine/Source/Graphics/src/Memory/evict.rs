use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst, fence};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Pageable};

use crate::resource::HostTexture;

const IDLE_MS: u64 = 10_000;
const IDLE_FRAMES: u64 = 120;
const LEAST: u64 = 1 << 20;
const MOST_A_SWEEP: u64 = 256 << 20;
const RAM_LEFT: u64 = 1 << 30;
const RETURN_MOST_MS: u128 = 10_000;

fn on() -> bool {
    configured()
}

#[inline]
pub(crate) fn may() -> bool {
    cfg!(test) || configured() || crate::cardroom::says()
}

pub(crate) fn left_alone(ms: u64) -> [[u64; 2]; 2] {
    let mut said = [[0; 2]; 2];
    for t in &live() {
        let Some(h) = t.texture.home().filter(|h| !h.away.load(Relaxed)) else { continue };
        let left = crate::host::long_ago(h.used.load(SeqCst), ms, IDLE_FRAMES);
        for of in &mut said[..1 + usize::from(left)] {
            *of = [of[0] + 1, of[1] + h.bytes];
        }
    }
    said
}

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_EVICT_IDLE");
        tracing::info!(
            on,
            "card memory: render targets the title is done with, and depth textures' colour twins out of use, leave a \
             card that is nearly full (LEILA_EVICT_IDLE)"
        );
        on
    })
}

pub(crate) fn pages() -> bool {
    !crate::host::on_wine() && !crate::host::is_uma_if_ready()
}

fn starts_at(budget: u64, target: u64) -> u64 {
    budget - budget.saturating_sub(target) / 2
}

pub(crate) struct Home {
    pageable: ID3D12Pageable,
    bytes: u64,
    used: AtomicU64,
    away: AtomicBool,
}

struct Tracked<T> {
    texture: T,
    twin_of: Option<Weak<HostTexture>>,
}

impl Tracked<Arc<HostTexture>> {
    fn done_with(&self) -> bool {
        match &self.twin_of {
            None => self.texture.in_no_layout(),
            Some(depth) => depth.upgrade().is_none_or(|d| d.out_of_unordered_access()),
        }
    }
}

static TRACKED: Mutex<Vec<Tracked<Weak<HostTexture>>>> = Mutex::new(Vec::new());
static MOVING: Mutex<()> = Mutex::new(());
static AWAY: AtomicU64 = AtomicU64::new(0);
static OUT: AtomicU64 = AtomicU64::new(0);
static BACK: AtomicU64 = AtomicU64::new(0);
static BACK_US_MAX: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn away_bytes() -> u64 {
    AWAY.load(Relaxed)
}

impl Home {
    pub(crate) fn new(pageable: ID3D12Pageable, bytes: u64) -> Home {
        Home { pageable, bytes, used: AtomicU64::new(crate::host::moment()), away: AtomicBool::new(false) }
    }

    pub(crate) fn awake(&self) {
        if !may() {
            return;
        }
        crate::host::note_used(&self.used);
        fence(SeqCst);
        if self.away.load(SeqCst)
            && let Some(host) = crate::host::host_if_initialized()
        {
            self.bring_back(&host.device);
        }
    }

    fn bring_back(&self, device: &ID3D12Device) {
        let _moving = MOVING.lock().unwrap_or_else(|e| e.into_inner());
        if !self.away.load(SeqCst) {
            return;
        }
        let began = std::time::Instant::now();
        while let Err(e) = unsafe {
            device.MakeResident(&[Some(self.pageable.clone())])
        } {
            if !REFUSED.swap(true, Relaxed) {
                tracing::warn!(
                    "card memory: Windows had no room for a render target coming back ({e}): it is asked again, and no \
                     other leaves the card in this run"
                );
            }
            if began.elapsed().as_millis() >= RETURN_MOST_MS {
                crate::host::fail(format_args!("a render target could not be brought back to the card ({e})"));
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.away.store(false, SeqCst);
        AWAY.fetch_sub(self.bytes, Relaxed);
        BACK.fetch_add(1, Relaxed);
        BACK_US_MAX.fetch_max(began.elapsed().as_micros() as u64, Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn is_away(&self) -> bool {
        self.away.load(SeqCst)
    }

    fn idle(&self) -> bool {
        crate::host::long_ago(self.used.load(SeqCst), IDLE_MS, IDLE_FRAMES)
    }

    pub(crate) fn put_out(&self, device: &ID3D12Device, idle: impl Fn(&Home) -> bool) -> bool {
        let _moving = MOVING.lock().unwrap_or_else(|e| e.into_inner());
        if self.away.swap(true, SeqCst) {
            return false;
        }
        fence(SeqCst);
        if !idle(self) || unsafe { device.Evict(&[Some(self.pageable.clone())]) }.is_err() {
            self.away.store(false, SeqCst);
            return false;
        }
        AWAY.fetch_add(self.bytes, Relaxed);
        OUT.fetch_add(1, Relaxed);
        true
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if *self.away.get_mut() {
            AWAY.fetch_sub(self.bytes, Relaxed);
        }
    }
}

pub(crate) fn track(texture: &Arc<HostTexture>, twin_of: Option<&Arc<HostTexture>>) {
    if may() && texture.home().is_some_and(|h| h.bytes >= LEAST) {
        TRACKED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Tracked { texture: Arc::downgrade(texture), twin_of: twin_of.map(Arc::downgrade) });
    }
}

fn choose(mut idle: Vec<(u64, u64, usize)>, need: u64) -> Vec<usize> {
    let need = need.min(MOST_A_SWEEP);
    idle.sort_unstable_by_key(|&(used, ..)| used & 0xffff_ffff);
    let mut sum = 0;
    idle.into_iter()
        .take_while(|&(_, bytes, _)| {
            let go = sum < need;
            sum += bytes;
            go
        })
        .map(|(.., at)| at)
        .collect()
}

pub(crate) fn sweep(device: &ID3D12Device) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !crate::cardmem::over_target() || !on() || REFUSED.load(Relaxed) || !pages() {
        return;
    }
    let now = crate::host::now_ms();
    if now.saturating_sub(LAST.load(Relaxed)) < 1000 {
        return;
    }
    LAST.store(now, Relaxed);
    let Some(f) = crate::cardmem::figures() else { return };
    if f.used < starts_at(f.budget, f.target()) {
        return;
    }
    let room = crate::host::available_physical_ram().map_or(0, |ram| ram.saturating_sub(RAM_LEFT));
    let need = f.used.saturating_sub(f.target()).min(room);
    if need < LEAST {
        return;
    }
    let live = live();
    let idle = live
        .iter()
        .enumerate()
        .filter_map(|(at, t)| {
            let h = t.texture.home()?;
            (!h.away.load(Relaxed) && h.idle() && t.done_with()).then(|| (h.used.load(Relaxed), h.bytes, at))
        })
        .collect();
    for at in choose(idle, need) {
        if let Some(h) = live[at].texture.home() {
            h.put_out(device, Home::idle);
        }
    }
}

fn live() -> Vec<Tracked<Arc<HostTexture>>> {
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Vec::with_capacity(tracked.len());
    tracked.retain(|t| {
        let texture = t.texture.upgrade();
        texture.map(|texture| live.push(Tracked { texture, twin_of: t.twin_of.clone() })).is_some()
    });
    live
}

pub(crate) fn second() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if !(on() || OUT.load(Relaxed) != 0) || now.saturating_sub(LAST.load(Relaxed)) < 30_000 {
        return;
    }
    LAST.store(now, Relaxed);
    let (mut all, mut empty, mut kept, mut twins, mut twins_away) = ([0u64; 2], [0u64; 2], [0u64; 2], [0u64; 2], [0u64; 2]);
    for t in &live() {
        let Some(h) = t.texture.home() else { continue };
        let count = |to: &mut [u64; 2]| *to = [to[0] + 1, to[1] + h.bytes];
        count(&mut all);
        if t.twin_of.is_some() {
            count(&mut twins);
            if h.away.load(Relaxed) {
                count(&mut twins_away);
            }
        }
        if h.idle() {
            count(if t.done_with() { &mut empty } else { &mut kept });
        }
    }
    if all[0] == 0 {
        return;
    }
    tracing::info!(
        "render targets: {} of {} MB; unused for {} s and done with: {} of {} MB, of it out of the card's memory now {} MB; \
         unused as long but holding contents (never put out): {} of {} MB; since the start put out {}, brought back {}, \
         the longest return {} us; of all these depth twins: {} of {} MB, out now {} of {} MB",
        all[0], all[1] >> 20, IDLE_MS / 1000, empty[0], empty[1] >> 20, away_bytes() >> 20, kept[0], kept[1] >> 20,
        OUT.load(Relaxed), BACK.load(Relaxed), BACK_US_MAX.load(Relaxed),
        twins[0], twins[1] >> 20, twins_away[0], twins_away[1] >> 20,
    );
}

#[cfg(test)]
#[path = "evict_tests.rs"]
mod tests;
