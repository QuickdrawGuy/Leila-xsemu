use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::texevents::Hosted;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = leila_core::switch::on("LEILA_CARD_RETURN");
        let on = asked && crate::evict::pages() && crate::queues::async_compute();
        if asked {
            tracing::info!(
                on,
                "card memory: streamed textures the system moved into the PC's memory come back while there is room \
                 (LEILA_CARD_RETURN; needs a card with memory of its own and LEILA_ASYNC_COMPUTE)"
            );
        }
        on
    })
}

const OUT: u64 = 192 << 20;
const ROOM: u64 = 384 << 20;
const HOLDS_MS: u64 = 10_000;
const QUIET_FRAMES: u64 = 600;
pub(crate) const LOOK_MS: u64 = 3_000;
pub(crate) const LOOK_BYTES: u64 = 64 << 20;
const TRIES: u32 = 3;
const AGAIN_MS: u64 = 60_000;
const GAIN: u64 = 32 << 20;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub(crate) now: u64,
    pub(crate) frame: u64,
    pub(crate) out: Option<u64>,
    pub(crate) room: Option<u64>,
    pub(crate) play: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Went {
    Back,
    Nothing,
    Last,
}

#[derive(Default)]
pub(crate) struct Rule {
    since: Option<u64>,
    over: Option<u64>,
    tries: u32,
    wait: u64,
    before: Option<u64>,
}

impl Rule {
    pub(crate) fn begins(&mut self, l: Look) -> bool {
        if l.room.is_none() {
            self.over = Some(l.frame);
        }
        let quiet = self.over.is_none_or(|at| l.frame >= at + QUIET_FRAMES);
        let due = l.out.is_some_and(|o| o >= OUT) && l.room.is_some_and(|r| r >= ROOM) && l.play && quiet;
        if !due || self.tries >= TRIES || l.now < self.wait || self.before.is_some() {
            self.since = None;
            return false;
        }
        if l.now < *self.since.get_or_insert(l.now) + HOLDS_MS {
            return false;
        }
        self.since = None;
        self.before = l.out;
        true
    }

    pub(crate) fn ended(&mut self, now: u64, out: Option<u64>) -> Went {
        let before = self.before.take().unwrap_or(0);
        if out.is_some_and(|out| out + GAIN <= before) {
            self.tries = 0;
            return Went::Back;
        }
        self.wait = now + (AGAIN_MS << self.tries.min(3));
        self.tries += 1;
        if self.tries >= TRIES { Went::Last } else { Went::Nothing }
    }

    pub(crate) fn stop(&mut self) {
        (self.before, self.tries) = (None, TRIES);
    }

    pub(crate) fn stopped(&self) -> bool {
        self.tries >= TRIES
    }
}

static COUNTED: Mutex<(u64, Option<u64>)> = Mutex::new((0, None));

