use crate::host::HostList;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_HEAP_DESC,
    D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12GraphicsCommandList, ID3D12QueryHeap,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

pub(crate) const START: &str = "list start, before a draw or dispatch";

pub(crate) const AFTER_UPSCALER: &str = "the title's work behind its upscaler dispatch";

pub(crate) fn times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_CARD_TIMES"))
}

#[inline(always)]
fn on() -> bool {
    kinds() || crate::lab::on()
}

#[inline(always)]
fn kinds() -> bool {
    leila_tracy::ON || times()
}

#[inline(always)]
pub(crate) fn draws_by_pipeline() -> bool {
    times() || crate::lab::on()
}

fn limit() -> usize {
    if times() {
        4095
    } else if crate::lab::on() {
        4094
    } else {
        255
    }
}

static FULL: AtomicU64 = AtomicU64::new(0);

static FRAMES: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
pub(crate) fn frame() {
    if times() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    crate::lab::frame();
}

thread_local! {
    static SCOPE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub fn title_records(what: Option<&'static str>) -> Option<&'static str> {
    SCOPE.replace(what)
}

pub(crate) struct Stamps {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u64,
    count: u32,
}

struct Mark {
    scope: Option<&'static str>,
    name: Cow<'static, str>,
    lab: Option<crate::lab::Tags>,
}

#[derive(Default)]
struct Marks {
    stamps: Option<Stamps>,
    marks: Vec<Mark>,
    on: bool,
    closed: usize,
    probed: bool,
    cut: bool,
}

unsafe impl Send for Marks {}

#[derive(Default)]
pub(crate) struct OnList {
    key: AtomicU64,
    lab: AtomicU64,
    lab_block: AtomicU32,
    marks: Mutex<Marks>,
}

impl OnList {
    fn marks(&self) -> std::sync::MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn reset(&self) {
        if !on() {
            return;
        }
        self.key.store(0, Ordering::Relaxed);
        self.lab.store(0, Ordering::Relaxed);
        let mut m = self.marks();
        m.marks.clear();
        (m.on, m.closed, m.probed, m.cut) = (false, 0, false, false);
    }
}

pub(crate) fn discard(list: &HostList) {
    list.zones.reset();
}

fn stamps(count: u32) -> Option<Stamps> {
    Stamps::new(&crate::host::host()?.device, count)
}

impl Stamps {
    pub(crate) fn mark(&self, list: &ID3D12GraphicsCommandList, index: u32) {
        debug_assert!(index < self.count);
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, index) };
    }

    pub(crate) fn resolve_pair(&self, list: &ID3D12GraphicsCommandList, first: u32) {
        debug_assert!(first + 1 < self.count);
        unsafe {
            list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &self.back, u64::from(first) * 8);
        }
    }

    pub(crate) unsafe fn read_pair(&self, first: u32) -> [u64; 2] {
        debug_assert!(first + 1 < self.count);
        unsafe { self.at.add(first as usize).cast::<[u64; 2]>().read() }
    }

    pub(crate) fn new(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, count: u32) -> Option<Self> {
        let mut heap: Option<ID3D12QueryHeap> = None;
        let mut back: Option<ID3D12Resource> = None;
        let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(count) * 8 * 2,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut at = std::ptr::null_mut();
        unsafe {
            device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 },
                    &mut heap,
                )
                .ok()?;
            device
                .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
                .ok()?;
            back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
        }
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &readback, back.as_ref()?);
        Some(Stamps { heap: heap?, back: back?, at: at.cast(), count })
    }
}

#[inline(always)]
pub(crate) fn mark(list: &HostList, what: u64, name: impl FnOnce() -> Cow<'static, str>) {
    if !on() {
        return;
    }
    if crate::lab::on() {
        let open = list.zones.lab.load(Ordering::Relaxed);
        if open != 0 && open != what | 1 {
            lab_end(list);
        }
    }
    if !kinds() {
        return;
    }
    let scope = SCOPE.get();
    let key = (what ^ scope.map_or(0, |s| (s.as_ptr() as u64).rotate_left(32))) | 1;
    if list.zones.key.load(Ordering::Relaxed) != key {
        marked(&list.list, &list.zones, key, scope, name());
    }
}

#[inline(always)]
pub(crate) fn own(list: &HostList, name: &'static str) {
    mark(list, name.as_ptr() as u64, || Cow::Borrowed(name));
}

