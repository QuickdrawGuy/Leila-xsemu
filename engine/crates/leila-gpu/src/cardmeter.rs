use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Sync,
    Check,
    Lists,
    Pipeline,
    Own(Own),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Own {
    Prelude = 0,
    Dlss = 1,
}

const OWNS: usize = 2;
const OWN_NAMES: [&str; OWNS] = [
    "preludes ahead of the title's lists (lists of their own)",
    "DLSS evaluation (inside the title's lists)",
];

const PASS_NAMES: [&str; 5] = [
    "compute only",
    "draws (vertex/pixel), no compute",
    "mesh draws, no compute",
    "compute and draws mixed",
    "no pipeline (copies, clears, barriers)",
];

fn pass_class<'a>(names: impl IntoIterator<Item = &'a String>) -> usize {
    let (mut compute, mut mesh, mut draw) = (false, false, false);
    for n in names {
        if n.contains("compute") {
            compute = true;
        }
        if n.contains("mesh") || n.contains("amplification") {
            mesh = true;
        } else if n.contains("vertex") || n.contains("pixel") {
            draw = true;
        }
    }
    match (compute, mesh, draw) {
        (false, false, false) => 4,
        (true, false, false) => 0,
        (false, false, true) => 1,
        (false, true, _) => 2,
        (true, _, _) => 3,
    }
}

pub(crate) fn times() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var_os("LEILA_CARD_TIMES").is_some_and(|v| v == "1"))
}

fn union_ticks(spans: &mut [(u64, u64)]) -> (u64, u64) {
    spans.sort_unstable();
    let (mut busy, mut open): (u64, Option<(u64, u64)>) = (0, None);
    let mut range = (u64::MAX, 0);
    for &(b, e) in spans.iter() {
        if e <= b {
            continue;
        }
        range = (range.0.min(b), range.1.max(e));
        open = match open {
            Some((ob, oe)) if b <= oe => Some((ob, oe.max(e))),
            Some((ob, oe)) => {
                busy += oe - ob;
                Some((b, e))
            }
            None => Some((b, e)),
        };
    }
    if let Some((ob, oe)) = open {
        busy += oe - ob;
    }
    (busy, range.1.saturating_sub(range.0))
}

#[derive(Default)]
struct Times {
    own: [(u64, u64); OWNS],
    pass: [(u64, u64); 5],
    busy: u64,
    spanned: u64,
    frames: u64,
}

static TOTALS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static TAKEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

static READ_UPTO: AtomicU64 = AtomicU64::new(0);

pub(crate) fn totals() -> ([u64; 6], u64) {
    (
        std::array::from_fn(|i| crate::host::total(&TOTALS[i], &TAKEN[i])),
        READ_UPTO.load(Relaxed),
    )
}

fn pairs() -> u32 {
    if pipelines() { 262_144 } else { 32_768 }
}
const AFTER: std::time::Duration = std::time::Duration::from_millis(1000);

#[derive(Clone, Copy)]
pub(crate) struct Span(u32);

impl Span {
    pub(crate) const NONE: Span = Span(u32::MAX);
    pub(crate) fn raw(self) -> u32 {
        self.0
    }
    pub(crate) fn from_raw(raw: u32) -> Span {
        Span(raw)
    }
}

struct Meter {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    mapped: usize,
    frequency: u64,
    next: u32,
    pending: std::collections::VecDeque<(u32, Kind, std::time::Instant, u64)>,
    names: std::collections::HashMap<u32, String>,
    by_name: std::collections::HashMap<String, (u64, u64)>,
    by_pipeline: std::collections::HashMap<String, (u64, u64, u64)>,
    cmds: std::collections::HashMap<u32, u32>,
    pipe_frames: u64,
    frames: u64,
    classes: std::collections::HashMap<u32, u8>,
    times: Times,
    seen: Vec<(u64, u64)>,
    stats: Option<(ID3D12QueryHeap, ID3D12Resource, usize)>,
    stats_open: std::collections::HashSet<u32>,
    stats_wanted: std::collections::HashSet<u32>,
    pixels_by_pipeline: std::collections::HashMap<String, (u64, u64)>,
}