pub(crate) fn out(now: u64) -> (u64, Option<u64>) {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static ASKING: AtomicBool = AtomicBool::new(false);
    if now >= ASKED.load(Relaxed) + LOOK_MS && !ASKING.swap(true, Relaxed) {
        ASKED.store(now, Relaxed);
        let asked = std::thread::Builder::new().name("leila-card-out".into()).spawn(|| {
            let _free = crate::heaps::ResetOnDrop(&ASKING);
            let at = crate::host::now_ms();
            let out = crate::host::host_if_initialized().and_then(crate::cardroom::where_it_lies).map(|[_, pc]| pc);
            *COUNTED.lock().unwrap_or_else(|e| e.into_inner()) = (at, out);
        });
        if asked.is_err() {
            ASKING.store(false, Relaxed);
        }
    }
    *COUNTED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Sample {
    pub(crate) heap: usize,
    pub(crate) texture: ID3D12Resource,
    #[allow(dead_code)]
    pub(crate) of: Option<Arc<Hosted>>,
    pub(crate) part: u32,
    pub(crate) fresh: bool,
}

pub(crate) struct Answer {
    pub(crate) samples: Vec<Sample>,
    pub(crate) lies: Vec<Option<bool>>,
}

enum Work {
    Idle,
    Busy,
    Done(Answer),
}

static WORK: Mutex<Work> = Mutex::new(Work::Idle);
static DEAD: AtomicBool = AtomicBool::new(false);

fn work() -> std::sync::MutexGuard<'static, Work> {
    WORK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn dead() -> bool {
    DEAD.load(Relaxed)
}

pub(crate) fn answer() -> Option<Answer> {
    let mut work = work();
    match std::mem::replace(&mut *work, Work::Idle) {
        Work::Done(answer) => Some(answer),
        other => {
            *work = other;
            None
        }
    }
}

pub(crate) fn time(samples: Vec<Sample>) -> bool {
    {
        let mut work = work();
        if dead() || matches!(*work, Work::Busy) {
            return false;
        }
        *work = Work::Busy;
    }
    let started = std::thread::Builder::new().name("leila-card-return".into()).spawn(move || {
        static TIMER: Mutex<Option<Timer>> = Mutex::new(None);
        let mut timer = TIMER.lock().unwrap_or_else(|e| e.into_inner());
        let lies = crate::host::host_if_initialized().and_then(|host| {
            if timer.is_none() {
                *timer = Timer::new(&host.device).inspect_err(say_dead).ok();
            }
            let answer = timer.as_mut()?.ask(&samples);
            answer.inspect_err(say_dead).ok()
        });
        let Some(lies) = lies else {
            DEAD.store(true, Relaxed);
            std::mem::forget((samples, timer.take()));
            *work() = Work::Idle;
            return;
        };
        *work() = Work::Done(Answer { samples, lies });
    });
    if started.is_err() {
        DEAD.store(true, Relaxed);
        *work() = Work::Idle;
    }
    started.is_ok()
}

fn say_dead(e: &windows::core::Error) {
    tracing::warn!(error = %e, "card memory: heaps could not be timed: nothing is brought back in this run (LEILA_CARD_RETURN)");
}

const MOST: u64 = 1 << 20;
const LEAST: u64 = 128 << 10;
const BATCH: usize = 16;
const TURNS: usize = 3;
const PAUSE: Duration = Duration::from_millis(15);
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct Part {
    to: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    top: u32,
    bytes: u64,
}

fn cut(rows: u32, pitch: u32, part: u32) -> (u32, u32) {
    let most = (MOST / u64::from(pitch.max(1))).max(1) as u32;
    let read = rows.min(most);
    (read, (rows - read) / 4 * part.min(4))
}

fn part_of(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, part: u32) -> Option<Part> {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 {
        return None;
    }
    let mut to = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut total) = (0, 0);
    unsafe { device.GetCopyableFootprints(desc, 0, 1, 0, Some(&mut to), Some(&mut rows), None, Some(&mut total)) };
    if rows == 0 || total == u64::MAX {
        return None;
    }
    let tall = (to.Footprint.Height / rows).max(1);
    let (read, first) = cut(rows, to.Footprint.RowPitch, part);
    to.Footprint.Height = read * tall;
    let bytes = u64::from(read) * u64::from(to.Footprint.RowPitch);
    (bytes >= LEAST).then_some(Part { to, top: first * tall, bytes })
}

pub(crate) fn can_tell(host: &crate::host::Host, hosted: &Hosted) -> bool {
    hosted.rest() == D3D12_RESOURCE_STATE_COMMON && part_of(&host.device, hosted.desc(), 0).is_some()
}

fn lies(speed: f64, own: f64, bus: f64) -> Option<bool> {
    (speed > 0.0 && bus > 0.0 && own >= 2.0 * bus).then(|| speed * speed >= own * bus)
}

fn texture_desc(width: u64, height: u32) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    }
}