const LAB_END: &str = "behind a shader lab stretch";

pub(crate) fn lab(list: &HostList, p: &crate::pipeline::host::HostPipeline, tags: Option<crate::lab::Tags>) {
    let zones = &list.zones;
    let open = zones.lab.load(Ordering::Relaxed);
    let Some(tags) = tags else {
        if open != 0 {
            lab_end(list);
        }
        return;
    };
    let pipeline = p.pso.as_raw() as u64 | 1;
    if open == pipeline && zones.lab_block.load(Ordering::Relaxed) == tags.block() {
        return;
    }
    zones.lab.store(pipeline, Ordering::Relaxed);
    zones.lab_block.store(tags.block(), Ordering::Relaxed);
    let name = if kinds() { self::pipeline(p) } else { Cow::Borrowed("shader lab") };
    marked_for(&list.list, zones, zones.key.load(Ordering::Relaxed), SCOPE.get(), name, Some(tags));
}

fn lab_end(list: &HostList) {
    list.zones.lab.store(0, Ordering::Relaxed);
    marked_for(&list.list, &list.zones, 0, SCOPE.get(), Cow::Borrowed(LAB_END), None);
}

fn marked(
    list: &ID3D12GraphicsCommandList,
    zones: &OnList,
    key: u64,
    scope: Option<&'static str>,
    name: Cow<'static, str>,
) {
    marked_for(list, zones, key, scope, name, None);
}

fn marked_for(
    list: &ID3D12GraphicsCommandList,
    zones: &OnList,
    key: u64,
    scope: Option<&'static str>,
    name: Cow<'static, str>,
    lab: Option<crate::lab::Tags>,
) {
    zones.key.store(key, Ordering::Relaxed);
    let mut m = zones.marks();
    if m.marks.is_empty() {
        m.on = times() || crate::lab::on() || leila_tracy::connected();
        if m.on && m.stamps.is_none() {
            m.stamps = stamps(limit() as u32 + 2);
            m.on = m.stamps.is_some();
        }
    }
    if !m.on {
        if let Some(lab) = &lab {
            lab.lost();
        }
        return;
    }
    if m.marks.len() == limit() {
        FULL.fetch_add(1, Ordering::Relaxed);
        m.cut = true;
        if let Some(lab) = &lab {
            lab.lost();
        }
        return;
    }
    let at = m.marks.len() as u32;
    if let Some(stamps) = &m.stamps {
        unsafe { list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
    }
    m.marks.push(Mark { scope, name, lab });
}

pub(crate) fn close(list: &HostList) {
    if !on() {
        return;
    }
    close_on(&list.list, &list.zones);
}

fn close_on(list: &ID3D12GraphicsCommandList, zones: &OnList) {
    let mut m = zones.marks();
    let count = m.marks.len() as u32;
    if !m.on || count == 0 {
        return;
    }
    let Some(stamps) = &m.stamps else {
        return;
    };
    let probed = times() && PROBES.fetch_add(1, Ordering::Relaxed) % PROBE_EVERY == 0;
    unsafe {
        list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
        if probed {
            let half = u64::from(stamps.count) * 8;
            list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, &stamps.back, half);
            list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, count + 1);
        }
        list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1 + u32::from(probed), &stamps.back, 0);
    }
    (m.closed, m.probed) = (count as usize + 1, probed);
}

const PROBE_EVERY: u64 = 8;

static PROBES: AtomicU64 = AtomicU64::new(0);

static READ_BACKS: [Mutex<Sum>; 2] = [const { Mutex::new(Sum { stretches: 0, ticks: 0, longest: 0 }) }; 2];

pub(crate) struct Layer {
    list: usize,
    zones: OnList,
    queue: usize,
    ahead: bool,
    at: Option<usize>,
    sent: Sending,
}

thread_local! {
    static LAYERS: RefCell<Vec<Layer>> = const { RefCell::new(Vec::new()) };
}

static SPARE: Mutex<Vec<Layer>> = Mutex::new(Vec::new());

