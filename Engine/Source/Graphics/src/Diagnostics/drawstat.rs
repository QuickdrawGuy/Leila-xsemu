use crate::host::HostList;
use crate::pipeline::host::HostPipeline;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

const EVERY: u64 = 16;
const ROOM: usize = 512;
const NAMED: usize = 30;

type Pipe = D3D12_QUERY_DATA_PIPELINE_STATISTICS1;
const PIPE: usize = size_of::<Pipe>();

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = leila_core::switch::on("LEILA_DRAW_COUNTS");
        if asked {
            tracing::info!("draws counted by what they leave (LEILA_DRAW_COUNTS=1), one frame in {EVERY}; for measuring only");
        }
        asked
    })
}

fn able(host: &crate::host::Host) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
    let asked = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS9,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    asked.is_ok() && options.MeshShaderPipelineStatsSupported.as_bool()
}

struct Room {
    pipe: ID3D12QueryHeap,
    samples: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u8,
}
unsafe impl Send for Room {}

struct Drawn {
    name: String,
    direct: bool,
    depth: bool,
}

#[derive(Default)]
struct Inner {
    room: Option<Room>,
    draws: Vec<Drawn>,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct OnList(Mutex<Inner>);

impl OnList {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn reset(&self) {
        if !on() {
            return;
        }
        let mut i = self.inner();
        i.draws.clear();
        i.closed = false;
        if let Some(room) = i.room.take() {
            SPARE.lock().unwrap_or_else(|e| e.into_inner()).push(room);
        }
    }
}

static SPARE: Mutex<Vec<Room>> = Mutex::new(Vec::new());
static LOST: AtomicU64 = AtomicU64::new(0);

fn room() -> Option<Room> {
    if let Some(room) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop() {
        return Some(room);
    }
    static ABLE: OnceLock<bool> = OnceLock::new();
    let host = crate::host::host()?;
    if !*ABLE.get_or_init(|| {
        let able = able(host);
        if !able {
            tracing::warn!("LEILA_DRAW_COUNTS: this card does not count mesh programs, nothing is counted");
        }
        able
    }) {
        return None;
    }
    let device = &host.device;
    let (mut pipe, mut samples, mut back) = (None::<ID3D12QueryHeap>, None::<ID3D12QueryHeap>, None::<ID3D12Resource>);
    let mut at = std::ptr::null_mut();
    let heap = |kind| D3D12_QUERY_HEAP_DESC { Type: kind, Count: ROOM as u32, NodeMask: 0 };
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: (ROOM * (PIPE + 8)) as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    unsafe {
        device.CreateQueryHeap(&heap(D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1), &mut pipe).ok()?;
        device.CreateQueryHeap(&heap(D3D12_QUERY_HEAP_TYPE_OCCLUSION), &mut samples).ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
    }
    Some(Room { pipe: pipe?, samples: samples?, back: back?, at: at.cast() })
}

#[inline(always)]
pub(crate) fn around(list: &HostList, p: Option<&HostPipeline>, direct: bool, depth: bool, open: bool, issue: impl FnOnce()) {
    if !on() {
        issue();
        return;
    }
    let at = begin(list, p, direct, depth, open);
    issue();
    if let Some(at) = at {
        let i = list.drawstat.inner();
        if let Some(r) = &i.room {
            unsafe {
                list.list.EndQuery(&r.samples, D3D12_QUERY_TYPE_OCCLUSION, at);
                list.list.EndQuery(&r.pipe, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, at);
            }
        }
    }
}

#[cold]
fn begin(list: &HostList, p: Option<&HostPipeline>, direct: bool, depth: bool, open: bool) -> Option<u32> {
    let mut i = list.drawstat.inner();
    if i.draws.is_empty() && !crate::frame::current().is_multiple_of(EVERY) {
        return None;
    }
    if open || i.draws.len() == ROOM {
        LOST.fetch_add(1, Relaxed);
        return None;
    }
    if i.room.is_none() {
        i.room = room();
    }
    let r = i.room.as_ref()?;
    let at = i.draws.len() as u32;
    unsafe {
        list.list.BeginQuery(&r.pipe, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, at);
        list.list.BeginQuery(&r.samples, D3D12_QUERY_TYPE_OCCLUSION, at);
    }
    i.draws.push(Drawn { name: p.map_or_else(|| "?".to_owned(), |p| p.name.clone()), direct, depth });
    Some(at)
}

pub(crate) fn close(list: &HostList) {
    if !on() {
        return;
    }
    let mut i = list.drawstat.inner();
    let n = i.draws.len() as u32;
    let Some(r) = i.room.as_ref().filter(|_| n != 0) else { return };
    unsafe {
        list.list.ResolveQueryData(&r.pipe, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, 0, n, &r.back, 0);
        list.list.ResolveQueryData(&r.samples, D3D12_QUERY_TYPE_OCCLUSION, 0, n, &r.back, (ROOM * PIPE) as u64);
    }
    i.closed = true;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Left {
    Something,
    NothingRan,
    NoTriangle,
    AllCut,
    NoSample,
}

fn left(p: &Pipe, samples: u64) -> Left {
    if samples != 0 {
        Left::Something
    } else if p.VSInvocations == 0 && p.MSInvocations == 0 {
        Left::NothingRan
    } else if p.CInvocations == 0 {
        Left::NoTriangle
    } else if p.CPrimitives == 0 {
        Left::AllCut
    } else {
        Left::NoSample
    }
}

#[derive(Default, Clone, Copy)]
struct Sum {
    draws: u64,
    left: [u64; 5],
    ran: [u64; 7],
    vain: [u64; 2],
}

impl Sum {
    fn add(&mut self, p: &Pipe, samples: u64) {
        let how = left(p, samples);
        self.draws += 1;
        self.left[how as usize] += 1;
        let ran =
            [p.MSInvocations, p.MSPrimitives, p.VSInvocations, p.CInvocations, p.CPrimitives, p.PSInvocations, samples];
        for (s, n) in self.ran.iter_mut().zip(ran) {
            *s += n;
        }
        if how != Left::Something {
            self.vain[0] += p.MSInvocations;
            self.vain[1] += p.VSInvocations;
        }
    }

    fn text(&self, frames: f64) -> String {
        let f = |n: u64| n as f64 / frames;
        format!(
            "{:.1} draws, {:.1} left a sample; nothing: {:.1} nothing ran, {:.1} no triangle, {:.1} all cut away, {:.1} no sample passed; \
             mesh threads {:.0} ({:.0} for nothing), mesh triangles {:.0}, vertices {:.0} ({:.0} for nothing), triangles in {:.0} \
             out {:.0}, pixels {:.0}, samples {:.0}",
            f(self.draws),
            f(self.left[0]),
            f(self.left[1]),
            f(self.left[2]),
            f(self.left[3]),
            f(self.left[4]),
            f(self.ran[0]),
            f(self.vain[0]),
            f(self.ran[1]),
            f(self.ran[2]),
            f(self.vain[1]),
            f(self.ran[3]),
            f(self.ran[4]),
            f(self.ran[5]),
            f(self.ran[6]),
        )
    }
}

static SUMS: Mutex<Option<HashMap<(String, bool, bool), Sum>>> = Mutex::new(None);
static FRAMES: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);

pub(crate) fn landed(list: &HostList) {
    if !on() {
        return;
    }
    let i = list.drawstat.inner();
    let Some(r) = i.room.as_ref().filter(|_| i.closed) else { return };
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let sums = sums.get_or_insert_with(Default::default);
    for (k, d) in i.draws.iter().enumerate() {
        let (p, samples) = unsafe {
            (r.at.add(k * PIPE).cast::<Pipe>().read_unaligned(), r.at.add(ROOM * PIPE + 8 * k).cast::<u64>().read_unaligned())
        };
        sums.entry((d.name.clone(), d.direct, d.depth)).or_default().add(&p, samples);
    }
}

pub(crate) fn frame() {
    if on() && crate::frame::current().is_multiple_of(EVERY) {
        FRAMES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(crate::frame::current());
    }
}

pub(crate) fn report() {
    if !on() {
        return;
    }
    let frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner()).take().map_or(0, |f| f.len()).max(1) as f64;
    let Some(sums) = SUMS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    for (direct, depth) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut all = Sum::default();
        for (_, s) in sums.iter().filter(|(k, _)| (k.1, k.2) == (direct, depth)) {
            all.draws += s.draws;
            all.left.iter_mut().zip(s.left).for_each(|(a, b)| *a += b);
            all.ran.iter_mut().zip(s.ran).for_each(|(a, b)| *a += b);
            all.vain.iter_mut().zip(s.vain).for_each(|(a, b)| *a += b);
        }
        tracing::info!(
            "draw counts, a counted frame ({frames:.0} of them, {} draws not counted): counts by {}, {} depth: {}",
            LOST.load(Relaxed),
            if direct { "the list call" } else { "the card" },
            if depth { "with" } else { "without" },
            all.text(frames)
        );
    }
    let mut rows: Vec<_> = sums.into_iter().collect();
    rows.sort_by_key(|(_, s)| std::cmp::Reverse(s.draws - s.left[0]));
    for ((name, direct, _), s) in rows.iter().take(NAMED).filter(|(_, s)| s.draws != s.left[0]) {
        tracing::info!("draw counts, {} {name}: {}", if *direct { "list call" } else { "card" }, s.text(frames));
    }
    LOST.store(0, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_that_left_nothing_says_why() {
        let p = |ms, ci, cp| Pipe { MSInvocations: ms, CInvocations: ci, CPrimitives: cp, ..Default::default() };
        assert_eq!(left(&p(32, 128, 9), 4), Left::Something);
        assert_eq!(left(&p(0, 0, 0), 0), Left::NothingRan);
        assert_eq!(left(&p(32, 0, 0), 0), Left::NoTriangle);
        assert_eq!(left(&p(32, 128, 0), 0), Left::AllCut);
        assert_eq!(left(&p(32, 128, 9), 0), Left::NoSample);
        let mut s = Sum::default();
        s.add(&p(32, 128, 9), 4);
        s.add(&p(64, 128, 9), 0);
        assert_eq!((s.draws, s.left, s.vain[0]), (2, [1, 0, 0, 0, 1], 64));
    }
}