pub(crate) fn new_heap(host: &crate::host::Host) -> Option<(usize, ID3D12Resource)> {
    let block = crate::texheap::block_size();
    let desc = texture_desc(4096, u32::try_from(block / 2 / (4 * 4096)).ok()?);
    let texture = crate::texheap::texture(host, &desc, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let heap = crate::texheap::heap_of(&texture);
    (heap != 0 && crate::texheap::used_in(heap) != 0).then_some((heap, texture))
}

struct Timer {
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    stamps: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: usize,
    fence: ID3D12Fence,
    sent: u64,
    own: ID3D12Resource,
    bus: ID3D12Resource,
    to: ID3D12Resource,
    ticks: f64,
}

const STAMPS: usize = BATCH + 5;

fn transition(texture: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

impl Timer {
    fn new(device: &ID3D12Device) -> windows::core::Result<Timer> {
        let of = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let committed = |heap: &D3D12_HEAP_PROPERTIES, desc: &D3D12_RESOURCE_DESC, state| -> windows::core::Result<ID3D12Resource> {
            let mut made = None;
            unsafe { device.CreateCommittedResource(heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)? };
            made.ok_or_else(windows::core::Error::empty)
        };
        let buffer = |size| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        unsafe {
            let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &alloc, None)?;
            list.Close()?;
            let mut stamps = None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: STAMPS as u32, NodeMask: 0 }, &mut stamps)?;
            let back = committed(&of(D3D12_HEAP_TYPE_READBACK), &buffer(8 * STAMPS as u64), D3D12_RESOURCE_STATE_COPY_DEST)?;
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at))?;
            let desc = texture_desc(512, 512);
            let mut heap: Option<ID3D12Heap> = None;
            let flags = D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
            device.CreateHeap(&D3D12_HEAP_DESC { SizeInBytes: 2 << 20, Properties: of(D3D12_HEAP_TYPE_DEFAULT), Alignment: 0, Flags: flags }, &mut heap)?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            crate::residency::rank_with_targets(device, &heap);
            let mut own = None;
            device.CreatePlacedResource(&heap, 0, &desc, D3D12_RESOURCE_STATE_COPY_SOURCE, None, &mut own)?;
            let pc = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            Ok(Timer {
                ticks: queue.GetTimestampFrequency()?.max(1) as f64,
                queue,
                alloc,
                list,
                stamps: stamps.ok_or_else(windows::core::Error::empty)?,
                back,
                at: at as usize,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                sent: 0,
                own: own.ok_or_else(windows::core::Error::empty)?,
                bus: committed(&pc, &desc, D3D12_RESOURCE_STATE_COPY_SOURCE)?,
                to: committed(&of(D3D12_HEAP_TYPE_DEFAULT), &buffer(MOST + (256 << 10)), D3D12_RESOURCE_STATE_COPY_DEST)?,
            })
        }
    }

    fn ask(&mut self, samples: &[Sample]) -> windows::core::Result<Vec<Option<bool>>> {
        let device: ID3D12Device = unsafe {
            let mut device = None;
            self.queue.GetDevice(&mut device)?;
            device.ok_or_else(windows::core::Error::empty)?
        };
        let parts: Vec<Option<Part>> = samples.iter().map(|s| part_of(&device, &unsafe { s.texture.GetDesc() }, s.part)).collect();
        let whole = part_of(&device, &texture_desc(512, 512), 0).ok_or_else(windows::core::Error::empty)?;
        let mut best = vec![0f64; samples.len()];
        let (mut own, mut bus) = (0f64, 0f64);
        let told: Vec<usize> = (0..samples.len()).filter(|&i| parts[i].is_some()).collect();
        for turn in 0..TURNS {
            for batch in told.chunks(BATCH) {
                let mut reads = vec![(&self.own, whole), (&self.bus, whole)];
                reads.extend(batch.iter().filter_map(|&i| parts[i].map(|p| (&samples[i].texture, p))));
                reads.extend([(&self.own, whole), (&self.bus, whole)]);
                let turned: Vec<&ID3D12Resource> = batch.iter().filter(|&&i| samples[i].fresh).map(|&i| &samples[i].texture).collect();
                let paces = self.run(&reads, &turned)?;
                let last = paces.len();
                own = own.max(paces[0]).max(paces[last - 2]);
                bus = bus.max(paces[1]).max(paces[last - 1]);
                for (&i, pace) in batch.iter().zip(&paces[2..]) {
                    best[i] = best[i].max(*pace);
                }
                self.sent += 1;
                std::thread::sleep(PAUSE);
            }
            if turn + 1 < TURNS {
                std::thread::sleep(PAUSE);
            }
        }
        tracing::debug!("card memory: heaps timed (LEILA_CARD_RETURN): the card's at {own:.1} GB/s, the PC's at {bus:.1}, {best:?}");
        Ok(best.into_iter().map(|b| lies(b, own, bus)).collect())
    }

    fn run(&self, reads: &[(&ID3D12Resource, Part)], turned: &[&ID3D12Resource]) -> windows::core::Result<Vec<f64>> {
        let (into, from) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
        unsafe {
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, None)?;
            let before: Vec<_> = turned.iter().map(|t| transition(t, into, from)).collect();
            let after: Vec<_> = turned.iter().map(|t| transition(t, from, into)).collect();
            if !before.is_empty() {
                self.list.ResourceBarrier(&before);
            }
            self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for (n, (texture, part)) in reads.iter().enumerate() {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.to),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: part.to },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(*texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let size = part.to.Footprint;
                let what = D3D12_BOX { left: 0, top: part.top, front: 0, right: size.Width, bottom: part.top + size.Height, back: 1 };
                self.list.CopyTextureRegion(&to, 0, 0, 0, &source, Some(&what));
                self.list.ResourceBarrier(&[transition(&self.to, into, from)]);
                self.list.ResourceBarrier(&[transition(&self.to, from, into)]);
                self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, n as u32 + 1);
            }
            if !after.is_empty() {
                self.list.ResourceBarrier(&after);
            }
            self.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, reads.len() as u32 + 1, &self.back, 0);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            let number = self.sent + 1;
            self.queue.Signal(&self.fence, number)?;
            let began = Instant::now();
            while self.fence.GetCompletedValue() < number {
                if began.elapsed() > PATIENCE {
                    return Err(windows::Win32::Foundation::E_ABORT.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            device_lives(&self.queue)?;
            let stamps = std::slice::from_raw_parts(self.at as *const u64, reads.len() + 1);
            Ok(reads.iter().zip(stamps.windows(2)).map(|((_, part), pair)| pace(part.bytes, pair[0], pair[1], self.ticks)).collect())
        }
    }
}