pub(crate) fn layer(list: &ID3D12GraphicsCommandList, ahead: bool, name: &'static str) {
    if !on() || !(times() || leila_tracy::connected()) {
        return;
    }
    let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut layer = match spare {
        Some(layer) => layer,
        None => {
            let Some(stamps) = stamps(3) else {
                return;
            };
            let zones = OnList::default();
            zones.marks().stamps = Some(stamps);
            Layer { list: 0, zones, queue: 0, ahead: false, at: None, sent: Sending::default() }
        }
    };
    layer.zones.reset();
    (layer.list, layer.queue, layer.ahead, layer.at) = (list.as_raw() as usize, crate::queues::GRAPHICS, ahead, None);
    layer.sent = Sending::default();
    marked(list, &layer.zones, key(name), None, Cow::Borrowed(name));
    LAYERS.with(|l| l.borrow_mut().push(layer));
}

pub(crate) fn layer_close(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    let at = list.as_raw() as usize;
    LAYERS.with(|layers| {
        if let Some(layer) = layers.borrow_mut().iter_mut().rev().find(|x| x.list == at && x.zones.marks().closed == 0) {
            close_on(list, &layer.zones);
            if layer.ahead
                && times()
                && let Some(host) = crate::host::host()
            {
                layer.sent = Sending::now(host, crate::queues::GRAPHICS);
            }
        }
    });
}

fn key(name: &'static str) -> u64 {
    name.as_ptr() as u64 | 1
}

const OWNER_LANDED_MARKS: usize = 3;

#[derive(Default)]
pub(crate) struct OwnerLanded {
    zones: OnList,
    sent: Sending,
}

impl OwnerLanded {
    pub(crate) fn begin(&mut self, list: &ID3D12GraphicsCommandList, name: &'static str) {
        if !times() {
            return;
        }
        self.zones.reset();
        {
            let mut m = self.zones.marks();
            if m.stamps.is_none() {
                m.stamps = stamps(OWNER_LANDED_MARKS as u32 + 2);
            }
            if m.stamps.is_none() {
                return;
            }
        }
        marked(list, &self.zones, key(name), None, Cow::Borrowed(name));
    }

    pub(crate) fn mark(&self, list: &ID3D12GraphicsCommandList, name: &'static str) {
        if !times() {
            return;
        }
        let key = key(name);
        if self.zones.key.load(Ordering::Relaxed) == key {
            return;
        }
        let taken = self.zones.marks().marks.len();
        if taken == 0 {
            return;
        }
        if taken == OWNER_LANDED_MARKS {
            FULL.fetch_add(1, Ordering::Relaxed);
            return;
        }
        marked(list, &self.zones, key, None, Cow::Borrowed(name));
    }

    pub(crate) fn close(&mut self, host: &crate::host::Host, list: &ID3D12GraphicsCommandList) {
        if !times() {
            return;
        }
        close_on(list, &self.zones);
        if self.zones.marks().closed != 0 {
            self.sent = Sending::now(host, crate::queues::GRAPHICS);
        }
    }

    pub(crate) fn not_sent(&mut self) {
        if times() {
            self.zones.reset();
        }
    }

    pub(crate) fn landed(&mut self) {
        if !times() {
            return;
        }
        landed_on(crate::queues::GRAPHICS, &self.zones, self.sent);
        self.zones.reset();
    }
}

pub(crate) const WAIT_COPY: u8 = 1;
pub(crate) const WAIT_OTHER: u8 = 2;
pub(crate) const WAIT_FETCH: u8 = 4;

static WAITS: [AtomicU8; 2] = [const { AtomicU8::new(0) }; 2];

pub(crate) fn behind(queue: usize, what: u8) {
    if times() {
        WAITS[queue].fetch_or(what, Ordering::Relaxed);
    }
}