unsafe impl Send for Meter {}

static METER: Mutex<Option<Option<Meter>>> = Mutex::new(None);

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("LEILA_CARD_METER") {
        Some(v) => v != "0",
        None => true,
    })
}

fn make() -> Option<Meter> {
    let host = crate::host::host()?;
    let device = &host.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pairs()) * 16,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: pairs() * 2, NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        let (heap, back) = (heap?, back?);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).ok()?;
        let frequency = host.timestamp_frequency();
        if mapped.is_null() || frequency == 0 {
            return None;
        }
        tracing::info!(
            "the card's time is measured by kind of list, a timestamp where each list begins and ends (LEILA_CARD_METER=0: not)"
        );
        let stats = if pixels() { make_stats(device) } else { None };
        if pixels() {
            tracing::info!(
                made = stats.is_some(),
                "LEILA_CARD_METER_PIXELS=1: pixel shader invocations and rasterized primitives by pipeline"
            );
        }
        Some(Meter {
            stats,
            stats_open: Default::default(),
            stats_wanted: Default::default(),
            pixels_by_pipeline: Default::default(),
            heap,
            back,
            mapped: mapped as usize,
            frequency,
            next: 0,
            pending: Default::default(),
            names: Default::default(),
            by_name: Default::default(),
            by_pipeline: Default::default(),
            frames: 0,
            classes: Default::default(),
            times: Times::default(),
            seen: vec![(0, 0); pairs() as usize],
            cmds: Default::default(),
            pipe_frames: 0,
        })
    }
}

fn make_stats(device: &ID3D12Device) -> Option<(ID3D12QueryHeap, ID3D12Resource, usize)> {
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pairs()) * STATS_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, Count: pairs(), NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        let (heap, back) = (heap?, back?);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).ok()?;
        (!mapped.is_null()).then_some((heap, back, mapped as usize))
    }
}

pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [sync_us, syncs, check_us, checks, lists_us, lists] =
        [0, 1, 2, 3, 4, 5].map(|i| crate::host::take(&TOTALS[i], &TAKEN[i]));
    let ms = |us: u64| us as f64 / 1e3 / frames;
    tracing::info!(
        "the card's time per frame by kind of list (card meter, read a second after the frames): {:.1} ms in the title's \
         {:.0} lists and our present copies, {:.1} ms in {:.0} of our lists that bring the card's copies up to date, \
         {:.1} ms in {:.0} of our compare lists",
        ms(lists_us),
        lists as f64 / frames,
        ms(sync_us),
        syncs as f64 / frames,
        ms(check_us),
        checks as f64 / frames
    );
}

pub(crate) fn begin(list: &ID3D12GraphicsCommandList, kind: Kind) -> Span {
    if !on() || matches!(kind, Kind::Own(_)) && !times() {
        return Span::NONE;
    }
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = meter.get_or_insert_with(make) else {
        return Span::NONE;
    };
    if m.pending.len() as u32 >= pairs() - 64 {
        if matches!(kind, Kind::Pipeline) {
            DROPPED.fetch_add(1, Relaxed);
        }
        return Span::NONE;
    }
    let pair = m.next;
    m.next = (m.next + 1) % pairs();
    m.pending.push_back((pair, kind, std::time::Instant::now(), crate::queue::presented()));
    unsafe { list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, pair * 2) };
    Span(pair)
}

pub(crate) fn end(list: &ID3D12GraphicsCommandList, span: Span) {
    if span.0 == u32::MAX {
        return;
    }
    let meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_ref() else {
        return;
    };
    unsafe {
        list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2 + 1);
        list.ResolveQueryData(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2, 2, &m.back, u64::from(span.0) * 16);
    }
}

pub(crate) fn pipelines() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var_os("LEILA_CARD_METER_PIPELINES").is_some_and(|v| v == "1"))
}