fn device_lives(queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
    let mut device: Option<ID3D12Device> = None;
    unsafe {
        queue.GetDevice(&mut device)?;
        device.map_or(Ok(()), |d| d.GetDeviceRemovedReason())
    }
}

fn pace(bytes: u64, from: u64, to: u64, ticks: f64) -> f64 {
    if to > from { bytes as f64 / 1e9 / ((to - from) as f64 / ticks) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn look(now: u64, out: u64, room: Option<u64>) -> Look {
        Look { now, frame: now / 50, out: Some(out), room, play: true }
    }

    fn first(rule: &mut Rule, from: u64, until: u64, of: impl Fn(u64) -> Look) -> Option<u64> {
        (from..until).step_by(1000).find(|&now| rule.begins(of(now)))
    }

    #[test]
    fn a_round_begins_once_both_held_for_ten_seconds() {
        let begins = |out, room| first(&mut Rule::default(), 0, 60_000, |now| look(now, out, room));
        assert_eq!(begins(512 * MB, Some(1900 * MB)), Some(HOLDS_MS));
        assert_eq!(begins(191 * MB, Some(1900 * MB)), None, "little is out");
        assert_eq!(begins(512 * MB, Some(383 * MB)), None, "little is free");
        assert_eq!(begins(512 * MB, None), None, "a full card");
        let menu = |now| Look { play: !(7_000..9_000).contains(&now), ..look(now, 512 * MB, Some(900 * MB)) };
        assert_eq!(first(&mut Rule::default(), 0, 60_000, menu), Some(9_000 + HOLDS_MS));
        let unknown = |now| Look { out: None, ..look(now, 0, Some(900 * MB)) };
        assert_eq!(first(&mut Rule::default(), 0, 60_000, unknown), None);
    }

    #[test]
    fn it_waits_after_the_card_was_full() {
        let full = |now| look(now, 512 * MB, (now > 5_000).then_some(900 * MB));
        assert_eq!(first(&mut Rule::default(), 0, 120_000, full), Some(5_000 + 30_000 + HOLDS_MS));
    }

    #[test]
    fn rounds_that_bring_nothing_back_come_to_an_end() {
        let mut rule = Rule::default();
        let (mut now, mut begun) = (0, Vec::new());
        while let Some(at) = first(&mut rule, now, now + 3_600_000, |now| look(now, 512 * MB, Some(900 * MB))) {
            begun.push(at);
            assert!(!rule.begins(look(at + 1, 512 * MB, Some(900 * MB))), "one round at a time");
            now = at + 20_000;
            let went = rule.ended(now, Some(500 * MB));
            assert_eq!(went, if begun.len() == 3 { Went::Last } else { Went::Nothing });
        }
        assert_eq!(begun.len(), 3);
        assert!(begun[1] - begun[0] >= AGAIN_MS && begun[2] - begun[1] >= 2 * AGAIN_MS);
        assert!(rule.stopped());
    }

    #[test]
    fn a_round_that_brought_some_back_counts_afresh() {
        let mut rule = Rule::default();
        for round in 0..8u64 {
            let from = round * 1_000_000;
            assert!(first(&mut rule, from, from + 900_000, |now| look(now, 512 * MB, Some(900 * MB))).is_some());
            let out = if round % 2 == 0 { 512 * MB } else { 300 * MB };
            assert_eq!(rule.ended(from + 900_000, Some(out)), if round % 2 == 0 { Went::Nothing } else { Went::Back });
        }
        rule.stop();
        assert!(rule.stopped() && !rule.begins(look(90_000_000, 512 * MB, Some(900 * MB))));
    }

    #[test]
    fn the_nearer_of_the_two_paces_tells() {
        assert_eq!(lies(40.0, 45.0, 6.0), Some(true));
        assert_eq!(lies(6.0, 45.0, 6.0), Some(false));
        assert_eq!(lies(20.0, 45.0, 6.0), Some(true));
        assert_eq!(lies(9.0, 11.0, 6.0), None, "a card that reads both alike");
        assert_eq!(lies(0.0, 45.0, 6.0), None);
        assert_eq!(pace(1_000_000, 10, 10, 1e9), 0.0);
        assert!((pace(1_000_000, 0, 100_000, 1e9) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn a_large_texture_is_read_in_its_first_middle_and_last_rows() {
        assert_eq!(cut(4096, 4 * 4096, 0), (64, 0));
        assert_eq!(cut(4096, 4 * 4096, 4), (64, 4032));
        let (read, first) = cut(4096, 4 * 4096, 2);
        assert!(first > 0 && first + read < 4096);
        assert_eq!(cut(128, 1024, 4), (128, 0), "all of a small one");
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn a_texture_in_the_pcs_memory_is_told_from_one_on_the_card() {
        let host = crate::host::host().expect("D3D12 host");
        let make = |heap: D3D12_HEAP_PROPERTIES, fresh: bool| {
            let mut made = None;
            let state = if fresh { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_COMMON };
            unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &texture_desc(1024, 1024), state, None, &mut made) }.expect("a texture");
            Sample { heap: 0, texture: made.expect("a texture"), of: None, part: 2, fresh }
        };
        let own = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let pc = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let samples: Vec<Sample> = (0..40).map(|i| make(if i % 3 == 0 { pc } else { own }, i % 2 == 0)).collect();
        let mut timer = Timer::new(&host.device).expect("a timer");
        for _ in 0..2 {
            let lies = timer.ask(&samples).expect("an answer");
            if lies.contains(&None) {
                println!("this card reads both memories alike: nothing is told");
                return;
            }
            assert!(lies.iter().enumerate().all(|(i, l)| *l == Some(i % 3 != 0)), "{lies:?}");
        }
    }
}