fn behind_name(behind: u8) -> &'static str {
    match behind {
        0 => "no wait put on the queue",
        WAIT_COPY => "behind a wait for the copy queue",
        WAIT_OTHER => "behind a wait for the other queue",
        WAIT_FETCH => "behind a wait for the relay's fetch",
        _ => "behind waits of several kinds",
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Sending {
    submission: u64,
    clock: u64,
    behind: u8,
}

impl Sending {
    fn now(host: &crate::host::Host, queue: usize) -> Self {
        static SUBMISSIONS: AtomicU64 = AtomicU64::new(0);
        Sending {
            submission: SUBMISSIONS.fetch_add(1, Ordering::Relaxed) + 1,
            clock: host.queue_clock(queue).map_or(0, |(now, _)| now),
            behind: WAITS[queue].swap(0, Ordering::Relaxed),
        }
    }
}

thread_local! {
    static SENT: Cell<Sending> = const { Cell::new(Sending { submission: 0, clock: 0, behind: 0 }) };
}

pub(crate) fn sending(host: &crate::host::Host, queue: usize) {
    if !times() {
        return;
    }
    if SENT.get().submission == 0 {
        SENT.set(Sending::now(host, queue));
    } else {
        WAITS[queue].store(0, Ordering::Relaxed);
    }
}

pub(crate) fn sent_at() -> Sending {
    SENT.take()
}

pub(crate) fn layers_before(run: usize, queue: usize) {
    if !on() {
        return;
    }
    LAYERS.with(|layers| {
        for layer in layers.borrow_mut().iter_mut().filter(|x| !x.ahead && x.at.is_none()) {
            (layer.at, layer.queue) = (Some(run), queue);
        }
    });
}

pub(crate) fn layers_sent(runs: usize, queue: usize) -> Vec<Layer> {
    if !on() {
        return Vec::new();
    }
    layers_before(runs, queue);
    let mut layers = LAYERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    layers.sort_by_key(|l| (l.at.unwrap_or(0), !l.ahead));
    layers
}

pub(crate) fn layers_unread() {
    if !on() {
        return;
    }
    SENT.take();
    let layers = LAYERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    SPARE.lock().unwrap_or_else(|e| e.into_inner()).extend(layers);
}

pub(crate) fn layers_landed(layers: &mut Vec<Layer>, run: usize, sent: Sending) {
    if layers.is_empty() {
        return;
    }
    let n = layers.iter().take_while(|l| l.at.unwrap_or(0) <= run).count();
    let done: Vec<Layer> = layers.drain(..n).collect();
    for layer in &done {
        landed_on(layer.queue, &layer.zones, if layer.ahead { layer.sent } else { sent });
    }
    SPARE.lock().unwrap_or_else(|e| e.into_inner()).extend(done);
}

struct Row {
    row: leila_tracy::CardRow,
    synced: Mutex<std::time::Instant>,
}

fn row(queue: usize) -> Option<&'static leila_tracy::CardRow> {
    static ROWS: [OnceLock<Option<Row>>; 2] = [const { OnceLock::new() }; 2];
    let host = crate::host::host()?;
    let row = ROWS[queue]
        .get_or_init(|| {
            let made = host.queue_clock(queue).and_then(|(now, hz)| {
                let name = ["card: graphics queue", "card: compute queue"][queue];
                leila_tracy::CardRow::new(name, now as i64, (1e9 / hz.max(1) as f64) as f32)
            });
            if made.is_none() {
                tracing::warn!(queue, "card time zones: none for this queue; its clock could not be read against ours");
            }
            made.map(|row| Row { row, synced: Mutex::new(std::time::Instant::now()) })
        })
        .as_ref()?;
    let mut synced = row.synced.lock().unwrap_or_else(|e| e.into_inner());
    if synced.elapsed().as_secs() >= 1
        && let Some((now, _)) = host.queue_clock(queue)
    {
        row.row.sync(now as i64);
        *synced = std::time::Instant::now();
    }
    Some(&row.row)
}

pub(crate) fn landed(queue: usize, list: &HostList, sent: Sending) {
    if !on() {
        return;
    }
    landed_on(queue, &list.zones, sent);
}

fn landed_on(queue: usize, zones: &OnList, sent: Sending) {
    let m = zones.marks();
    let Some(stamps) = m.stamps.as_ref().filter(|_| m.closed == m.marks.len() + 1) else {
        return;
    };
    let t = unsafe { std::slice::from_raw_parts(stamps.at, m.closed + usize::from(m.probed)) };
    if crate::lab::on() {
        for (k, mark) in m.marks.iter().enumerate() {
            let Some(tags) = &mark.lab else { continue };
            if m.cut && k + 1 == m.marks.len() {
                tags.lost();
            } else {
                tags.landed(queue, t[k + 1].saturating_sub(t[k]));
            }
        }
    }
    if times() {
        sum(queue, &m.marks, t);
        let mut end = t[m.closed - 1];
        if m.probed {
            READ_BACKS[queue].lock().unwrap_or_else(|e| e.into_inner()).add(t[m.closed].saturating_sub(end));
            end = end.max(t[m.closed]);
        }
        SPANS[queue].lock().unwrap_or_else(|e| e.into_inner()).spans.push(Span {
            start: t[0],
            end,
            sent,
            last: m.marks[m.marks.len() - 1].name.clone(),
        });
    }
    if !leila_tracy::ON || !leila_tracy::connected() {
        return;
    }
    let Some(row) = row(queue) else {
        return;
    };
    let same = |a: Option<&str>, b: Option<&str>| a.map(str::as_ptr) == b.map(str::as_ptr);
    let mut i = 0;
    while i < m.marks.len() {
        let scope = m.marks[i].scope;
        let end = (i + 1..m.marks.len()).find(|&j| !same(m.marks[j].scope, scope)).unwrap_or(m.marks.len());
        if let Some(scope) = scope {
            row.begin(scope, t[i] as i64);
        }
        for k in i..end {
            row.begin(&m.marks[k].name, t[k] as i64);
            row.end(t[k + 1] as i64);
        }
        if scope.is_some() {
            row.end(t[end] as i64);
        }
        i = end;
    }
}