pub(crate) fn begin_named(list: &ID3D12GraphicsCommandList, name: &str) -> Span {
    let span = begin(list, Kind::Pipeline);
    if span.0 != u32::MAX {
        let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Some(m)) = meter.as_mut() {
            m.names.insert(span.0, name.to_owned());
            if name.contains("pixel")
                && let Some(stats) = m.stats.as_ref()
                && unsafe { list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT
            {
                unsafe { list.BeginQuery(&stats.0, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, span.0) };
                m.stats_open.insert(span.0);
            }
        }
    }
    span
}

pub(crate) fn end_pipeline(list: &ID3D12GraphicsCommandList, span: Span, cmds: u32) {
    if span.0 == u32::MAX {
        return;
    }
    end(list, span);
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(m)) = meter.as_mut() {
        m.cmds.insert(span.0, cmds);
        if m.stats_open.remove(&span.0)
            && let Some(stats) = m.stats.as_ref()
        {
            unsafe {
                list.EndQuery(&stats.0, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, span.0);
                list.ResolveQueryData(
                    &stats.0,
                    D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
                    span.0,
                    1,
                    &stats.1,
                    u64::from(span.0) * STATS_BYTES,
                );
            }
            m.stats_wanted.insert(span.0);
        }
    }
}

const STATS_BYTES: u64 = std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64;

pub(crate) fn pixels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| pipelines() && crate::switch::on("LEILA_CARD_METER_PIXELS"))
}

fn pixel_counts(s: &D3D12_QUERY_DATA_PIPELINE_STATISTICS) -> (u64, u64) {
    (s.PSInvocations, s.CPrimitives)
}

static DROPPED: AtomicU64 = AtomicU64::new(0);

static PROGRAMS: Mutex<Option<std::collections::HashMap<String, String>>> = Mutex::new(None);

fn program_name(bytes: &[u8]) -> Option<String> {
    const END: &[u8] = b"_Wrapped";
    let at = bytes.windows(END.len()).position(|w| w == END)?;
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = at;
    while start > 0 && ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut name = std::str::from_utf8(&bytes[start..at]).ok()?;
    if let Some((head, tail)) = name.rsplit_once('_')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_hexdigit())
    {
        name = head;
    }
    (!name.is_empty()).then(|| name.to_owned())
}

pub(crate) fn name_shader(hash: &str, bytes: &[u8]) {
    if !pipelines() {
        return;
    }
    if let Some(name) = program_name(bytes) {
        PROGRAMS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(hash.to_owned(), name);
    }
}

fn named_pipeline(pipeline: &str, programs: &std::collections::HashMap<String, String>) -> (String, String) {
    let mut lead = None;
    let mut rest = Vec::new();
    for part in pipeline.trim_matches(|c| c == '[' || c == ']').split(", ") {
        let Some((stage, hash)) = part.split_once(' ') else { continue };
        let hash = hash.trim_end_matches("-mask");
        let name = programs.get(hash).cloned().unwrap_or_else(|| "?".to_owned());
        if stage == "compute" || stage == "pixel" {
            lead = Some(name);
        } else {
            rest.push(name);
        }
    }
    let lead = lead.or_else(|| rest.first().cloned()).unwrap_or_else(|| "?".to_owned());
    let all = std::iter::once(lead.clone()).chain(rest.into_iter().filter(|r| *r != lead)).collect::<Vec<_>>().join(" + ");
    (lead, all)
}

fn pipeline_report(table: std::collections::HashMap<String, (u64, u64, u64)>, frames: f64) {
    let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut rows: Vec<(String, (u64, u64, u64))> = table.into_iter().collect();
    rows.sort_by_key(|&(_, (_, us, _))| std::cmp::Reverse(us));
    let all: u64 = rows.iter().map(|&(_, (_, us, _))| us).sum();
    let cmds: u64 = rows.iter().map(|&(_, (_, _, c))| c).sum();
    tracing::info!(
        "card pipelines over {frames:.0} frames (LEILA_CARD_METER_PIPELINES): {:.1} ms a frame in {:.0} bindings of {} pipelines, \
         {:.0} draws and dispatches a frame; pairs left untimed (ring full) since the start: {}",
        all as f64 / 1e3 / frames,
        rows.iter().map(|&(_, (n, ..))| n).sum::<u64>() as f64 / frames,
        rows.len(),
        cmds as f64 / frames,
        DROPPED.load(Relaxed)
    );
    let mut by_program: std::collections::HashMap<String, (u64, u64, u64, usize)> = Default::default();
    for (rank, (pipeline, (n, us, c))) in rows.iter().enumerate() {
        let (lead, names) = named_pipeline(pipeline, &programs);
        let e = by_program.entry(lead).or_default();
        e.0 += n;
        e.1 += us;
        e.2 += c;
        e.3 += 1;
        if rank < 60 {
            tracing::info!(
                "  card pipeline {:6.2} ms a frame, {:7.1} bindings {:7.1} draws/dispatches a frame: {names} {pipeline}",
                *us as f64 / 1e3 / frames,
                *n as f64 / frames,
                *c as f64 / frames
            );
        }
    }
    let mut by_program: Vec<_> = by_program.into_iter().collect();
    by_program.sort_by_key(|(_, (_, us, ..))| std::cmp::Reverse(*us));
    for (name, (n, us, c, pipelines)) in by_program.into_iter().take(40) {
        tracing::info!(
            "  card program {:6.2} ms a frame, {:7.1} bindings {:7.1} draws/dispatches a frame, {pipelines} pipelines: {name}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            c as f64 / frames
        );
    }
}

fn pixels_by_program(
    table: std::collections::HashMap<String, (u64, u64)>,
    programs: &std::collections::HashMap<String, String>,
) -> Vec<(String, (u64, u64))> {
    let mut by: std::collections::HashMap<String, (u64, u64)> = Default::default();
    for (pipeline, (ps, prims)) in table {
        let e = by.entry(named_pipeline(&pipeline, programs).0).or_default();
        e.0 += ps;
        e.1 += prims;
    }
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn pixel_report(table: std::collections::HashMap<String, (u64, u64)>, frames: f64) {
    const SCREEN: f64 = 2560.0 * 1440.0;
    let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let rows = pixels_by_program(table, &programs);
    let all: u64 = rows.iter().map(|(_, (ps, _))| ps).sum();
    tracing::info!(
        "card pixels over {frames:.0} frames (LEILA_CARD_METER_PIXELS): {:.2} M pixel shader invocations a frame in draw \
         pipelines ({:.2} times a 2560x1440 screen); by program, the most first",
        all as f64 / 1e6 / frames,
        all as f64 / SCREEN / frames
    );
    for (name, (ps, prims)) in rows.into_iter().take(40) {
        tracing::info!(
            "  card pixels {:7.3} M a frame ({:5.2} screens), {:8.1} k primitives rasterized a frame: {name}",
            ps as f64 / 1e6 / frames,
            ps as f64 / SCREEN / frames,
            prims as f64 / 1e3 / frames
        );
    }
}

pub(crate) fn end_named(list: &ID3D12GraphicsCommandList, span: Span, names: &std::collections::BTreeSet<String>) {
    if span.0 == u32::MAX {
        return;
    }
    end(list, span);
    let name = name_of(names);
    let class = times().then(|| pass_class(names) as u8);
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(m)) = meter.as_mut() {
        m.names.insert(span.0, name);
        if let Some(class) = class {
            m.classes.insert(span.0, class);
        }
    }
}

fn name_of(names: &std::collections::BTreeSet<String>) -> String {
    let short = |n: &String| n.chars().take(60).collect::<String>();
    let mut first = names.iter();
    match (first.next(), first.next()) {
        (None, _) => "no pipeline (copies, clears, barriers)".to_string(),
        (Some(a), None) => format!("1 pipeline: {}", short(a)),
        (Some(a), Some(b)) => format!("{} pipelines: {} / {}", names.len(), short(a), short(b)),
    }
}