#[derive(Default, Clone, Copy)]
struct Sum {
    stretches: u64,
    ticks: u64,
    longest: u64,
}

static SUMS: [Mutex<Option<std::collections::HashMap<String, Sum>>>; 2] = [const { Mutex::new(None) }; 2];

fn sum(queue: usize, marks: &[Mark], t: &[u64]) {
    let mut sums = SUMS[queue].lock().unwrap_or_else(|e| e.into_inner());
    let sums = sums.get_or_insert_with(Default::default);
    for (k, mark) in marks.iter().enumerate() {
        let ticks = t[k + 1].saturating_sub(t[k]);
        let s = match sums.get_mut(mark.name.as_ref()) {
            Some(s) => s,
            None => sums.entry(mark.name.as_ref().to_owned()).or_default(),
        };
        s.stretches += 1;
        s.ticks += ticks;
        s.longest = s.longest.max(ticks);
    }
}

const BETWEEN: &str = "between lists";

struct Span {
    start: u64,
    end: u64,
    sent: Sending,
    last: Cow<'static, str>,
}

struct Spans {
    spans: Vec<Span>,
    reach: u64,
    last: Cow<'static, str>,
    submission: u64,
}

static SPANS: [Mutex<Spans>; 2] =
    [const { Mutex::new(Spans { spans: Vec::new(), reach: 0, last: Cow::Borrowed(""), submission: 0 }) }; 2];

#[derive(Default)]
struct Gaps {
    all: Sum,
    inside: Sum,
    unsent: Sum,
    sent: Sum,
    sent_behind: [Sum; 8],
    sent_late: [Sum; 8],
    sent_lead: [Sum; 8],
    unknown: Sum,
    after: std::collections::HashMap<String, Sum>,
}

impl Sum {
    fn add(&mut self, ticks: u64) {
        if ticks > 0 {
            self.stretches += 1;
            self.ticks += ticks;
            self.longest = self.longest.max(ticks);
        }
    }
}

const SENT_LATE_MS: u64 = 1;

fn between(queue: usize, late: u64) -> Gaps {
    let mut spans = SPANS[queue].lock().unwrap_or_else(|e| e.into_inner());
    let mut landed = std::mem::take(&mut spans.spans);
    landed.sort_unstable_by_key(|s| s.start);
    let mut gaps = Gaps::default();
    for s in landed {
        if spans.reach != 0 && s.start > spans.reach {
            let gap = s.start - spans.reach;
            gaps.all.add(gap);
            let had = if s.sent.submission != 0 && s.sent.submission == spans.submission {
                gaps.inside.add(gap);
                gap
            } else if s.sent.clock == 0 {
                gaps.unknown.add(gap);
                0
            } else {
                let cut = s.sent.clock.clamp(spans.reach, s.start);
                gaps.unsent.add(cut - spans.reach);
                gaps.sent.add(s.start - cut);
                let behind = usize::from(s.sent.behind & 7);
                gaps.sent_behind[behind].add(s.start - cut);
                let lead = spans.reach.saturating_sub(s.sent.clock);
                gaps.sent_lead[behind].add(lead);
                if lead < late {
                    gaps.sent_late[behind].add(s.start - cut);
                }
                s.start - cut
            };
            if had > 0 {
                match gaps.after.get_mut(spans.last.as_ref()) {
                    Some(sum) => sum.add(had),
                    None => gaps.after.entry(spans.last.as_ref().to_owned()).or_default().add(had),
                }
            }
        }
        if s.end >= spans.reach {
            (spans.reach, spans.last, spans.submission) = (s.end, s.last, s.sent.submission);
        }
    }
    gaps
}