fn report(t: &Times) {
    let frames = t.frames.max(1) as f64;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let [sync_us, _, check_us, _, _, _] = totals_since();
    let titled: u64 = t.pass.iter().map(|p| p.0).sum();
    tracing::info!(
        "card times by class, ms per frame over {:.0} frames (LEILA_CARD_TIMES; the card's clock, read a second late): \
         busy {:.1} (the union of every timed list; {:.1} from the first timed list to the last of each read, the rest idle \
         or untimed), title's lists {:.1}, preludes {:.1}, sends and rehash {:.1}, compares {:.1}; inside the title's lists \
         DLSS {:.1}",
        frames,
        ms(t.busy),
        ms(t.spanned),
        ms(titled),
        ms(t.own[Own::Prelude as usize].0),
        ms(sync_us),
        ms(check_us),
        ms(t.own[Own::Dlss as usize].0),
    );
    for (i, name) in PASS_NAMES.iter().enumerate() {
        let (us, n) = t.pass[i];
        tracing::info!("  card times: title's lists, {name}: {:6.2} ms a frame in {:6.1} lists", ms(us), n as f64 / frames);
    }
    for (i, name) in OWN_NAMES.iter().enumerate() {
        let (us, n) = t.own[i];
        tracing::info!("  card times: {name}: {:6.2} ms a frame in {:6.1}", ms(us), n as f64 / frames);
    }
}

fn totals_since() -> [u64; 6] {
    static LAST: Mutex<[u64; 6]> = Mutex::new([0; 6]);
    let (now, _) = totals();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let out = std::array::from_fn(|i| now[i].saturating_sub(last[i]));
    *last = now;
    out
}

fn micros(begin: u64, end: u64, frequency: u64) -> u64 {
    if end <= begin || frequency == 0 {
        return 0;
    }
    ((end - begin) as u128 * 1_000_000 / frequency as u128).min(10_000_000) as u64
}