pub(crate) fn report() {
    if !times() {
        return;
    }
    let frames = FRAMES.swap(0, Ordering::Relaxed).max(1) as f64;
    let mut all: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut queues = [(0.0, 0); 2];
    let mut last_stage: std::collections::HashMap<String, f64> = Default::default();
    let mut stood: Vec<String> = Vec::new();
    for queue in 0..2 {
        let hz = crate::host::host_if_initialized()
            .and_then(|h| h.queue_clock(queue))
            .map(|(_, hz)| hz)
            .filter(|&hz| hz != 0);
        let gaps = between(queue, hz.map_or(0, |hz| hz * SENT_LATE_MS / 1000));
        let Some(sums) = SUMS[queue].lock().unwrap_or_else(|e| e.into_inner()).take() else {
            continue;
        };
        let Some(hz) = hz else {
            continue;
        };
        let ms = |ticks: u64| ticks as f64 * 1e3 / hz as f64;
        queues[queue] = (sums.values().map(|s| ms(s.ticks)).sum::<f64>() / frames, sums.len());
        let tag = ["", " (compute queue)"][queue];
        for (name, s) in &sums {
            if let Some(programs) = name.strip_prefix(DRAWS) {
                let last = programs.rsplit(" + ").next().unwrap_or(programs);
                *last_stage.entry(last.to_owned()).or_default() += ms(s.ticks) / frames;
            }
        }
        all.extend(
            sums.into_iter()
                .map(|(name, s)| (ms(s.ticks) / frames, s.stretches as f64 / frames, ms(s.longest), format!("{name}{tag}"))),
        );
        let mut gap = |s: Sum, name: String| {
            if s.stretches > 0 {
                all.push((ms(s.ticks) / frames, s.stretches as f64 / frames, ms(s.longest), name));
            }
        };
        gap(gaps.all, format!("{BETWEEN}{tag}"));
        gap(gaps.inside, format!("{BETWEEN}: lists of one submission{tag}"));
        gap(gaps.unsent, format!("{BETWEEN}: a submission not yet sent{tag}"));
        gap(gaps.sent, format!("{BETWEEN}: a submission sent and not begun{tag}"));
        for (behind, s) in gaps.sent_behind.into_iter().enumerate() {
            if s.stretches > 0 {
                let (late, lead) = (gaps.sent_late[behind], gaps.sent_lead[behind]);
                stood.push(format!(
                    "{}{tag} {:.3} ms in {:.1} stretches, of them {:.3} ms in {:.1} before a submission sent under \
                     {SENT_LATE_MS} ms before the list ahead of it ended or after; {:.1} were sent before that, by {:.2} \
                     ms on average and {:.2} at most",
                    behind_name(behind as u8),
                    ms(s.ticks) / frames,
                    s.stretches as f64 / frames,
                    ms(late.ticks) / frames,
                    late.stretches as f64 / frames,
                    lead.stretches as f64 / frames,
                    ms(lead.ticks) / lead.stretches.max(1) as f64,
                    ms(lead.longest),
                ));
            }
            gap(s, format!("{BETWEEN}: a submission sent and not begun, {}{tag}", behind_name(behind as u8)));
        }
        gap(gaps.unknown, format!("{BETWEEN}: when a submission was sent not read{tag}"));
        let mut read = std::mem::take(&mut *READ_BACKS[queue].lock().unwrap_or_else(|e| e.into_inner()));
        (read.ticks, read.stretches) = (read.ticks * PROBE_EVERY, read.stretches * PROBE_EVERY);
        gap(read, format!("{BETWEEN}: the lists' read-backs of their timestamps, by one in {PROBE_EVERY} measured{tag}"));
        if queue == crate::queues::GRAPHICS {
            let mut after: Vec<(String, Sum)> = gaps.after.into_iter().collect();
            after.sort_by_key(|(_, s)| std::cmp::Reverse(s.ticks));
            for (name, s) in after.into_iter().take(3) {
                gap(s, format!("{BETWEEN}: a list the queue had and not begun, after {name}"));
            }
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    let heaviest: Vec<String> =
        all.iter().take(40).map(|(ms, n, longest, name)| format!("{name} {ms:.3} ({n:.1}, {longest:.3})")).collect();
    let mut last_stage: Vec<(String, f64)> = last_stage.into_iter().collect();
    last_stage.sort_by(|a, b| b.1.total_cmp(&a.1));
    let draws: Vec<String> = last_stage.iter().take(30).map(|(name, ms)| format!("{name} {ms:.3}")).collect();
    tracing::info!(
        "the card's time by what ran (LEILA_CARD_TIMES), per frame over {frames:.0} frames: graphics queue {:.2} ms in {} kinds, compute \
         queue {:.2} ms in {} kinds, {:.1} marks not taken (list full); the heaviest as ms a frame (stretches a \
         frame, the longest stretch in ms): {}; the draws of all pipelines by their last stage's program (the pixel \
         program where there is one), the heaviest thirty of {} as ms a frame: {}",
        queues[0].0,
        queues[0].1,
        queues[1].0,
        queues[1].1,
        FULL.swap(0, Ordering::Relaxed) as f64 / frames,
        heaviest.join("; "),
        last_stage.len(),
        draws.join("; ")
    );
    write_full(frames, queues, &all, &last_stage);
    crate::framewaits::report(frames);
    crate::tablefill::report(frames);
    crate::barriers::report_ranges(frames);
    crate::descriptor::stage::ways::report(frames);
    if !stood.is_empty() {
        tracing::info!(
            "the time submissions stood sent and not begun (LEILA_CARD_TIMES), per frame over {frames:.0} frames, by the \
             waits put on their queue ahead of them: {}",
            stood.join("; ")
        );
    }
}

fn write_full(frames: f64, queues: [(f64, usize); 2], all: &[(f64, f64, f64, String)], last_stage: &[(String, f64)]) {
    use std::io::Write;
    let Some(path) = std::env::var_os("LEILA_CARD_TIMES_FILE").filter(|p| !p.is_empty()) else {
        return;
    };
    let mut text = format!(
        "# report over {frames:.0} frames: graphics queue {:.3} ms in {} kinds, compute queue {:.3} ms in {} kinds\n",
        queues[0].0, queues[0].1, queues[1].0, queues[1].1
    );
    for (ms, n, longest, name) in all {
        text.push_str(&format!("kind\t{ms:.4}\t{n:.2}\t{longest:.4}\t{name}\n"));
    }
    for (name, ms) in last_stage {
        text.push_str(&format!("last\t{ms:.4}\t\t\t{name}\n"));
    }
    let wrote = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = wrote {
        tracing::warn!("LEILA_CARD_TIMES_FILE: cannot write {}: {e}", std::path::Path::new(&path).display());
    }
}

const DRAWS: &str = "draws: ";

pub(crate) fn pipeline(p: &crate::pipeline::host::HostPipeline) -> Cow<'static, str> {
    Cow::Borrowed(p.card_name.get_or_init(|| {
        let programs: Vec<Cow<'static, str>> = p.stages.iter().map(|s| program(s.shader.stage, &s.shader.hash)).collect();
        let text = match (p.compute, programs.is_empty()) {
            (true, true) => "dispatches".to_owned(),
            (true, false) => programs.join(" + "),
            (false, true) => "draws".to_owned(),
            (false, false) => format!("{DRAWS}{}", programs.join(" + ")),
        };
        Box::leak(text.into_boxed_str())
    }))
}

pub(crate) fn program(stage: &str, hash: &str) -> Cow<'static, str> {
    static NAMES: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let text = std::env::var_os("LEILA_SHADER_NAMES").and_then(|path| std::fs::read_to_string(path).ok());
        text.iter()
            .flat_map(|t| t.lines())
            .filter_map(|line| {
                let mut columns = line.split('\t');
                let (hash, name) = (columns.next()?, columns.next()?);
                (!name.is_empty()).then(|| (hash.to_owned(), name.to_owned()))
            })
            .collect()
    });
    match names.get(hash) {
        Some(name) if times() => Cow::Owned(format!("{name} [{stage} {hash}]")),
        Some(name) => Cow::Owned(name.clone()),
        None => Cow::Owned(format!("{stage} {hash}")),
    }
}