pub(crate) fn collect() {
    if !on() {
        return;
    }
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_mut() else {
        return;
    };
    let now = std::time::Instant::now();
    let timing = times();
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let mut hot = None;
    while let Some(&(pair, kind, at, _)) = m.pending.front() {
        if now.duration_since(at) < AFTER {
            break;
        }
        m.pending.pop_front();
        let (begin, end) = unsafe {
            let p = (m.mapped as *const u64).add(pair as usize * 2);
            (p.read_volatile(), p.add(1).read_volatile())
        };
        if std::mem::replace(&mut m.seen[pair as usize], (begin, end)) == (begin, end) {
            if matches!(kind, Kind::Pipeline) {
                m.cmds.remove(&pair);
                m.names.remove(&pair);
                m.stats_wanted.remove(&pair);
            }
            continue;
        }
        let us = micros(begin, end, m.frequency);
        if timing && !matches!(kind, Kind::Pipeline) && us > 0 {
            spans.push((begin, end));
        }
        match kind {
            Kind::Sync => {
                TOTALS[0].fetch_add(us, Relaxed);
                TOTALS[1].fetch_add(1, Relaxed);
            }
            Kind::Check => {
                TOTALS[2].fetch_add(us, Relaxed);
                TOTALS[3].fetch_add(1, Relaxed);
            }
            Kind::Own(own) => {
                let e = &mut m.times.own[own as usize];
                e.0 += us;
                e.1 += 1;
            }
            Kind::Lists => {
                TOTALS[4].fetch_add(us, Relaxed);
                TOTALS[5].fetch_add(1, Relaxed);
                if let Some(class) = m.classes.remove(&pair) {
                    let e = &mut m.times.pass[usize::from(class).min(4)];
                    e.0 += us;
                    e.1 += 1;
                }
                if let Some(name) = m.names.remove(&pair) {
                    let e = m.by_name.entry(name).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += us;
                }
            }
            Kind::Pipeline => {
                let cmds = m.cmds.remove(&pair).unwrap_or(0);
                let counts = match (m.stats_wanted.remove(&pair), m.stats.as_ref()) {
                    (true, Some(stats)) => {
                        let read = unsafe {
                            ((stats.2 as *const u8).add(pair as usize * STATS_BYTES as usize)
                                as *const D3D12_QUERY_DATA_PIPELINE_STATISTICS)
                                .read_volatile()
                        };
                        Some(pixel_counts(&read))
                    }
                    _ => None,
                };
                if let Some(name) = m.names.remove(&pair) {
                    if let Some((ps, prims)) = counts {
                        let e = m.pixels_by_pipeline.entry(name.clone()).or_insert((0, 0));
                        e.0 += ps;
                        e.1 += prims;
                    }
                    let e = m.by_pipeline.entry(name).or_insert((0, 0, 0));
                    e.0 += 1;
                    e.1 += us;
                    e.2 += u64::from(cmds);
                }
            }
        }
    }
    let upto = m.pending.front().map_or_else(crate::queue::presented, |&(.., present)| present);
    READ_UPTO.store(upto, Relaxed);
    if timing {
        let (busy, spanned) = union_ticks(&mut spans);
        m.times.busy += micros(0, busy, m.frequency);
        m.times.spanned += micros(0, spanned, m.frequency);
        m.times.frames += 1;
        if m.times.frames >= 600 {
            let t = std::mem::take(&mut m.times);
            report(&t);
            hot = Some(t.frames as f64);
        }
    }
    m.frames += 1;
    if m.frames >= 256 {
        let frames = m.frames as f64;
        let mut table: Vec<(String, (u64, u64))> = m.by_name.drain().collect();
        table.sort_by_key(|&(_, (_, us))| std::cmp::Reverse(us));
        let all: u64 = table.iter().map(|&(_, (_, us))| us).sum();
        tracing::info!(
            "card time of the title's lists by what they bind, per frame over {} frames: {:.1} ms in {:.0} lists of {} kinds; the largest follow",
            m.frames,
            all as f64 / 1e3 / frames,
            table.iter().map(|&(_, (n, _))| n).sum::<u64>() as f64 / frames,
            table.len()
        );
        for (name, (n, us)) in table.into_iter().take(24) {
            tracing::info!("  card {:6.2} ms a frame in {:5.1} lists: {name}", us as f64 / 1e3 / frames, n as f64 / frames);
        }
        m.frames = 0;
    }
    if pipelines() {
        m.pipe_frames += 1;
        if m.pipe_frames >= 600 {
            let frames = m.pipe_frames as f64;
            pipeline_report(std::mem::take(&mut m.by_pipeline), frames);
            if pixels() {
                pixel_report(std::mem::take(&mut m.pixels_by_pipeline), frames);
            }
            m.pipe_frames = 0;
        }
    }
    drop(meter);
    if let Some(frames) = hot {
        crate::shadow::hot_windows_report(frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_named_as_the_title_wrapped_it() {
        let mut bytes = b"\0junk\0CS_ShadowRenderTiledCascades_1a2b3c4d_Wrapped\0more".to_vec();
        assert_eq!(program_name(&bytes).as_deref(), Some("CS_ShadowRenderTiledCascades"));
        bytes = b"x PS_HeatHaze_Wrapped".to_vec();
        assert_eq!(program_name(&bytes).as_deref(), Some("PS_HeatHaze"));
        assert_eq!(program_name(b"no name here"), None);
        let programs: std::collections::HashMap<String, String> = [
            ("aa".to_string(), "MS_VS_TransformD".to_string()),
            ("bb".to_string(), "PS_DeferredTextured".to_string()),
            ("cc".to_string(), "CS_SkyView".to_string()),
        ]
        .into();
        assert_eq!(
            named_pipeline("[mesh aa, pixel bb-mask]", &programs),
            ("PS_DeferredTextured".to_string(), "PS_DeferredTextured + MS_VS_TransformD".to_string())
        );
        assert_eq!(named_pipeline("[compute cc]", &programs), ("CS_SkyView".to_string(), "CS_SkyView".to_string()));
        assert_eq!(named_pipeline("[vertex dd]", &programs).0, "?");
    }

    #[test]
    fn pixels_are_summed_by_the_lead_program() {
        let programs: std::collections::HashMap<String, String> = [
            ("aa".to_string(), "MS_VS_TransformD".to_string()),
            ("bb".to_string(), "PS_DeferredTextured".to_string()),
            ("cc".to_string(), "PS_AlphaPrepass".to_string()),
        ]
        .into();
        let table: std::collections::HashMap<String, (u64, u64)> = [
            ("[mesh aa, pixel bb]".to_string(), (100, 10)),
            ("[mesh aa, pixel bb-mask]".to_string(), (50, 5)),
            ("[mesh aa, pixel cc]".to_string(), (120, 7)),
        ]
        .into();
        assert_eq!(
            pixels_by_program(table, &programs),
            vec![("PS_DeferredTextured".to_string(), (150, 15)), ("PS_AlphaPrepass".to_string(), (120, 7))]
        );
        let s = D3D12_QUERY_DATA_PIPELINE_STATISTICS { PSInvocations: 9, CPrimitives: 4, CInvocations: 6, ..Default::default() };
        assert_eq!(pixel_counts(&s), (9, 4));
        assert_eq!(STATS_BYTES, 88);
    }

    #[test]
    fn a_list_is_named_by_the_pipelines_it_binds() {
        let mut names = std::collections::BTreeSet::new();
        assert_eq!(name_of(&names), "no pipeline (copies, clears, barriers)");
        names.insert("compute CS_Blur".to_string());
        assert_eq!(name_of(&names), "1 pipeline: compute CS_Blur");
        names.insert("mesh VS_A, pixel PS_B".to_string());
        names.insert("a".repeat(100));
        assert_eq!(name_of(&names), format!("3 pipelines: {} / compute CS_Blur", "a".repeat(60)));
    }

    #[test]
    fn title_lists_are_classed_by_what_they_bind() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pass_class(&set(&[])), 4);
        assert_eq!(pass_class(&set(&["[compute 3b47]", "[compute 9146]"])), 0);
        assert_eq!(pass_class(&set(&["[vertex 1d7b, pixel 2b4c]"])), 1);
        assert_eq!(pass_class(&set(&["[mesh 090e, pixel 823f]", "[vertex 1d7b, pixel 2b4c]"])), 2);
        assert_eq!(pass_class(&set(&["[compute 5c62]", "[mesh 04b9, pixel 1af4]"])), 3);
        assert_eq!(pass_class(&set(&["[compute 5c62]", "[vertex 1d7b, pixel 2b4c]"])), 3);
    }

    #[test]
    fn the_union_counts_overlaps_once() {
        let mut none: Vec<(u64, u64)> = Vec::new();
        assert_eq!(union_ticks(&mut none), (0, 0));
        let mut spans = vec![(50, 60), (0, 10), (10, 20), (12, 15), (18, 30), (70, 70)];
        assert_eq!(union_ticks(&mut spans), (40, 60));
        let mut one = vec![(5, 9)];
        assert_eq!(union_ticks(&mut one), (4, 4));
    }

    #[test]
    fn a_pairs_length_is_in_microseconds_of_the_queues_clock() {
        assert_eq!(micros(1_000, 11_000, 10_000_000), 1_000);
        assert_eq!(micros(0, 25_000_000, 25_000_000), 1_000_000);
        assert_eq!(micros(5, 5, 1_000), 0);
        assert_eq!(micros(9, 5, 1_000), 0);
        assert_eq!(micros(1, 2, 0), 0);
        assert_eq!(micros(1, u64::MAX, 1), 10_000_000);
    }
}