#[cfg(test)]
mod name_tests {
    use super::{AFTER_UPSCALER, START};
    use crate::ffx::Library;

    #[test]
    fn the_upscalers_and_the_work_around_them_have_card_names_of_their_own() {
        let names = [
            START,
            crate::dlss::CARD_UPSCALING,
            crate::fsr::card_name(Library::Amd),
            crate::fsr::card_name(Library::Ditto),
            crate::dlssfg::CARD_INPUTS,
            AFTER_UPSCALER,
            crate::hudless::CARD_COPY,
        ];
        let wanted = [
            "list start, before a draw or dispatch",
            "layer: DLSS upscaling",
            "layer: FSR upscaling",
            "layer: DittoSR upscaling",
            "layer: frame generation's copies of depth and motion vectors",
            "the title's work behind its upscaler dispatch",
            "layer: frame generation's copy of the colour without the interface",
        ];
        assert_eq!(names, wanted);
    }
}

#[cfg(test)]
mod owner_landed_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_COMMON, ID3D12CommandAllocator, ID3D12Fence,
    };

    const NOTHING: &str = "test: nothing recorded";
    const FIRST: &str = "test: the first copies";
    const SECOND: &str = "test: the second copies";
    const REFUSED: &str = "test: a mark past the list's two";
    const UNSENT: &str = "test: a list not sent";
    const UNLANDED: &str = "test: a run not landed";

    const BYTES: u64 = 256 << 20;

    fn buffer(host: &crate::host::Host) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: BYTES,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let state = D3D12_RESOURCE_STATE_COMMON;
        unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut made,
            )
        }
        .expect("a buffer on the card");
        made.expect("a buffer on the card")
    }

    fn summed(name: &str) -> Option<Sum> {
        let sums = SUMS[crate::queues::GRAPHICS].lock().unwrap();
        sums.as_ref().and_then(|sums| sums.get(name).copied())
    }

    #[test]
    #[ignore = "requires a D3D12 device and LEILA_CARD_TIMES=1"]
    fn a_list_its_owner_lands_is_summed_stretch_by_stretch_under_its_names() {
        if !times() {
            eprintln!("skipped: LEILA_CARD_TIMES is not set, so no list takes timestamps");
            return;
        }
        let host = crate::host::host().expect("a D3D12 device");
        let (allocator, list, fence) = unsafe {
            let allocator: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            (allocator, list, fence)
        };
        let (from, to) = (buffer(host), buffer(host));
        let copies = || {
            for _ in 0..4 {
                unsafe { list.CopyBufferRegion(&to, 0, &from, 0, BYTES) };
            }
        };
        let open = || {
            unsafe {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
            }
        };
        let run = |value: u64| {
            unsafe { list.Close().unwrap() };
            host.run_own(&list, &fence, value).unwrap();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while unsafe { fence.GetCompletedValue() } < value {
                assert!(std::time::Instant::now() < until, "the list did not run");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let mut marks = OwnerLanded::default();

        open();
        marks.begin(&list, NOTHING);
        marks.mark(&list, FIRST);
        copies();
        let full = FULL.load(Ordering::Relaxed);
        marks.mark(&list, REFUSED);
        assert!(FULL.load(Ordering::Relaxed) > full);
        marks.close(host, &list);
        run(1);
        marks.landed();

        open();
        marks.begin(&list, UNLANDED);
        marks.close(host, &list);
        run(2);

        open();
        marks.begin(&list, SECOND);
        copies();
        marks.mark(&list, SECOND);
        marks.close(host, &list);
        run(3);
        marks.landed();
        marks.landed();

        open();
        marks.begin(&list, UNSENT);
        marks.close(host, &list);
        unsafe { list.Close().unwrap() };
        marks.not_sent();
        marks.landed();

        let (first, second) = (summed(FIRST).expect(FIRST), summed(SECOND).expect(SECOND));
        let nothing = summed(NOTHING).expect(NOTHING);
        eprintln!(
            "ticks: {NOTHING} {}, {FIRST} {}, {SECOND} {}",
            nothing.ticks, first.ticks, second.ticks
        );
        assert_eq!(
            (first.stretches, second.stretches, nothing.stretches),
            (1, 1, 1)
        );
        assert!(first.ticks > 0 && second.ticks > 0);
        assert!(nothing.ticks < first.ticks / 100);
        for name in [REFUSED, UNSENT, UNLANDED] {
            assert!(summed(name).is_none(), "{name}");
        }
    }
}
