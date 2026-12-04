use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;

pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("LEILA_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        _ => 0,
    })
}

fn three() -> bool {
    stage() >= 3
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    None,
    InPlace,
    Pc,
    System,
    Card,
}

#[derive(Clone, Copy, Debug)]
struct Cand {
    i: usize,
    src: Side,
    dst: Side,
    dst_copy: usize,
    src_buf: usize,
    dst_buf: usize,
    lands: bool,
    flights: bool,
    heap: bool,
    mapped: bool,
}

const R3_RUN: &str = "a step of ours runs in the submission (it may write anything)";
const R3_EMPTY: &str = "nothing to copy";
const R3_SELF: &str = "source and destination overlap";
const R3_NONE: &str = "a side has no host copy that holds all of it";
const R3_IN_PLACE: &str = "a side's host copy is title memory in place";
const R3_PC: &str = "a side's host copy has no side in the card's memory";
const R3_SYSTEM: &str = "a side's card side is in the PC's memory (LEILA_CARD_ALL second side, spilled arena)";
const R3_STAYS: &str = "what the card writes at the destination stays on the card (write-combined, unified back, card-owned)";
const R3_FLIGHTS: &str = "flights in the air may write its bytes";
const R3_HEAP: &str = "the destination is in a descriptor heap (its records are read on the CPU)";
const R3_MAPPED: &str = "not all of it is mapped";
const R3_ONE_BUFFER: &str = "source and destination are in one card buffer";
const R3_OVERLAP: &str = "another buffer copy of the submission writes its bytes or reads its destination behind it (overlapping copies)";
const R3_WRITTEN: &str = "a copy at its place in a list writes its bytes";
const R3_READ_BEHIND: &str = "a step behind it reads the destination on the CPU (texture, vertices, fill, copy at its place)";
const R3_REFRESHED: &str = "another host copy of the destination is refreshed behind it";
const R3_TEXTURE: &str = "the destination is under a placed texture (the texture pass reads it apart from the steps)";
const R3_BUFFERS: &str = "a card buffer is read by one copy on the card and written by another";

fn pick3(does: &[Does], cands: &[Cand], mut texture: impl FnMut(usize, usize) -> bool) -> Vec<Result<(), &'static str>> {
    if does.iter().any(|d| matches!(d, Does::Run)) {
        return vec![Err(R3_RUN); cands.len()];
    }
    let mut out = Vec::with_capacity(cands.len());
    let (mut read_bufs, mut written_bufs): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    for c in cands {
        let Does::Copy { dst, src, len, .. } = does[c.i] else {
            out.push(Err(R3_EMPTY));
            continue;
        };
        let (from, to) = ((src, src + len), (dst, dst + len));
        let why = (|| {
            if len == 0 {
                return Err(R3_EMPTY);
            }
            if meet(from, to) {
                return Err(R3_SELF);
            }
            for side in [c.src, c.dst] {
                match side {
                    Side::None => return Err(R3_NONE),
                    Side::InPlace => return Err(R3_IN_PLACE),
                    Side::Pc => return Err(R3_PC),
                    Side::System => return Err(R3_SYSTEM),
                    Side::Card => {}
                }
            }
            if !c.lands {
                return Err(R3_STAYS);
            }
            if c.flights {
                return Err(R3_FLIGHTS);
            }
            if c.heap {
                return Err(R3_HEAP);
            }
            if !c.mapped {
                return Err(R3_MAPPED);
            }
            if c.src_buf == c.dst_buf {
                return Err(R3_ONE_BUFFER);
            }
            for (j, d) in does.iter().enumerate() {
                if j == c.i {
                    continue;
                }
                let behind = j > c.i;
                match *d {
                    Does::Copy { dst: d2, src: s2, len: n, .. } => {
                        let (r, w) = ((s2, s2 + n), (d2, d2 + n));
                        if meet(w, from) || meet(w, to) || behind && meet(r, to) {
                            return Err(R3_OVERLAP);
                        }
                    }
                    Does::Placed { dst: d2, src: s2, len: n } => {
                        let (r, w) = ((s2, s2 + n), (d2, d2 + n));
                        if meet(w, from) || meet(w, to) {
                            return Err(R3_WRITTEN);
                        }
                        if behind && meet(r, to) {
                            return Err(R3_READ_BEHIND);
                        }
                    }
                    Does::Fill { src: s2, len: n, .. } if behind && meet((s2, s2 + n), to) => return Err(R3_READ_BEHIND),
                    Does::Read { from: a, to: b, .. } if behind && meet((a, b), to) => return Err(R3_READ_BEHIND),
                    Does::Refresh { shadow, from: a, to: b } if behind && shadow != c.dst_copy && meet((a, b), to) => {
                        return Err(R3_REFRESHED);
                    }
                    _ => {}
                }
            }
            if texture(dst, len) {
                return Err(R3_TEXTURE);
            }
            if written_bufs.contains(&c.src_buf) || read_bufs.contains(&c.dst_buf) {
                return Err(R3_BUFFERS);
            }
            Ok(())
        })();
        if why.is_ok() {
            read_bufs.push(c.src_buf);
            written_bufs.push(c.dst_buf);
        }
        out.push(why);
    }
    out
}

static THREE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
static THREE_REFUSED: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

fn count3(why: &'static str) {
    let mut all = THREE_REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

fn log3(frames: f64) {
    const EVERY: u64 = 600;
    let seen = THREE[3].fetch_add(frames.round() as u64, Ordering::Relaxed) + frames.round() as u64;
    if seen < EVERY {
        return;
    }
    THREE[3].store(0, Ordering::Relaxed);
    let [done, bytes, looked] = [0, 1, 2].map(|i| THREE[i].swap(0, Ordering::Relaxed));
    let refused = std::mem::take(&mut *THREE_REFUSED.lock().unwrap_or_else(|e| e.into_inner()));
    let why: Vec<String> = refused.iter().map(|(why, n)| format!("{n} {why}")).collect();
    let whole = looked.saturating_sub(done + refused.iter().map(|(_, n)| n).sum::<u64>());
    tracing::info!(
        "buffer copies on the card (LEILA_CARD_STEPS=3), in the last {seen} frames: {done} of {looked} looked at, {:.1} MB, \
         not copied in title memory, refreshed or sent; left to the CPU: {whole} with their submission, {}",
        bytes as f64 / 1e6,
        if why.is_empty() { "no other".to_string() } else { why.join("; ") },
    );
}

fn side3(at: usize, len: usize) -> (Side, Option<Arc<Shadow>>) {
    let Some(shadow) = crate::shadow::peek(at as u64, len as u64) else {
        return (Side::None, None);
    };
    let (start, n) = shadow.span();
    if (at as u64) < start || (at + len) as u64 > start + n {
        return (Side::None, None);
    }
    let side = if shadow.in_place() {
        Side::InPlace
    } else if !shadow.carded() {
        Side::Pc
    } else if !shadow.card_in_vram() {
        Side::System
    } else {
        Side::Card
    };
    (side, Some(shadow))
}

fn record3(list: &ID3D12GraphicsCommandList, copies: &[(&ID3D12Resource, u64, &ID3D12Resource, u64, u64)]) {
    if copies.is_empty() {
        return;
    }
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for &(to, _, from, _, _) in copies {
        if !sources.iter().any(|b| b.as_raw() == from.as_raw()) {
            sources.push(from);
        }
        if !dests.iter().any(|b| b.as_raw() == to.as_raw()) {
            dests.push(to);
        }
    }
    let before: Vec<D3D12_RESOURCE_BARRIER> = sources
        .iter()
        .map(|b| transition(b, common, source))
        .chain(dests.iter().map(|b| transition(b, common, dest)))
        .collect();
    let after: Vec<D3D12_RESOURCE_BARRIER> = sources
        .iter()
        .map(|b| transition(b, source, common))
        .chain(dests.iter().map(|b| transition(b, dest, common)))
        .collect();
    unsafe {
        let uav = crate::host::scoped_uav_barriers(sources.iter().copied().chain(dests.iter().copied()));
        if !uav.is_empty() {
            crate::barstat::rb(list, &uav);
        }
        crate::barstat::rb(list, &before);
        for &(to, at, from, offset, len) in copies {
            list.CopyBufferRegion(to, at, from, offset, len);
        }
        crate::barstat::rb(list, &after);
    }
}

fn placed_order() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LEILA_PLACED_ORDER") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_PLACED_ORDER").is_none_or(|v| v != "0"))
}

fn placed_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_PLACED_READS"))
}

fn placed_fills() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_PLACED_FILLS"))
}

fn placed_source_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_PLACED_SOURCE_GUARD"))
}

fn read_behind_placed(does: &mut [Does], written: &[(usize, usize)]) -> usize {
    let placed: Vec<(usize, (usize, usize), usize)> = does
        .iter()
        .enumerate()
        .filter_map(|(i, d)| match *d {
            Does::Placed { dst, src, len } => Some((i, (dst, dst + len), src)),
            _ => None,
        })
        .collect();
    if placed.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in 0..does.len() {
        let Does::Fill { src, len, asked, to: true, slot } = does[i] else {
            continue;
        };
        let (mut at, mut before, mut waits) = (src, i, asked);
        let found = loop {
            let Some(&(p, to, from)) = placed.iter().rev().find(|&&(p, to, _)| p < before && meet(to, (at, at + len))) else {
                break before < i;
            };
            let copies = &does[p + 1..before];
            let between =
                |range: (usize, usize)| copies.iter().any(|d| matches!(*d, Does::Copy { dst, len: n, .. } if meet((dst, dst + n), range)));
            if at < to.0 || at + len > to.1 || between((at, at + len)) {
                break false;
            }
            waits |= touches(written, to.0, to.1) || touches(written, from, from + (to.1 - to.0));
            (at, before) = (from + (at - to.0), p);
            if between((at, at + len)) {
                break false;
            }
        };
        if found && waits {
            does[i] = Does::Fill { src: at, len, asked: true, to: true, slot };
            moved += 1;
        }
    }
    if moved > 0 {
        DONE[4].fetch_add(moved as u64, Ordering::Relaxed);
    }
    moved
}

const PLACED_READER: &str = "a step other than a fill done on the card reads what a copy at its place writes";

fn placed_read_on_cpu(does: &[Does], written: &[(usize, usize)]) -> bool {
    does.iter().enumerate().any(|(p, d)| {
        let Does::Placed { dst, src, len } = *d else {
            return false;
        };
        if !touches(written, src, src + len) && !touches(written, dst, dst + len) {
            return false;
        }
        let to = (dst, dst + len);
        does.iter().enumerate().any(|(i, r)| match *r {
            Does::Read { from, to: end, .. } => meet((from, end), to),
            Does::Copy { src, len: n, .. } | Does::Fill { src, len: n, .. } => meet((src, src + n), to),
            Does::Placed { src, len: n, .. } => i != p && meet((src, src + n), to),
            _ => false,
        })
    })
}

const PLACED_SOURCE: &str = "a copy at its place takes its source on the CPU where flights may write";

fn placed_source_written(written: &[(usize, usize)], runs: &[&HostList]) -> bool {
    runs.iter().any(|list| {
        list.deferred()
            .copies
            .iter()
            .any(|step| matches!(step, Step::Placed(p) if matches!(p.waits(written), place::Waits::Yes)))
    })
}

const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

const BETWEEN: u64 = 4 << 20;

const MOST: usize = 12288;

fn join_gap() -> usize {
    static GAP: OnceLock<usize> = OnceLock::new();
    *GAP.get_or_init(|| std::env::var("LEILA_CARD_STEPS_JOIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

#[derive(Clone, Copy, Debug, Default)]
struct Place {
    from: usize,
    src: usize,
    len: usize,
    level: u32,
    slot: bool,
    at: u64,
}

#[derive(Debug)]
struct Span {
    first: usize,
    src: usize,
    len: usize,
    level: u32,
    at: u64,
}

fn lay_out(places: &mut [Place], gap: usize) -> Vec<Span> {
    let mut order: Vec<usize> = (0..places.len()).collect();
    if gap > 0 {
        order.sort_by_key(|&i| (places[i].from, places[i].level, places[i].src));
    }
    let mut spans: Vec<Span> = Vec::new();
    let mut open = false;
    let mut end = 0u64;
    for i in order {
        let p = places[i];
        let mirrored = gap > 0 && (!p.slot || p.src.is_multiple_of(256));
        let joins = open
            && mirrored
            && spans.last().is_some_and(|s| {
                places[s.first].from == p.from && s.level == p.level && p.src.saturating_sub(s.src + s.len) <= gap
            });
        if joins {
            let s = spans.last_mut().unwrap_or_else(|| unreachable!());
            s.len = s.len.max(p.src + p.len - s.src);
            places[i].at = s.at + (p.src - s.src) as u64;
            end = end.max(s.at + s.len as u64);
        } else {
            let base = end.next_multiple_of(256);
            let at = if mirrored { base + (p.src % 256) as u64 } else { base };
            places[i].at = at;
            spans.push(Span { first: i, src: p.src, len: p.len, level: p.level, at });
            end = at + p.len as u64;
            open = mirrored;
        }
    }
    spans
}

#[derive(Clone)]
pub(super) enum FillTo {
    Slot(usize, u32),
    Buffer(ID3D12Resource, u64),
}

pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Late::Run(flight) => {
                for (shadow, ranges) in &flight.back {
                    out.extend(ranges.iter().map(|&(from, to)| Writer {
                        shadow: Some(shadow.clone()),
                        from,
                        to,
                        copy: false,
                    }));
                }
                for &i in &flight.order {
                    for &(_, at, shape) in &flight.lists[i].host().deferred().backs {
                        out.push(Writer {
                            shadow: None,
                            from: at,
                            to: at + shape.guest_bytes(),
                            copy: false,
                        });
                    }
                }
                out.extend(flight.texture_back_ranges.iter().map(|&(from, to)| Writer {
                    shadow: None,
                    from,
                    to,
                    copy: false,
                }));
                out.extend(flight.own.iter().flat_map(Taken::copied));
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.line.iter().filter_map(|l| match l {
        Late::Run(flight) => flight.own.as_ref(),
        _ => None,
    });
    let landing = line.landing.iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    copied_reads(copies, runs, None).is_some()
}

fn forward_on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("LEILA_CARD_FORWARD") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_CARD_FORWARD"))
}

pub(super) struct Forward {
    from: Arc<Shadow>,
    to: Arc<Shadow>,
    at: usize,
    end: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Seen {
    host: bool,
    copy: (u64, u64),
    other: (u64, u64),
}

const REFRESHED: &str = "a copy done on the card is refreshed through another host copy";
const READ_ON_CPU: &str = "a copy done on the card is read on the CPU by a step of ours (rectangle vertices, movie planes)";

impl Seen {
    fn why(&self) -> &'static str {
        if self.host { READ_ON_CPU } else { REFRESHED }
    }

    #[cfg(feature = "diagnostics")]
    fn named(&self) -> &'static str {
        static NAMED: Mutex<Option<std::collections::HashMap<Seen, &'static str>>> = Mutex::new(None);
        let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        if let Some(why) = named.get(self) {
            return why;
        }
        if named.len() >= 256 {
            return self.why();
        }
        let (start, len) = self.copy;
        let why = if self.host {
            format!("{READ_ON_CPU}; the copy into {start:#x}+{len:#x}")
        } else {
            let (other, other_len) = self.other;
            format!("{REFRESHED}; the copy into {start:#x}+{len:#x}, the one refreshed {other:#x}+{other_len:#x}")
        };
        let why: &'static str = Box::leak(why.into_boxed_str());
        named.insert(*self, why);
        why
    }
}

fn copied_reads(copies: &[Writer], runs: &[&HostList], mut forwards: Option<&mut Vec<Forward>>) -> Option<Seen> {
    if copies.is_empty() {
        return None;
    }
    let span = |w: &Writer| w.shadow.as_ref().map_or((0, 0), |s| s.span());
    for list in runs {
        for step in list.deferred().copies.iter() {
            match step {
                Step::Refresh(shadow, at, len) => {
                    for w in copies.iter().filter(|w| meet((w.from, w.to), (*at, *at + *len))) {
                        if w.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, shadow)) {
                            continue;
                        }
                        let (start, size) = shadow.span();
                        let (from, to) = (w.from.max(*at).max(start as usize), w.to.min(*at + *len).min((start + size) as usize));
                        if let (Some(forwards), Some(copy)) = (forwards.as_deref_mut(), &w.shadow)
                            && (from >= to || (!shadow.carded() && !shadow.in_place() && !shadow.writes_pending_in(from, to)))
                        {
                            if from < to {
                                forwards.push(Forward {
                                    from: copy.clone(),
                                    to: shadow.clone(),
                                    at: from,
                                    end: to,
                                });
                            }
                            continue;
                        }
                        return Some(Seen {
                            host: false,
                            copy: span(w),
                            other: (start, size),
                        });
                    }
                }
                Step::Host(_, (from, to)) => {
                    if let Some(w) = copies.iter().find(|w| meet((w.from, w.to), (*from, *to))) {
                        return Some(Seen {
                            host: true,
                            copy: span(w),
                            other: (0, 0),
                        });
                    }
                }
                Step::Plane((at, len), _) => {
                    if let Some(w) = copies.iter().find(|w| meet((w.from, w.to), (*at, at.saturating_add(*len)))) {
                        return Some(Seen {
                            host: true,
                            copy: span(w),
                            other: (0, 0),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    None
}

static COPIED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    Fill { src: usize, len: usize, asked: bool, to: bool, slot: bool },
    Read { from: usize, to: usize, asked: bool },
    Refresh { shadow: usize, from: usize, to: usize },
    Placed { dst: usize, src: usize, len: usize },
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

fn plan_with(
    does: &[Does],
    stage: u32,
    by_order: bool,
    serve: bool,
    behind: &mut Option<(usize, usize)>,
    served: &mut Vec<(usize, usize)>,
) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (LEILA_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    let mut taken = vec![false; does.len()];
    let (mut read, mut written) = (Vec::new(), Vec::new());
    let mut more = Vec::new();
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked: true, .. } | Does::Fill { asked: true, .. } => more.push(i),
            _ => {}
        }
    }
    while !more.is_empty() {
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            taken[i] = true;
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                reads.push(r);
                writes.push(w);
            }
        }
        join_ranges(&mut read, reads);
        if writes.iter().any(|w| w.0 < w.1) {
            join_ranges(&mut written, writes);
        }
        if taken.iter().filter(|t| **t).count() > MOST {
            return Err("too many steps depend on it");
        }
        for (i, d) in does.iter().enumerate() {
            if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                continue;
            }
            if let Some((r, w)) = reads_writes(d)
                && (touched(&written, r) || touched(&written, w) || touched(&read, w))
            {
                more.push(i);
            }
        }
    }
    let mut given = vec![false; does.len()];
    if serve {
        served_fills(does, &taken, served);
        for &(i, _) in served.iter() {
            given[i] = true;
        }
    }
    for (p, d) in does.iter().enumerate() {
        if let Does::Placed { dst, src, len } = *d
            && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
        {
            let (to, from) = ((dst, dst + len), (src, src + len));
            let in_the_way = |i: usize| {
                !given[i]
                    && reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
            };
            let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
            *behind = found.map(|i| (p, i));
            if !by_order || found.is_some() {
                return Err(BEHIND_PLACED);
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i] && !given[i]).collect();
    let mut behind: Vec<(usize, usize)> = Vec::new();
    for (i, d) in does.iter().enumerate() {
        if taken[i] {
            if let Some((_, w)) = reads_writes(d)
                && w.0 < w.1
            {
                join_ranges(&mut behind, [w]);
            }
            continue;
        }
        match *d {
            Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                return Err("a texture or expanded vertices read what it writes");
            }
            Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
            }
            _ => {}
        }
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        let ahead: Box<dyn Iterator<Item = usize>> =
            if writes { Box::new(0..out.len()) } else { Box::new(copies.iter().copied()) };
        for k in ahead {
            let (j, at): (usize, u32) = out[k];
            let Some((jr, jw)) = reads_writes(&does[j]) else {
                continue;
            };
            if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                level = at + 1;
            }
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

fn served_fills(does: &[Does], taken: &[bool], served: &mut Vec<(usize, usize)>) {
    let placed: Vec<(usize, (usize, usize), bool)> = does
        .iter()
        .enumerate()
        .filter_map(|(p, d)| match *d {
            Does::Placed { dst, len, .. } => Some((p, (dst, dst + len))),
            _ => None,
        })
        .map(|(p, to)| {
            let read_on_cpu = does.iter().enumerate().skip(p + 1).any(|(i, d)| {
                !taken[i]
                    && match *d {
                        Does::Read { from, to: end, .. } => meet((from, end), to),
                        Does::Placed { src, len: n, .. } => meet((src, src + n), to),
                        _ => reads_writes(d).is_some_and(|(r, _)| meet(r, to)),
                    }
            });
            (p, to, !read_on_cpu)
        })
        .collect();
    if !placed.iter().any(|&(.., can)| can) {
        return;
    }
    for (i, d) in does.iter().enumerate() {
        let Does::Fill { src, len, slot: true, .. } = *d else {
            continue;
        };
        let reads = (src, src + len);
        if !taken[i] || len == 0 {
            continue;
        }
        let last = placed.iter().rev().find(|&&(p, to, _)| p < i && meet(to, reads));
        if let Some(&(p, to, true)) = last
            && to.0 <= reads.0
            && reads.1 <= to.1
        {
            served.push((i, p));
        }
    }
}

fn elsewhere(does: &[Does], shadow: usize, from: usize, to: usize) -> bool {
    does.iter().any(|d| match *d {
        Does::Refresh { shadow: s, from: a, to: b } => s != shadow && meet((a, b), (from, to)),
        _ => false,
    })
}

fn holder(writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let mut found: Option<&Arc<Shadow>> = None;
    for w in writers.iter().filter(|w| meet((w.from, w.to), (from, to))) {
        match (&w.shadow, found) {
            (None, _) => return Err("a read-back or a value behind a flight is written there"),
            (Some(s), Some(f)) if !Arc::ptr_eq(s, f) => return Err("flights write it through two host copies"),
            (Some(s), _) => found = Some(s),
        }
    }
    let shadow = match found {
        Some(s) => s.clone(),
        None => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

fn does_of(written: &[(usize, usize)], runs: &[&HostList]) -> (Vec<Does>, Vec<(usize, usize)>) {
    let mut does = Vec::new();
    let mut steps = Vec::new();
    let forwards = place::forwards(written, runs);
    for (n, list) in runs.iter().enumerate() {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            does.push(match step {
                &Step::Copy(dst, src, len) => Does::Copy {
                    dst,
                    src,
                    len,
                    asked: copy_blocked(written, dst, src, len).is_some(),
                },
                Step::Fill(_, src, len, to) => Does::Fill {
                    src: *src,
                    len: *len,
                    asked: read_blocked(written, *src, *len) && !place::forwarded(&forwards, n, i),
                    to: to.is_some(),
                    slot: matches!(to, Some(FillTo::Slot(..))),
                },
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    Does::Read {
                        from: at,
                        to: at + len,
                        asked: touches(written, at, at + len),
                    }
                }
                &Step::Plane((at, len), _) => Does::Read {
                    from: at,
                    to: at.saturating_add(len),
                    asked: touches(written, at, at.saturating_add(len)),
                },
                &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: false },
                Step::Refresh(shadow, at, len) => Does::Refresh {
                    shadow: Arc::as_ptr(shadow) as usize,
                    from: *at,
                    to: *at + *len,
                },
                Step::Run(_) => Does::Run,
                Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
                Step::GpuWrite(..) | Step::GpuOwned(..) | Step::Host(..) => continue,
            });
            steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
        }
    }
    (does, steps)
}

pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !(placed_order() || placed_fills()) || runs.len() < 2 {
        return None;
    }
    let first = runs.iter().position(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_))))?;
    if first + 1 == runs.len() {
        return None;
    }
    let written = line().blocking().clone();
    blocked_by(&written, runs, false)?;
    let (does, steps) = does_of(&written, runs);
    let mut behind = None;
    if plan_with(&does, stage(), true, placed_fills(), &mut behind, &mut Vec::new()) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    let place = |i: usize| runs.iter().position(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[i].0);
    let cut = place(placed)? + 1;
    (place(reader)? >= cut).then_some(cut)
}

fn mapped(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        known.contains_key(&page) || {
            let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
            if there {
                known.insert(page, ());
            }
            there
        }
    })
}

type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;

fn fill_to(runs: &[&HostList], step: (usize, usize)) -> Option<FillTo> {
    let list = runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == step.0)?;
    match list.deferred().copies.get(step.1)? {
        Step::Fill(_, _, _, to) => to.clone(),
        _ => None,
    }
}

struct Shown {
    heap: usize,
    index: u32,
    shadow: Arc<Shadow>,
    gpu: u64,
    len: u32,
}

static SERVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn show_placed(
    written: &[(usize, usize)],
    runs: &[&HostList],
    does: &[Does],
    steps: &[(usize, usize)],
    served: &[(usize, usize)],
) -> Result<Vec<Shown>, &'static str> {
    const ALIGN: u64 = 256;
    let mut shown = Vec::with_capacity(served.len());
    for &(i, p) in served {
        let Does::Fill { src, len, .. } = does[i] else {
            continue;
        };
        let slot = match fill_to(runs, steps[i]) {
            Some(FillTo::Slot(heap, index)) => Some((heap, index)),
            _ => None,
        };
        let placed = runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[p].0).and_then(|list| {
            match list.deferred().copies.get(steps[p].1) {
                Some(Step::Placed(placed)) => Some((placed.shadow.clone(), matches!(placed.waits(written), place::Waits::Yes))),
                _ => None,
            }
        });
        let view = (len as u64).min(64 << 10).next_multiple_of(ALIGN);
        match (slot, placed) {
            (Some((heap, index)), Some((shadow, false)))
                if !shadow.in_place()
                    && shadow.gpu(src as u64).is_multiple_of(ALIGN)
                    && shadow.offset(src as u64) + view <= shadow.width() =>
            {
                let gpu = shadow.gpu(src as u64);
                shown.push(Shown { heap, index, shadow, gpu, len: len as u32 });
            }
            _ => return Err("a fill behind a copy at its place cannot be shown that copy's bytes"),
        }
    }
    Ok(shown)
}

struct Op {
    from: (Arc<Shadow>, usize),
    len: usize,
    at: u64,
    level: u32,
    to: To,
}

enum To {
    Copy(Arc<Shadow>, usize),
    Slot(usize, u32),
    Buffer(ID3D12Resource, u64),
}

fn record(
    first_uav: Option<&[&ID3D12Resource]>,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for (all, list) in [(reads, &mut sources), (writes, &mut dests)] {
        for &(buffer, ..) in all {
            if !list.iter().any(|b| b.as_raw() == buffer.as_raw()) {
                list.push(buffer);
            }
        }
    }
    let both = |b: &ID3D12Resource| dests.iter().any(|d| d.as_raw() == b.as_raw());
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut barriers = vec![transition(between, dest, constants)];
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    unsafe {
        if let Some(extra_uav) = first_uav {
            let uav = crate::host::scoped_uav_barriers(
                sources.iter().copied().chain(dests.iter().copied()).chain(extra_uav.iter().copied()),
            );
            if !uav.is_empty() {
                crate::barstat::rb(list, &uav);
            }
        } else {
            crate::barstat::rb(list, &[transition(between, constants, dest)]);
        }
        for &(buffer, offset, at, len) in reads {
            { let _m = crate::marks::copy(list, "ours: card steps, reads"); list.CopyBufferRegion(between, at, buffer, offset, len); }
        }
        crate::barstat::rb(list, &barriers);
        for &(buffer, offset, at, len) in writes {
            { let _m = crate::marks::copy(list, "ours: card steps, writes"); list.CopyBufferRegion(buffer, offset, between, at, len); }
        }
        if !done.is_empty() {
            crate::barstat::rb(list, &done);
        }
    }
}

struct Own {
    list: HostList,
    between: ID3D12Resource,
    back: Option<ID3D12Resource>,
}

unsafe impl Send for Own {}

static POOL: Mutex<Vec<Own>> = Mutex::new(Vec::new());

fn pool_kept() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("LEILA_CARD_STEPS_KEPT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(usize::MAX))
}

static DONE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) struct Taken {
    own: Own,
    steps: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
    _forwards: Vec<Forward>,
    sent: Vec<(usize, usize, u64)>,
    cpu: Vec<(usize, usize, usize)>,
    put_off: Vec<(usize, usize, usize)>,
    slots: Option<Slots>,
}

mod late {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    const PAGE: usize = 4096;

    static PAGES: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
    static FORGOTTEN: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
    static HELD: Mutex<Vec<(usize, Vec<u8>)>> = Mutex::new(Vec::new());
    pub(super) static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_CARD_STEPS_LEARN").is_some_and(|v| v == "1"))
    }

    pub(super) fn forget() -> u32 {
        static N: OnceLock<u32> = OnceLock::new();
        *N.get_or_init(|| std::env::var("LEILA_LEARN_FORGET").ok().and_then(|v| v.parse().ok()).unwrap_or(8))
    }

    pub(super) fn written(from: usize, to: usize) -> bool {
        let pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        pages.as_ref().is_some_and(|p| (from / PAGE..to.div_ceil(PAGE)).any(|page| p.contains_key(&page)))
    }

    pub(super) fn hold(src: usize, len: usize) {
        let mut now = vec![0; len];
        if crate::host::read_into(src as *const u8, &mut now) {
            HELD.lock().unwrap_or_else(|e| e.into_inner()).push((src, now));
        }
    }

    pub(super) fn waited(waited: bool) {
        let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
        if !waited || held.is_empty() {
            return;
        }
        let n = forget();
        let mut now = Vec::new();
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pages) = pages.as_mut() else { return };
        for (src, then) in held {
            now.clear();
            now.resize(then.len(), 0);
            if !crate::host::read_into(src as *const u8, &mut now) {
                continue;
            }
            COUNTS[8].fetch_add(1, Ordering::Relaxed);
            let same = now == then;
            if !same {
                COUNTS[9].fetch_add(1, Ordering::Relaxed);
            }
            for page in src / PAGE..(src + then.len()).div_ceil(PAGE) {
                let Some(clean) = pages.get_mut(&page) else { continue };
                *clean = if same { *clean + 1 } else { 0 };
                let mut forgotten = FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner());
                let times = forgotten.get_or_insert_with(Default::default).entry(page).or_insert(0);
                if *clean < n.saturating_mul(1 << (*times).min(10)) {
                    continue;
                }
                *times += 1;
                drop(forgotten);
                let waits = *clean;
                pages.remove(&page);
                COUNTS[10].fetch_add(1, Ordering::Relaxed);
                tracing::info!(
                    page = format_args!("{:#x}", page * PAGE),
                    fill = format_args!("{src:#x}+{:#x}", then.len()),
                    "card steps: a learned page was found the same after {waits} waits running (LEILA_LEARN_FORGET); \
                     fills there go on the card again"
                );
            }
        }
    }

    #[cfg(test)]
    pub(super) fn forget_pages(from: usize, to: usize) {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pages.as_mut() {
            for page in from / PAGE..to.div_ceil(PAGE) {
                p.remove(&page);
            }
        }
    }

    pub(super) fn landed(sent: &[(usize, usize, u64)], back: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) {
        use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
        let Some(end) = sent.iter().map(|&(_, len, at)| at as usize + len).max() else {
            return;
        };
        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        if unsafe { back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: end }), Some(&mut mapped)) }.is_err() || mapped.is_null() {
            return;
        }
        compare(sent, unsafe { std::slice::from_raw_parts(mapped as *const u8, end) });
        unsafe { back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    }

    pub(super) fn compare(sent: &[(usize, usize, u64)], card: &[u8]) {
        let mut now = Vec::new();
        for &(src, len, at) in sent {
            let Some(read) = card.get(at as usize..at as usize + len) else { continue };
            now.clear();
            now.resize(len, 0);
            if !crate::host::read_into(src as *const u8, &mut now) {
                continue;
            }
            COUNTS[0].fetch_add(1, Ordering::Relaxed);
            if now == read {
                continue;
            }
            COUNTS[1].fetch_add(1, Ordering::Relaxed);
            learn(src, src + len, "on the card");
        }
    }

    pub(super) fn landed_cpu(cpu: &[(usize, usize, usize)]) {
        let mut now = Vec::new();
        for &(dst, src, len) in cpu {
            now.clear();
            now.resize(len, 0);
            if !crate::host::read_into(src as *const u8, &mut now) {
                continue;
            }
            let read = unsafe { std::slice::from_raw_parts(dst as *const u8, len) };
            COUNTS[4].fetch_add(1, Ordering::Relaxed);
            if now == read {
                continue;
            }
            COUNTS[5].fetch_add(1, Ordering::Relaxed);
            learn(src, src + len, "on the CPU");
        }
    }

    fn learn(from: usize, to: usize, by: &str) {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        let pages = pages.get_or_insert_with(Default::default);
        for page in from / PAGE..to.div_ceil(PAGE) {
            if pages.insert(page, 0).is_none() {
                COUNTS[3].fetch_add(1, Ordering::Relaxed);
                let forgotten = FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner());
                let again = forgotten.as_ref().is_some_and(|f| f.get(&page).is_some_and(|&t| t > 0));
                if again {
                    COUNTS[11].fetch_add(1, Ordering::Relaxed);
                }
                tracing::info!(
                    page = format_args!("{:#x}", page * PAGE),
                    fill = format_args!("{from:#x}+{:#x}", to - from),
                    by,
                    again,
                    "card steps: the title wrote a constant buffer after the submission that reads it was sent; fills \
                     there wait from now on"
                );
            }
        }
    }

    #[cfg(test)]
    pub(super) fn reset() {
        *PAGES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

const WRITTEN_LATE: &str = "a fill reads a place the title was found writing after sending";

pub(super) fn waited(waited: bool) {
    if late::on() && late::forget() > 0 {
        late::waited(waited);
    }
}

pub(super) mod put_off {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Device, ID3D12Fence};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

    pub(in super::super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_LATE_FILLS").is_some_and(|v| v == "1"))
    }

    struct Fence(ID3D12Fence);
    unsafe impl Send for Fence {}
    unsafe impl Sync for Fence {}

    struct Job {
        card: Fence,
        after: u64,
        fills: Vec<(usize, usize, usize)>,
        value: u64,
    }

    static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
    static MOVED: Condvar = Condvar::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn ours(device: &ID3D12Device) -> Option<&'static Fence> {
        static OURS: OnceLock<Option<Fence>> = OnceLock::new();
        OURS.get_or_init(|| {
            let fence = Fence(unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?);
            let signals = Fence(fence.0.clone());
            if let Err(e) = std::thread::Builder::new().name("leila-late-fills".into()).spawn(move || worker(signals)) {
                tracing::warn!(error = %e, "no thread for fills put off to the card's turn: they are done when prepared");
                return None;
            }
            tracing::info!("fills on learned pages are done when the card gets to their submission (LEILA_LATE_FILLS=1)");
            Some(fence)
        })
        .as_ref()
    }

    pub(in super::super) fn send(
        device: &ID3D12Device,
        card: &ID3D12Fence,
        after: u64,
        fills: Vec<(usize, usize, usize)>,
    ) -> Option<(ID3D12Fence, u64)> {
        let Some(fence) = ours(device) else {
            for &(dst, src, len) in &fills {
                crate::host::copy_mapped(dst as *mut u8, src as *const u8, len, false);
            }
            return None;
        };
        super::late::COUNTS[6].fetch_add(fills.len() as u64, Ordering::Relaxed);
        super::late::COUNTS[7].fetch_add(1, Ordering::Relaxed);
        let value = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
        JOBS.lock().unwrap_or_else(|e| e.into_inner()).push_back(Job {
            card: Fence(card.clone()),
            after,
            fills,
            value,
        });
        MOVED.notify_one();
        Some((fence.0.clone(), value))
    }

    fn worker(signals: Fence) {
        crate::cores::keep_on_fast_cores("leila-late-fills");
        let event: Option<HANDLE> = unsafe { CreateEventW(None, false, false, None) }.ok();
        loop {
            let job = {
                let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = jobs.pop_front() {
                        break job;
                    }
                    jobs = MOVED.wait(jobs).unwrap_or_else(|e| e.into_inner());
                }
            };
            unsafe {
                if job.card.0.GetCompletedValue() < job.after {
                    match event {
                        Some(event) if job.card.0.SetEventOnCompletion(job.after, event).is_ok() => {
                            WaitForSingleObject(event, INFINITE);
                        }
                        _ => {
                            while job.card.0.GetCompletedValue() < job.after {
                                std::thread::yield_now();
                            }
                        }
                    }
                }
            }
            let fills = std::panic::AssertUnwindSafe(&job.fills);
            let done = std::panic::catch_unwind(|| {
                for &(dst, src, len) in fills.iter() {
                    crate::host::copy_mapped(dst as *mut u8, src as *const u8, len, false);
                }
            });
            if done.is_err() {
                tracing::warn!("a fill put off to the card's turn failed: the card runs its submission anyway");
            }
            std::sync::atomic::fence(Ordering::SeqCst);
            let _ = unsafe { signals.0.Signal(job.value) };
        }
    }
}

pub(super) struct Slots {
    ops: Vec<(usize, u32, u64, u32)>,
    between: ID3D12Resource,
    parts: usize,
}

unsafe impl Send for Slots {}

impl Slots {
    pub(super) fn write(self) {
        let Slots { ops, between, parts } = self;
        let buffer_gpu = unsafe { between.GetGPUVirtualAddress() };
        crate::land::each_view(true, parts, &|part| {
            crate::descriptor::constant_slots_batch(
                &between,
                buffer_gpu,
                ops.iter()
                    .copied()
                    .filter(|&(_, index, _, _)| index as usize / 4 % parts == part),
            );
        });
    }
}

impl Taken {
    pub(super) fn list(&self) -> &HostList {
        &self.own.list
    }

    pub(super) fn slots(&mut self) -> Option<Slots> {
        self.slots.take()
    }

    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        self.steps.contains(&(std::ptr::from_ref(list) as usize, i))
    }

    pub(super) fn put_off(&self) -> Vec<(usize, usize, usize)> {
        self.put_off.clone()
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    pub(super) fn landed(self) {
        if late::on() {
            if let Some(back) = &self.own.back {
                late::landed(&self.sent, back);
            }
            late::landed_cpu(&self.cpu);
        }
        self.own.list.deferred().clear();
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < pool_kept() {
            pool.push(self.own);
        } else {
            drop(pool);
            drop(self.own);
        }
    }
}

impl Host {
    pub(super) fn card_steps(&self, runs: &[&HostList], later: bool) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let copying = three() && runs.iter().any(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Copy(..))));
        let (written, copies) = {
            let line = line();
            if line.blocking().is_empty() && !copying {
                return None;
            }
            (line.blocking().clone(), copies(&line))
        };
        let blocked = blocked_by(&written, runs, false).is_some();
        let mut forwards = Vec::new();
        let seen = copied_reads(&copies, runs, forward_on().then_some(&mut forwards));
        if let Some(seen) = seen {
            COPIED[usize::from(seen.host)].fetch_add(1, Ordering::Relaxed);
        }
        let stage2 = blocked || seen.is_some() || !forwards.is_empty();
        if !stage2 && !copying {
            return None;
        }
        let taken = match seen {
            Some(seen) => Err(seen.why()),
            None => self.take_steps(&written, runs, forwards, later, stage2),
        };
        match taken {
            Ok(taken) => taken,
            Err(why) if !stage2 => {
                count3(why);
                None
            }
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                #[cfg(feature = "diagnostics")]
                refused(seen.map_or(why, |seen| seen.named()));
                let _ = why;
                None
            }
        }
    }

    fn take_steps(
        &self,
        written: &[(usize, usize)],
        runs: &[&HostList],
        forwards: Vec<Forward>,
        later: bool,
        stage2: bool,
    ) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        let (mut does, steps) = does_of(written, runs);
        let guard = stage2 && placed_source_guard();
        if guard && placed_source_written(written, runs) {
            return Err(PLACED_SOURCE);
        }
        let serve = placed_fills();
        let by_source = stage2 && !serve && placed_reads() && read_behind_placed(&mut does, written) > 0;
        if (by_source || guard && !serve) && placed_read_on_cpu(&does, written) {
            return Err(PLACED_READER);
        }
        let mut served = Vec::new();
        let chosen = if stage2 {
            plan_with(&does, stage(), placed_order() || by_source || serve, serve, &mut None, &mut served)?
        } else {
            Vec::new()
        };
        let mut copies3: Vec<(usize, Arc<Shadow>, Arc<Shadow>)> = Vec::new();
        if three() {
            let mut by2 = vec![false; does.len()];
            for i in chosen.iter().map(|&(i, _)| i).chain(served.iter().map(|&(i, _)| i)) {
                by2[i] = true;
            }
            let mut room = HashMap::default();
            let mut cands = Vec::new();
            let mut sides = Vec::new();
            for (i, d) in does.iter().enumerate() {
                let Does::Copy { dst, src, len, asked: false } = *d else {
                    continue;
                };
                if by2[i] {
                    continue;
                }
                THREE[2].fetch_add(1, Ordering::Relaxed);
                let (from, to) = (side3(src, len), side3(dst, len));
                let card = from.0 == Side::Card && to.0 == Side::Card;
                let (s, t) = (from.1.clone(), to.1.clone());
                let flights = card
                    && (s.as_ref().is_some_and(|s| s.writes_pending_in(src, src + len))
                        || t.as_ref().is_some_and(|t| t.writes_pending_in(dst, dst + len)));
                cands.push(Cand {
                    i,
                    src: from.0,
                    dst: to.0,
                    dst_copy: t.as_ref().map_or(0, |t| Arc::as_ptr(t) as usize),
                    src_buf: s.as_ref().map_or(0, |s| s.buffer.as_raw() as usize),
                    dst_buf: t.as_ref().map_or(0, |t| t.buffer.as_raw() as usize),
                    lands: t.as_ref().is_some_and(|t| t.declared_writes_land()),
                    flights,
                    heap: card && crate::descriptor::in_shader_heap(dst, len),
                    mapped: !card || mapped(src, src + len, &mut room) && mapped(dst, dst + len, &mut room),
                });
                sides.push((s, t));
            }
            let picked = pick3(&does, &cands, |dst, len| {
                crate::resource::placed_texture_over(dst as u64, (dst + len) as u64)
            });
            for ((c, why), (s, t)) in cands.iter().zip(picked).zip(sides) {
                match (why, s, t) {
                    (Ok(()), Some(s), Some(t)) => copies3.push((c.i, s, t)),
                    (Err(why), ..) => count3(why),
                    (Ok(()), ..) => count3(R3_NONE),
                }
            }
        }
        let mut learned = Vec::new();
        if stage2 && late::on() {
            learned = (0..does.len())
                .filter(|&i| matches!(does[i], Does::Fill { src, len, .. } if late::written(src, src + len)))
                .collect();
        }
        if !learned.is_empty()
            && (!put_off::on()
                || learned.iter().any(|&i| {
                    matches!(does[i], Does::Fill { asked: true, .. }) || chosen.iter().any(|&(c, _)| c == i)
                }))
        {
            late::COUNTS[2].fetch_add(1, Ordering::Relaxed);
            if late::forget() > 0 {
                for d in &does {
                    if let Does::Fill { src, len, .. } = *d
                        && late::written(src, src + len)
                    {
                        late::hold(src, len);
                    }
                }
            }
            return Err(WRITTEN_LATE);
        }
        if chosen.is_empty() && served.is_empty() && forwards.is_empty() && copies3.is_empty() {
            return Ok(None);
        }
        let shown = show_placed(written, runs, &does, &steps, &served)?;
        spent.next("steps on the card: what holds their bytes");
        let mut writers = {
            let line = line();
            let mut all = writers(&line.line);
            all.extend(line.landing.iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            all
        };
        let mut ops: Vec<Op> = Vec::with_capacity(chosen.len());
        let mut places: HashMap<(usize, usize, usize, u32), usize> = HashMap::default();
        let mut read_at: Vec<Place> = Vec::new();
        let mut read_from: Vec<Arc<Shadow>> = Vec::new();
        let mut held: HashMap<(usize, usize), Arc<Shadow>> = HashMap::default();
        let mut room = HashMap::default();
        for &(i, level) in &chosen {
            let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
                continue;
            };
            let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
                continue;
            };
            if len == 0 {
                return Err("nothing to read");
            }
            let from = match held.get(&(src, len)) {
                Some(from) => from.clone(),
                None => {
                    let from = holder(&writers, src, src + len)?;
                    held.insert((src, len), from.clone());
                    from
                }
            };
            let to = match does[i] {
                Does::Copy { .. } => {
                    let to = holder(&writers, dst, dst + len)?;
                    if elsewhere(&does, Arc::as_ptr(&to) as usize, dst, dst + len) {
                        return Err("another host copy of what it writes is read");
                    }
                    if !mapped(dst, dst + len, &mut room) {
                        return Err("not all of what it writes is mapped");
                    }
                    writers.push(Writer {
                        shadow: Some(to.clone()),
                        from: dst,
                        to: dst + len,
                        copy: true,
                    });
                    held.clear();
                    To::Copy(to, dst)
                }
                _ => match fill_to(runs, steps[i]) {
                    Some(FillTo::Slot(heap, index)) => To::Slot(heap, index),
                    Some(FillTo::Buffer(buffer, offset)) => To::Buffer(buffer, offset),
                    None => continue,
                },
            };
            let place = (Arc::as_ptr(&from) as usize, src, len, level);
            let number = match places.get(&place) {
                Some(&number) => number,
                None => {
                    if !mapped(src, src + len, &mut room) {
                        return Err("not all of what it reads is mapped");
                    }
                    let number = read_at.len();
                    read_at.push(Place { from: place.0, src, len, level, slot: false, at: 0 });
                    read_from.push(from.clone());
                    places.insert(place, number);
                    number
                }
            };
            read_at[number].slot |= matches!(to, To::Slot(..));
            ops.push(Op {
                from: (from, src),
                len,
                at: number as u64,
                level,
                to,
            });
        }
        let read_spans = lay_out(&mut read_at, join_gap());
        let end = read_spans.iter().map(|s| s.at + s.len as u64).max().unwrap_or(0);
        if end > BETWEEN {
            return Err("too much at once");
        }
        for op in &mut ops {
            op.at = read_at[op.at as usize].at;
        }
        let mut end = end.next_multiple_of(256);
        let mut forwarded = Vec::with_capacity(forwards.len());
        for f in &forwards {
            let len = (f.end - f.at) as u64;
            if end + len > BETWEEN {
                return Err("too much at once");
            }
            forwarded.push(end);
            end = (end + len).next_multiple_of(256);
        }
        spent.next("steps on the card: the list");
        let Some(own) = self.own_list() else {
            return Err("no host list or buffer for it");
        };
        let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
        for op in &ops {
            let to = match &op.to {
                To::Copy(to, dst) => Some((to, *dst)),
                _ => None,
            };
            for (shadow, at) in std::iter::once((&op.from.0, op.from.1)).chain(to) {
                let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + op.len));
                (span.1, span.2) = (span.1.min(at), span.2.max(at + op.len));
            }
        }
        for (i, s, t) in &copies3 {
            let Does::Copy { dst, src, len, .. } = does[*i] else {
                continue;
            };
            for (shadow, at) in [(s, src), (t, dst)] {
                let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + len));
                (span.1, span.2) = (span.1.min(at), span.2.max(at + len));
            }
        }
        for (shadow, from, to) in spans.into_values() {
            shadow.refresh(&own.list, from as u64, (to - from) as u64);
        }
        let mut copied = Vec::new();
        for op in &ops {
            if let To::Copy(to, dst) = &op.to {
                to.gpu_writes(&own.list, *dst as u64, op.len as u64);
                copied.push((to.clone(), *dst, *dst + op.len));
            }
        }
        let mut direct = Vec::with_capacity(copies3.len());
        let mut bytes3 = 0u64;
        for (i, s, t) in &copies3 {
            let Does::Copy { dst, src, len, .. } = does[*i] else {
                continue;
            };
            t.gpu_writes(&own.list, dst as u64, len as u64);
            copied.push((t.clone(), dst, dst + len));
            direct.push((&t.buffer, t.offset(dst as u64), &s.buffer, s.offset(src as u64), len as u64));
            bytes3 += len as u64;
        }
        #[cfg(feature = "diagnostics")]
        own.list.note_op(|| {
            format!(
                "{} copies of title memory done on the card and {} brought into other host copies, {end} bytes (LEILA_CARD_STEPS)",
                ops.len(),
                forwards.len()
            )
        });
        let levels = match ops.iter().map(|op| op.level).max() {
            Some(level) => level + 1,
            None => u32::from(!forwards.is_empty()),
        };
        let mut later_uav: Vec<&ID3D12Resource> = Vec::new();
        if levels > 1 {
            for s in read_spans.iter().filter(|s| s.level > 0) {
                later_uav.push(&read_from[s.first].buffer);
            }
            for op in ops.iter().filter(|op| op.level > 0) {
                match &op.to {
                    To::Copy(to, _) => later_uav.push(&to.buffer),
                    To::Buffer(buffer, _) => later_uav.push(buffer),
                    To::Slot(..) => {}
                }
            }
        }
        for level in 0..levels {
            let mut reads: Vec<(&ID3D12Resource, u64, u64, u64)> = read_spans
                .iter()
                .filter(|s| s.level == level)
                .map(|s| {
                    let from = &read_from[s.first];
                    (&from.buffer, from.offset(s.src as u64), s.at, s.len as u64)
                })
                .collect();
            let mut writes = Vec::new();
            for (f, &at) in forwards.iter().zip(&forwarded).filter(|_| level == 0) {
                let len = (f.end - f.at) as u64;
                reads.push((&f.from.buffer, f.from.offset(f.at as u64), at, len));
                writes.push((&f.to.buffer, f.to.offset(f.at as u64), at, len));
            }
            for op in ops.iter().filter(|op| op.level == level) {
                let len = op.len as u64;
                match &op.to {
                    To::Copy(to, dst) => writes.push((&to.buffer, to.offset(*dst as u64), op.at, len)),
                    To::Buffer(buffer, offset) => writes.push((buffer, *offset, op.at, len)),
                    To::Slot(..) => {}
                }
            }
            let first_uav = (level == 0).then_some(later_uav.as_slice());
            record(first_uav, &own.list.list, &own.between, &reads, &writes);
        }
        record3(&own.list.list, &direct);
        let mut sent: Vec<(usize, usize, u64)> = Vec::new();
        if let Some(back) = own.back.as_ref().filter(|_| late::on() && end > 0) {
            { let _m = crate::marks::copy(&*own.list.list, "ours: card steps, back"); unsafe { own.list.list.CopyBufferRegion(back, 0, &own.between, 0, end) }; }
            let mut seen: HashMap<(usize, usize), ()> = HashMap::default();
            for op in ops.iter().filter(|op| !matches!(op.to, To::Copy(..))) {
                if seen.insert((op.from.1, op.len), ()).is_none() {
                    sent.push((op.from.1, op.len, op.at));
                }
            }
        }
        own.list.close();
        let gpu = unsafe { own.between.GetGPUVirtualAddress() };
        spent.next("steps on the card: the slots");
        let parts = if ops.len() < 256 { 1 } else { 8 };
        let slots = if later {
            Some(Slots {
                ops: ops
                    .iter()
                    .filter_map(|op| match op.to {
                        To::Slot(heap, index) => Some((heap, index, gpu + op.at, op.len as u32)),
                        _ => None,
                    })
                    .collect(),
                between: own.between.clone(),
                parts,
            })
        } else {
            crate::land::each_under(parts, &|part| {
                crate::descriptor::constant_slots_batch(
                    &own.between,
                    gpu,
                    ops.iter().filter_map(|op| match op.to {
                        To::Slot(heap, index) if index as usize / 4 % parts == part => {
                            Some((heap, index, gpu + op.at, op.len as u32))
                        }
                        _ => None,
                    }),
                );
            });
            None
        };
        for s in &shown {
            crate::descriptor::constant_slot(s.heap, s.index, &s.shadow.buffer, s.gpu, s.len);
        }
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        SERVED.fetch_add(shown.len() as u64, Ordering::Relaxed);
        READS.fetch_add(read_spans.len() as u64, Ordering::Relaxed);
        COPIED[2].fetch_add(forwards.len() as u64, Ordering::Relaxed);
        COPIED[3].fetch_add(forwards.iter().map(|f| (f.end - f.at) as u64).sum(), Ordering::Relaxed);
        THREE[0].fetch_add(direct.len() as u64, Ordering::Relaxed);
        THREE[1].fetch_add(bytes3, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(&ops);
        spent.end();
        let put_off: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>> =
            learned.iter().map(|&i| steps[i]).collect();
        let steps: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>> = chosen
            .iter()
            .map(|&(i, _)| steps[i])
            .chain(served.iter().map(|&(i, _)| steps[i]))
            .chain(copies3.iter().map(|&(i, ..)| steps[i]))
            .collect();
        let mut cpu = Vec::new();
        let mut later = Vec::new();
        if stage2 && late::on() {
            for list in runs {
                let at = std::ptr::from_ref::<HostList>(list) as usize;
                for (i, step) in list.deferred().copies.iter().enumerate() {
                    if let &Step::Fill(dst, src, len, _) = step
                        && !steps.contains(&(at, i))
                    {
                        cpu.push((dst, src, len));
                        if put_off.contains(&(at, i)) {
                            later.push((dst, src, len));
                        }
                    }
                }
            }
        }
        let mut steps = steps;
        steps.extend(put_off);
        Ok(Some(Taken {
            own,
            steps,
            copied,
            _forwards: forwards,
            sent,
            cpu,
            put_off: later,
            slots,
        }))
    }

    fn own_list(&self) -> Option<Own> {
        let pooled = POOL.lock().unwrap_or_else(|e| e.into_inner()).pop();
        if let Some(own) = pooled {
            own.list.reset();
            return Some(own);
        }
        let between = self.uav_buffer(BETWEEN)?;
        name(&between, || "copies of title memory on the card".into());
        crate::cardledger::retag(&between, crate::cardledger::Kind::Scratch);
        let list = self.new_list().ok()?;
        let back = if late::on() { self.read_back_buffer(BETWEEN) } else { None };
        Some(Own { list, between, back })
    }
}

#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to, dst) => (to.span(), *dst),
            To::Slot(..) | To::Buffer(..) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, op.from.0.span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

static REFUSALS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

fn count_refusal(why: &'static str) {
    let mut all = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

pub(super) fn log(frames: f64) {
    if stage() == 0 {
        return;
    }
    if three() {
        log3(frames);
    }
    let refusals = std::mem::take(&mut *REFUSALS.lock().unwrap_or_else(|e| e.into_inner()));
    if !refusals.is_empty() {
        let all: Vec<String> = refusals.iter().map(|(why, n)| format!("{:.2} {why}", f64::from(*n) / frames)).collect();
        tracing::info!("submissions refused for the card's steps, per frame: {}", all.join("; "));
    }
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (LEILA_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB in {:.1} copies into the buffer between (LEILA_CARD_STEPS_JOIN={}); {:.2} submissions refused \
         and waited; {:.2} fills read where a copy at its place takes its bytes from (LEILA_PLACED_READS)",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        READS.swap(0, Ordering::Relaxed) as f64 / frames,
        join_gap(),
        d[3],
        d[4],
    );
    let c: Vec<f64> = COPIED.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if stage() >= 2 {
        tracing::info!(
            "card steps, copies done on the card read before they landed, per frame (LEILA_CARD_FORWARD={}): {:.2}              submissions refused for a refresh of another host copy, {:.2} for a read on the CPU; {:.2} brought into the              other host copy on the card, {:.1} KB",
            u8::from(forward_on()),
            c[0],
            c[1],
            c[2],
            c[3] / 1024.0,
        );
    }
    let served = SERVED.swap(0, Ordering::Relaxed) as f64 / frames;
    if placed_fills() {
        tracing::info!(
            "fills behind a copy at its place shown that copy's bytes on the card, per frame (LEILA_PLACED_FILLS=1): {served:.2}"
        );
    }
    if late::on() {
        let c: Vec<f64> = late::COUNTS
            .iter()
            .enumerate()
            .map(|(i, c)| if matches!(i, 3 | 10 | 11) { 0.0 } else { c.swap(0, Ordering::Relaxed) as f64 / frames })
            .collect();
        tracing::info!(
            "card steps, places the title writes after sending (LEILA_CARD_STEPS_LEARN), per frame: {:.1} fills on the card \
             and {:.1} on the CPU compared at landing, {:.2} and {:.2} found written again, {:.2} submissions waited for a \
             learned page; {} pages learned; {:.1} fills in {:.2} submissions done when the card got to them \
             (LEILA_LATE_FILLS)",
            c[0],
            c[4],
            c[1],
            c[5],
            c[2],
            late::COUNTS[3].load(Ordering::Relaxed),
            c[6],
            c[7]
        );
        if late::forget() > 0 {
            tracing::info!(
                "card steps, learned pages let go (LEILA_LEARN_FORGET={}), per frame: {:.2} fills of learned pages \
                 compared after their wait, {:.2} found written; in all {} pages forgotten, {} learned again",
                late::forget(),
                c[8],
                c[9],
                late::COUNTS[10].load(Ordering::Relaxed),
                late::COUNTS[11].load(Ordering::Relaxed)
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(from: usize, src: usize, len: usize, level: u32, slot: bool) -> Place {
        Place { from, src, len, level, slot, at: 0 }
    }

    fn laid_out_right(places: &[Place], spans: &[Span]) {
        for p in places {
            assert!(!p.slot || p.at.is_multiple_of(256), "{p:?}");
            spans
                .iter()
                .find(|s| {
                    places[s.first].from == p.from
                        && s.level == p.level
                        && s.src <= p.src
                        && p.src + p.len <= s.src + s.len
                        && s.at + (p.src - s.src) as u64 == p.at
                })
                .unwrap_or_else(|| panic!("no span holds {p:?}: {spans:?}"));
        }
        let mut by_at: Vec<(u64, u64)> = spans.iter().map(|s| (s.at, s.at + s.len as u64)).collect();
        by_at.sort_unstable();
        assert!(by_at.windows(2).all(|w| w[0].1 <= w[1].0), "{by_at:?}");
    }

    #[test]
    fn places_next_to_each_other_are_one_copy() {
        let mut places: Vec<Place> =
            (0..40).map(|n| place(7, 0x1000 + n * 0x300, if n % 2 == 0 { 0x290 } else { 0x1e0 }, 0, true)).collect();
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 1);
        laid_out_right(&places, &spans);
    }

    #[test]
    fn far_places_other_copies_and_levels_are_apart() {
        let mut places = vec![
            place(7, 0x1000, 0x100, 0, true),
            place(7, 0x1100, 0x100, 0, true),
            place(7, 0x1200 + 8192, 0x100, 0, true),
            place(9, 0x1300, 0x100, 0, true),
            place(7, 0x1400, 0x100, 1, false),
        ];
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 4);
        laid_out_right(&places, &spans);
    }

    #[test]
    fn slots_stay_on_256_bytes() {
        let mut places = vec![
            place(7, 0x1000, 0x100, 0, true),
            place(7, 0x1110, 0x40, 0, true),
            place(7, 0x1150, 0x40, 0, false),
            place(7, 0x1200, 0x100, 0, true),
        ];
        let spans = lay_out(&mut places, 4096);
        laid_out_right(&places, &spans);
        assert_eq!(places[1].at % 256, 0);
        assert_eq!(places[2].at % 256, 0x50);
        assert!(spans.len() <= 3, "{spans:?}");
    }

    #[test]
    fn no_gap_is_a_copy_for_each_place() {
        let mut places: Vec<Place> = (0..5).rev().map(|n| place(7, 0x1010 + n * 0x100, 0x80, 0, n % 2 == 0)).collect();
        let spans = lay_out(&mut places, 0);
        assert_eq!(spans.len(), 5);
        assert!(places.iter().enumerate().all(|(i, p)| p.at == i as u64 * 256));
        laid_out_right(&places, &spans);
    }

    #[test]
    fn overlapping_places_share_bytes() {
        let mut places = vec![place(7, 0x2000, 0x200, 0, true), place(7, 0x2100, 0x200, 0, false), place(7, 0x2000, 0x40, 0, true)];
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].len, 0x300);
        laid_out_right(&places, &spans);
    }

    #[test]
    fn largest_join_gap_does_not_wrap() {
        let mut places = vec![place(7, 0x1000, 0x100, 0, true), place(7, 0x4000, 0x100, 0, true)];
        let spans = lay_out(&mut places, usize::MAX);
        assert_eq!(spans.len(), 1);
        laid_out_right(&places, &spans);
    }

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true, slot: true }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: false, slot: false }
    }

    fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
        plan_with(does, stage, by_order, false, behind, &mut Vec::new())
    }

    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    fn learned_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        late::reset();
        guard
    }

    #[test]
    fn places_written_after_sending_are_learned() {
        let _guard = learned_test_lock();
        let memory = vec![0u8; 4 * 4096];
        let page = (memory.as_ptr() as usize).next_multiple_of(4096);
        late::forget_pages(page, page + 2 * 4096);
        let (kept, changed) = (page, page + 4096 + 64);
        let sent = [(kept, 32, 0), (changed, 240, 256)];
        let card = vec![0u8; 512];
        unsafe { *(changed as *mut u8).add(88) = 1 };
        assert!(!late::written(kept, kept + 32) && !late::written(changed, changed + 240));
        late::compare(&sent, &card);
        assert!(!late::written(kept, kept + 32));
        assert!(late::written(changed, changed + 240));
        assert!(late::written(page + 4096, page + 4096 + 16));
        drop(memory);
    }

    #[test]
    fn fills_done_on_the_cpu_are_learned_too() {
        let _guard = learned_test_lock();
        let memory = vec![0u8; 4 * 4096];
        let page = (memory.as_ptr() as usize).next_multiple_of(4096);
        late::forget_pages(page, page + 2 * 4096);
        let (kept, changed) = (page + 16, page + 4096 + 0xbd0);
        let upload = vec![0u8; 1024];
        let up = upload.as_ptr() as usize;
        let cpu = [(up, kept, 32), (up + 512, changed, 0x220)];
        unsafe { *(changed as *mut u8).add(0x100) = 7 };
        late::landed_cpu(&cpu);
        assert!(!late::written(kept, kept + 32));
        assert!(late::written(changed, changed + 0x220));
        drop((memory, upload));
    }

    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            assert!(refused.is_ok() || found.is_some() && refused == Err(BEHIND_PLACED));
            assert_eq!(plan(does, 2, false, &mut None).is_err(), does.len() > 1 && !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    fn serving(does: &[Does]) -> Result<(Vec<(usize, u32)>, Vec<(usize, usize)>), &'static str> {
        let mut served = Vec::new();
        plan_with(does, 2, true, true, &mut None, &mut served).map(|chosen| (chosen, served))
    }

    #[test]
    fn fills_behind_a_copy_at_its_place_are_shown_its_bytes() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        assert_eq!(serving(&[placed, fill(2032, 32, true)]), Ok((vec![], vec![(1, 0)])));
        assert_eq!(serving(&[placed, fill(2000, 64, true), fill(2000, 8, true)]), Ok((vec![], vec![(1, 0), (2, 0)])));
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(5000, 8, true)]), Ok((vec![(2, 0)], vec![(1, 0)])));
        assert_eq!(serving(&[fill(2000, 8, true), placed]), Ok((vec![(0, 0)], vec![])));
        assert_eq!(plan(&[placed, fill(2032, 32, true)], 2, true, &mut None), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2032, 64, true)]), Err(BEHIND_PLACED));
        let over = Does::Placed { dst: 2040, src: 4000, len: 8 };
        assert_eq!(serving(&[placed, over, fill(2000, 64, true)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, over, fill(2040, 8, true)]), Ok((vec![], vec![(2, 1)])));
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Read { from: 2010, to: 2012, asked: false }]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), fill(2050, 4, false)]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), Does::Placed { dst: 6000, src: 2010, len: 8 }]), Err(BEHIND_PLACED));
        assert_eq!(serving(&[placed, fill(2000, 8, true), copy(2000, 5000, 8, true)]), Err(BEHIND_PLACED));
    }

    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    #[test]
    fn a_fill_behind_a_copy_at_its_place_reads_where_the_copy_does() {
        let fill = |src| Does::Fill { src, len: 0x100, asked: true, to: true, slot: true };
        let mut does = vec![
            fill(0x1000),
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
            fill(0x1180),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[0], Does::Fill { src: 0x1000, .. }));
        assert!(matches!(does[2], Does::Fill { src: 0x9080, .. }));
        assert!(matches!(does[3], Does::Fill { src: 0x1180, .. }));
        assert_eq!(plan(&does, 2, true, &mut None), Err(BEHIND_PLACED));
        does.pop();
        assert!(plan(&does, 2, true, &mut None).is_ok());
        let mut does = vec![
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            Does::Copy { dst: 0x1040, src: 0x5000, len: 0x80, asked: false },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 0);
        let mut does = vec![Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 }, Does::Fill { src: 0x1080, len: 0x100, asked: false, to: true, slot: true }];
        assert_eq!(read_behind_placed(&mut does, &[(0x4000, 0x5000)]), 0);
        let mut does = vec![
            Does::Placed { dst: 0x9000, src: 0x7000, len: 0x200 },
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[2], Does::Fill { src: 0x7080, .. }));
    }

    fn cand(i: usize, src_buf: usize, dst_buf: usize) -> Cand {
        Cand {
            i,
            src: Side::Card,
            dst: Side::Card,
            dst_copy: 7,
            src_buf,
            dst_buf,
            lands: true,
            flights: false,
            heap: false,
            mapped: true,
        }
    }

    fn picked3(does: &[Does], cands: &[Cand]) -> Vec<Result<(), &'static str>> {
        pick3(does, cands, |_, _| false)
    }

    #[test]
    fn three_takes_copies_apart_from_everything() {
        let does = [
            copy(0x10_000, 0x20_000, 0x1000, false),
            fill(0x50_000, 64, false),
            Does::Read { from: 0x60_000, to: 0x61_000, asked: false },
            copy(0x30_000, 0x20_800, 0x100, false),
        ];
        assert_eq!(picked3(&does, &[cand(0, 1, 2), cand(3, 1, 2)]), vec![Ok(()), Ok(())]);
    }

    #[test]
    fn three_refuses_a_side_not_in_the_cards_memory() {
        let does = [copy(0x10_000, 0x20_000, 0x100, false)];
        for (side, why) in [(Side::None, R3_NONE), (Side::InPlace, R3_IN_PLACE), (Side::Pc, R3_PC), (Side::System, R3_SYSTEM)] {
            let mut src = cand(0, 1, 2);
            src.src = side;
            let mut dst = cand(0, 1, 2);
            dst.dst = side;
            assert_eq!(picked3(&does, &[src]), vec![Err(why)], "source {side:?}");
            assert_eq!(picked3(&does, &[dst]), vec![Err(why)], "destination {side:?}");
        }
    }

    #[test]
    fn three_refuses_each_check_of_the_copy_itself() {
        let does = [copy(0x10_000, 0x20_000, 0x100, false), copy(0x10_000, 0x10_080, 0x100, false), copy(0x40_000, 0x50_000, 0, false)];
        let with = |f: fn(&mut Cand)| {
            let mut c = cand(0, 1, 2);
            f(&mut c);
            picked3(&does[..1], &[c])
        };
        assert_eq!(with(|c| c.lands = false), vec![Err(R3_STAYS)]);
        assert_eq!(with(|c| c.flights = true), vec![Err(R3_FLIGHTS)]);
        assert_eq!(with(|c| c.heap = true), vec![Err(R3_HEAP)]);
        assert_eq!(with(|c| c.mapped = false), vec![Err(R3_MAPPED)]);
        assert_eq!(with(|c| c.dst_buf = c.src_buf), vec![Err(R3_ONE_BUFFER)]);
        assert_eq!(picked3(&does[1..2], &[cand(0, 1, 2)]), vec![Err(R3_SELF)]);
        assert_eq!(picked3(&does[2..], &[cand(0, 1, 2)]), vec![Err(R3_EMPTY)]);
        assert_eq!(pick3(&does[..1], &[cand(0, 1, 2)], |at, len| (at, len) == (0x10_000, 0x100)), vec![Err(R3_TEXTURE)]);
    }

    #[test]
    fn three_refuses_all_when_a_step_of_ours_runs() {
        let does = [copy(0x10_000, 0x20_000, 0x100, false), Does::Run, copy(0x30_000, 0x40_000, 0x100, false)];
        assert_eq!(picked3(&does, &[cand(0, 1, 2), cand(2, 1, 2)]), vec![Err(R3_RUN), Err(R3_RUN)]);
    }

    #[test]
    fn three_refuses_overlapping_copies() {
        let chain = [copy(0x10_000, 0x20_000, 0x100, false), copy(0x30_000, 0x10_080, 0x100, false)];
        assert_eq!(picked3(&chain, &[cand(0, 1, 2), cand(1, 3, 4)]), vec![Err(R3_OVERLAP), Err(R3_OVERLAP)]);
        let twice = [copy(0x10_000, 0x20_000, 0x100, false), copy(0x10_040, 0x40_000, 0x100, false)];
        assert_eq!(picked3(&twice, &[cand(0, 1, 2), cand(1, 3, 2)]), vec![Err(R3_OVERLAP), Err(R3_OVERLAP)]);
        let stayed = [copy(0x20_000, 0x70_000, 0x10, true), copy(0x10_000, 0x20_000, 0x100, false)];
        assert_eq!(picked3(&stayed, &[cand(1, 1, 2)]), vec![Err(R3_OVERLAP)]);
    }

    #[test]
    fn three_leaves_a_source_the_submission_writes_on_the_cpu() {
        let ahead = [
            Does::Placed { dst: 0x20_000, src: 0x90_000, len: 0x40 },
            copy(0x10_000, 0x20_000, 0x100, false),
        ];
        assert_eq!(picked3(&ahead, &[cand(1, 1, 2)]), vec![Err(R3_WRITTEN)]);
        let behind = [
            copy(0x10_000, 0x20_000, 0x100, false),
            copy(0x20_0f0, 0x90_000, 0x40, false),
        ];
        assert_eq!(picked3(&behind, &[cand(0, 1, 2)]), vec![Err(R3_OVERLAP)]);
        let alone = [fill(0x20_000, 0x100, false), copy(0x10_000, 0x20_000, 0x100, false)];
        assert_eq!(picked3(&alone, &[cand(1, 1, 2)]), vec![Ok(())]);
    }

    #[test]
    fn three_refuses_a_destination_read_behind_it_only() {
        let copied = copy(0x10_000, 0x20_000, 0x100, false);
        let texture = Does::Read { from: 0x10_080, to: 0x10_200, asked: false };
        let refresh_other = Does::Refresh { shadow: 9, from: 0x10_000, to: 0x10_100 };
        let refresh_same = Does::Refresh { shadow: 7, from: 0x10_000, to: 0x10_100 };
        let placed = Does::Placed { dst: 0x80_000, src: 0x10_010, len: 0x10 };
        for (step, why) in [
            (texture, R3_READ_BEHIND),
            (stuck(0x10_0f0, 0x20), R3_READ_BEHIND),
            (fill(0x10_0f0, 0x20, false), R3_READ_BEHIND),
            (placed, R3_READ_BEHIND),
            (refresh_other, R3_REFRESHED),
        ] {
            assert_eq!(picked3(&[copied, step], &[cand(0, 1, 2)]), vec![Err(why)], "{step:?} behind");
            assert_eq!(picked3(&[step, copied], &[cand(1, 1, 2)]), vec![Ok(())], "{step:?} ahead");
        }
        assert_eq!(picked3(&[copied, refresh_same], &[cand(0, 1, 2)]), vec![Ok(())]);
    }

    #[test]
    fn three_refuses_a_buffer_read_by_one_copy_and_written_by_another() {
        let does = [copy(0x10_000, 0x20_000, 0x100, false), copy(0x30_000, 0x40_000, 0x100, false)];
        assert_eq!(picked3(&does, &[cand(0, 1, 2), cand(1, 2, 3)]), vec![Ok(()), Err(R3_BUFFERS)]);
        assert_eq!(picked3(&does, &[cand(0, 1, 2), cand(1, 4, 1)]), vec![Ok(()), Err(R3_BUFFERS)]);
        assert_eq!(picked3(&does, &[cand(0, 1, 2), cand(1, 1, 2)]), vec![Ok(()), Ok(())]);
        let mut refused = cand(0, 1, 2);
        refused.lands = false;
        assert_eq!(picked3(&does, &[refused, cand(1, 2, 1)]), vec![Err(R3_STAYS), Ok(())]);
    }

    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: false, slot: false }], 2, true, &mut None).is_err());
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let does = [Does::Refresh { shadow: 7, from: 100, to: 200 }];
        assert!(!elsewhere(&does, 7, 100, 200));
        assert!(elsewhere(&does, 8, 199, 300));
        assert!(!elsewhere(&does, 8, 200, 300));
    }

    #[test]
    fn what_no_host_copy_holds_is_refused() {
        let writers = [Writer { shadow: None, from: 100, to: 108, copy: false }];
        assert!(holder(&writers, 104, 120).is_err());
    }

    #[test]
    fn flight_texture_back_ranges_refuse_stale_shadow_holder() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 64 << 10;
        let start = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(start, 0);
        crate::shadow::register(start, start as u64, LEN as u64);
        let shadow = crate::shadow::find(start as u64, 64).expect("registered shadow");
        assert!(holder(&[], start + 256, start + 320).is_ok());

        let items = [Late::Run(Flight {
            number: 1,
            fence: 1,
            lists: Vec::new(),
            order: Vec::new(),
            card: None,
            back: vec![(shadow.clone(), vec![(start, start + 4096)])],
            own: None,
            texture_back_ranges: vec![(start + 256, start + 512)],
        })];
        let active = writers(&items);
        assert!(
            active.iter().any(|w| w.shadow.is_none() && (w.from, w.to) == (start + 256, start + 512) && !w.copy),
            "writers must record Writer {{ shadow: None }} for flight.texture_back_ranges"
        );
        assert_eq!(holder(&active, start + 300, start + 364).err(), Some("a read-back or a value behind a flight is written there"));
        assert!(holder(&active, start + 1024, start + 1088).is_ok());
    }

    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return;
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list().unwrap();
        record(
            Some(&[]),
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        record(None, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        POOL.lock().unwrap().push(own);
        let own = host.own_list().unwrap();
        own.list.close();
    }

    #[test]
    #[ignore = "wants LEILA_RELAY=2 LEILA_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set LEILA_RELAY=2 LEILA_CARD_STEPS=2");
        let (title, start) = {
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                crate::barstat::rb(&a.list, &[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }

    const ROOT_CBV_SHADER: &str = r#"
#define RS "CBV(b0), CBV(b1), CBV(b2), UAV(u0)"
cbuffer A : register(b0) { uint4 a0; uint4 a1; };
cbuffer B : register(b1) { uint4 b0; uint4 b1; };
cbuffer C : register(b2) { uint4 c0; uint4 c1; };
RWByteAddressBuffer out_buf : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    out_buf.Store4(0, a0);
    out_buf.Store4(16, a1);
    out_buf.Store4(32, b0);
    out_buf.Store4(48, b1);
    out_buf.Store4(64, c0);
    out_buf.Store4(80, c1);
}
"#;

    fn root_cbv_pipeline(host: &Host) -> (ID3D12RootSignature, ID3D12PipelineState) {
        let code = compile(ROOT_CBV_SHADER, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .unwrap();
            (root, pso)
        }
    }

    #[test]
    fn shared_scratch_root_constants_plan_and_record_on_gpu() {
        let Some(host) = host() else {
            return;
        };
        let (root, pso) = root_cbv_pipeline(host);
        let uav_title = vec![0x11u8; 4096];
        let mut cpu_title = vec![0x22u8; 4096];
        for i in 0..0x20usize {
            cpu_title[0x30 + i] = 0x40 + i as u8;
        }
        let (uav_base, cpu_base) = (uav_title.as_ptr() as usize, cpu_title.as_ptr() as usize);

        let list = host.new_list().unwrap();
        let src0 = (uav_base + 0x10) as *const u8;
        let src_cpu = (cpu_base + 0x30) as *const u8;
        let src1 = (uav_base + 0x50) as *const u8;

        let gpu0 = list.fill_scratch_shared((src0 as usize, 0x20), src0, 0x20).unwrap();
        let gpu0_dup = list.fill_scratch(src0, 0x20).unwrap();
        assert_eq!(gpu0_dup, gpu0, "duplicate fill_scratch must reuse the first slot");
        let gpu_cpu = list.fill_scratch_shared((src_cpu as usize, 0x20), src_cpu, 0x20).unwrap();
        let gpu1 = list.fill_scratch_shared((src1 as usize, 0x20), src1, 0x20).unwrap();

        assert_eq!(gpu0 % 256, 0);
        assert_eq!(gpu_cpu, gpu0 + 256);
        assert_eq!(gpu1, gpu0 + 512);
        assert_eq!(list.scratch_kept(), SCRATCH_FIRST);

        let written = [(uav_base, uav_base + uav_title.len())];
        let (does, steps) = does_of(&written, &[&list]);
        assert_eq!(does.len(), 3);
        assert_eq!(plan(&does, 1, true, &mut None), Ok(vec![(0, 0), (2, 0)]));
        assert_eq!(
            serving(&[Does::Placed { dst: uav_base, src: uav_base + 0x400, len: 0x100 }, does[0]]),
            Err(BEHIND_PLACED)
        );

        let Some(FillTo::Buffer(chunk0, 0)) = fill_to(&[&list], steps[0]) else {
            panic!("expected FillTo::Buffer(_, 0)");
        };
        let Some(FillTo::Buffer(chunk_cpu, 256)) = fill_to(&[&list], steps[1]) else {
            panic!("expected FillTo::Buffer(_, 256)");
        };
        let Some(FillTo::Buffer(chunk1, 512)) = fill_to(&[&list], steps[2]) else {
            panic!("expected FillTo::Buffer(_, 512)");
        };
        assert_eq!(chunk0.as_raw(), chunk_cpu.as_raw());
        assert_eq!(chunk0.as_raw(), chunk1.as_raw());

        let chunk_ptr = list.shared_scratch.lock().unwrap().chunks[0].0.data as *mut u8;
        assert!(matches!(
            list.deferred().copies[1],
            Step::Fill(dst, src, 0x20, Some(FillTo::Buffer(_, 256)))
                if dst == chunk_ptr as usize + 256 && src == cpu_base + 0x30
        ));
        list.deferred().copies.clear();
        let chunk_slice = unsafe { std::slice::from_raw_parts_mut(chunk_ptr, 1024) };
        chunk_slice.fill(0xa5);
        chunk_slice[256..256 + 0x20].copy_from_slice(&cpu_title[0x30..0x50]);

        let (uav_buf, uav_data) = host.shared_buffer(4096).unwrap();
        let uav_bytes = unsafe { std::slice::from_raw_parts_mut(uav_data, 4096) };
        for (i, b) in uav_bytes.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3) ^ 0x11;
        }
        let writer = host.new_list().unwrap();
        let (patch, patch_data) = host.upload_buffer(256).unwrap();
        for i in 0..0x20usize {
            unsafe {
                patch_data.add(i).write(0x80 + i as u8);
                patch_data.add(0x40 + i).write(0xc0 + i as u8);
            }
        }
        unsafe {
            writer.list.CopyBufferRegion(&uav_buf, 0x10, &patch, 0, 0x20);
            writer.list.CopyBufferRegion(&uav_buf, 0x200, &patch, 0x40, 0x20);
            writer
                .list
                .ResourceBarrier(&[transition(&uav_buf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        }
        writer.close();

        let own = host.own_list().unwrap();
        record(
            Some(&[]),
            &own.list.list,
            &own.between,
            &[(&uav_buf, 0x10, 0, 0x20), (&uav_buf, 0x200, 256, 0x20)],
            &[(&chunk0, 0, 0, 0x20), (&uav_buf, 0x50, 256, 0x20)],
        );
        record(None, &own.list.list, &own.between, &[(&uav_buf, 0x50, 512, 0x20)], &[(&chunk1, 512, 512, 0x20)]);
        own.list.close();

        let (out_buf, out_data) = host.shared_buffer(256).unwrap();
        unsafe {
            std::ptr::write_bytes(out_data, 0, 256);
            list.list.SetComputeRootSignature(&root);
            list.list.SetPipelineState(&pso);
            list.list.SetComputeRootConstantBufferView(0, gpu0);
            list.list.SetComputeRootConstantBufferView(1, gpu_cpu);
            list.list.SetComputeRootConstantBufferView(2, gpu1);
            list.list.SetComputeRootUnorderedAccessView(3, out_buf.GetGPUVirtualAddress());
            list.list.Dispatch(1, 1, 1);
        }
        list.close();
        host.execute(&[&writer, &own.list, &list]);
        assert_eq!(host.log_messages(), None);

        let got = unsafe { std::slice::from_raw_parts(out_data.cast_const(), 96) };
        let want0: Vec<u8> = (0..0x20u8).map(|i| 0x80 + i).collect();
        let want_cpu: Vec<u8> = (0..0x20u8).map(|i| 0x40 + i).collect();
        let want1: Vec<u8> = (0..0x20u8).map(|i| 0xc0 + i).collect();
        assert_eq!(&got[0..32], &want0[..], "b0 from +0x10");
        assert_eq!(&got[32..64], &want_cpu[..], "b1 CPU-filled slot in same chunk");
        assert_eq!(&got[64..96], &want1[..], "b2 from +0x50 at level 1");
        assert!(chunk_slice[0x20..256].iter().all(|&x| x == 0xa5), "padding after slot 0 clobbered");
        assert!(chunk_slice[256 + 0x20..512].iter().all(|&x| x == 0xa5), "padding after CPU slot clobbered");
        assert!(chunk_slice[512 + 0x20..768].iter().all(|&x| x == 0xa5), "padding after slot 2 clobbered");

        let raw_chunk = chunk0.as_raw();
        drop((chunk0, chunk_cpu, chunk1));
        POOL.lock().unwrap().push(own);
        list.reset();
        let list2 = host.new_list().unwrap();
        let _ = list2.fill_scratch_shared((src0 as usize, 0x20), src0, 0x20).unwrap();
        let reused_raw = list2.shared_scratch.lock().unwrap().chunks[0].0.buffer.as_raw();
        assert_eq!(reused_raw, raw_chunk, "SPARE_SHARED must recycle reset shared_scratch chunks");
        let (big_buf, big_gpu, big_at, _) = list2.scratch_alloc_from(&list2.shared_scratch, SCRATCH_CHUNK + 256, true).unwrap();
        let big_buf = big_buf.unwrap();
        assert_eq!(big_at, 0);
        assert_eq!(big_gpu % 256, 0);
        assert_eq!(unsafe { big_buf.GetGPUVirtualAddress() }, big_gpu);
        list2.close();
        list2.reset();
        trim_spare_chunks();
    }

    #[test]
    fn shared_scratch_eliminates_flight_settle_end_to_end() {
        use crate::memcalls::sys::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const ENV_MODE: &str = "LEILA_SCRATCH_E2E_CHILD";
        let Ok(mode) = std::env::var(ENV_MODE) else {
            let Some(_) = host() else {
                return;
            };
            let exe = std::env::current_exe().unwrap();
            for (mode, shared) in [("upload", "0"), ("shared", "1")] {
                let out = std::process::Command::new(&exe)
                    .args([
                        "--exact",
                        "host::card_steps::tests::shared_scratch_eliminates_flight_settle_end_to_end",
                        "--nocapture",
                    ])
                    .env(ENV_MODE, mode)
                    .env("LEILA_RELAY", "2")
                    .env("LEILA_CARD_STEPS", "2")
                    .env("LEILA_SCRATCH_SHARED", shared)
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                eprint!("{stderr}");
                assert!(out.status.success(), "child ({mode}) failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
            }
            return;
        };

        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2);
        let shared_on = mode == "shared";
        assert_eq!(scratch_shared(), shared_on);

        const LEN: usize = 4 << 20;
        const HALF: usize = LEN / 2;
        const ROUNDS: usize = 8;
        let (title, start) = {
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | 0x20_0000, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        crate::shadow::register(0x3333, start as u64, HALF as u64);
        crate::shadow::register(0x4444, (start + HALF) as u64, HALF as u64);
        let uav_shadow = crate::shadow::find(start as u64, 64).unwrap();
        let (root, pso) = root_cbv_pipeline(host);
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());

        let fills_before = DONE[0].load(Ordering::Relaxed);
        let refused_before = DONE[3].load(Ordering::Relaxed);
        let read_wait_before = LATE_WAITED[WHY_READ].load(Ordering::Relaxed);
        let mut submit_us = Vec::with_capacity(ROUNDS);
        let mut kept = Vec::new();

        for round in 0..ROUNDS {
            for i in 0..0x100usize {
                title[i] = (round * 17 + i * 5 + 3) as u8;
            }
            let (patch, patch_data) = host.upload_buffer(256).unwrap();
            for i in 0..0x10usize {
                unsafe {
                    patch_data.add(i).write(0xa0 ^ (round * 29 + i) as u8);
                    patch_data.add(0x40 + i).write(0xd0 ^ (round * 37 + i) as u8);
                }
            }
            let flight = host.new_list().unwrap();
            uav_shadow.refresh(&flight, start as u64, HALF as u64);
            uav_shadow.gpu_writes(&flight, start as u64, HALF as u64);
            unsafe {
                for _ in 0..24 {
                    flight.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                flight.list.CopyBufferRegion(&uav_shadow.buffer, 0x18, &patch, 0, 0x10);
                flight.list.CopyBufferRegion(&uav_shadow.buffer, 0x50, &patch, 0x40, 0x10);
                flight.list.ResourceBarrier(&[transition(
                    &uav_shadow.buffer,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            flight.keep(&patch);
            flight.close();
            host.execute_own(&flight);

            for i in 0..0x20usize {
                title[HALF + 0x30 + i] = 0x60 ^ (round * 11 + i) as u8;
            }
            let (out_buf, out_data) = host.shared_buffer(256).unwrap();
            let pass = host.new_list().unwrap();
            let gpu0 = pass.fill_scratch((start + 0x10) as *const u8, 0x20).unwrap();
            let gpu_cpu = pass.fill_scratch((start + HALF + 0x30) as *const u8, 0x20).unwrap();
            let gpu1 = pass.fill_scratch((start + 0x50) as *const u8, 0x20).unwrap();
            unsafe {
                std::ptr::write_bytes(out_data, 0, 256);
                pass.list.SetComputeRootSignature(&root);
                pass.list.SetPipelineState(&pso);
                pass.list.SetComputeRootConstantBufferView(0, gpu0);
                pass.list.SetComputeRootConstantBufferView(1, gpu_cpu);
                pass.list.SetComputeRootConstantBufferView(2, gpu1);
                pass.list.SetComputeRootUnorderedAccessView(3, out_buf.GetGPUVirtualAddress());
                pass.list.Dispatch(1, 1, 1);
            }
            pass.keep(&out_buf);
            pass.close();

            let t0 = std::time::Instant::now();
            let num = host.execute_own(&pass);
            submit_us.push(t0.elapsed().as_micros() as u64);

            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= num);
            let got = unsafe { std::slice::from_raw_parts(out_data.cast_const(), 96) };
            let want0: Vec<u8> = (0..0x20usize)
                .map(|i| {
                    if (0x08..0x18).contains(&i) {
                        0xa0 ^ (round * 29 + (i - 0x08)) as u8
                    } else {
                        (round * 17 + (0x10 + i) * 5 + 3) as u8
                    }
                })
                .collect();
            let want_cpu: Vec<u8> = (0..0x20usize).map(|i| 0x60 ^ (round * 11 + i) as u8).collect();
            let want1: Vec<u8> = (0..0x20usize)
                .map(|i| {
                    if i < 0x10 {
                        0xd0 ^ (round * 37 + i) as u8
                    } else {
                        (round * 17 + (0x50 + i) * 5 + 3) as u8
                    }
                })
                .collect();
            assert_eq!(&got[0..32], &want0[..], "round {round} b0 (+0x10)");
            assert_eq!(&got[32..64], &want_cpu[..], "round {round} b1 (CPU slot)");
            assert_eq!(&got[64..96], &want1[..], "round {round} b2 (+0x50)");
            kept.extend([flight, pass]);
        }

        assert_eq!(host.log_messages(), None);
        let fills_done = DONE[0].load(Ordering::Relaxed) - fills_before;
        let refused = DONE[3].load(Ordering::Relaxed) - refused_before;
        let read_wait_us = LATE_WAITED[WHY_READ].load(Ordering::Relaxed) - read_wait_before;
        submit_us.sort_unstable();
        let median_us = submit_us[ROUNDS / 2];
        let total_us: u64 = submit_us.iter().sum();
        eprintln!(
            "[RTX bench mode={mode}] rounds={ROUNDS} median_submit={median_us} us total_submit={total_us} us \
             card_fills={fills_done} refused={refused} read_wait={read_wait_us} us samples_us={submit_us:?}"
        );
        if shared_on {
            assert_eq!(refused, 0, "expected 0 refusals with LEILA_SCRATCH_SHARED=1");
            assert_eq!(fills_done, (ROUNDS * 2) as u64, "expected 2 GPU fills per round");
            assert_eq!(read_wait_us, 0, "expected 0 us WHY_READ wait with LEILA_SCRATCH_SHARED=1");
        } else {
            assert_eq!(refused, ROUNDS as u64, "expected 1 refusal per round with LEILA_SCRATCH_SHARED=0");
            assert_eq!(fills_done, 0);
        }
    }

    #[test]
    fn scoped_uav_barriers_sync_multilevel_uav_writes_on_gpu() {
        let Some(host) = host() else {
            return;
        };
        const UAV_WRITER: &str = r#"
#define RS "UAV(u0), UAV(u1)"
RWByteAddressBuffer a : register(u0);
RWByteAddressBuffer b : register(u1);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint acc = tid.x + 1u;
    [loop]
    for (uint i = 0u; i < 4000u; ++i) {
        acc = acc * 1664525u + 1013904223u;
    }
    if (tid.x == 0u && (acc | 1u) != 0u) {
        a.Store4(0, uint4(0x11223344u, 0x55667788u, 0x99aabbccu, 0xddeeff00u));
        b.Store4(0, uint4(0x01020304u, 0x05060708u, 0x090a0b0cu, 0x0d0e0f10u));
    }
}
"#;
        let code = compile(UAV_WRITER, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            (root, pso)
        };

        let (src_l0, src_l0_ptr) = host.shared_buffer(4096).unwrap();
        let (src_l1, src_l1_ptr) = host.shared_buffer(4096).unwrap();
        let (dst_l0, dst_l0_ptr) = host.shared_buffer(4096).unwrap();
        let (dst_l1, dst_l1_ptr) = host.shared_buffer(4096).unwrap();
        unsafe {
            for ptr in [src_l0_ptr, src_l1_ptr, dst_l0_ptr, dst_l1_ptr] {
                std::ptr::write_bytes(ptr, 0, 4096);
            }
        }

        let writer = host.new_list().unwrap();
        unsafe {
            writer.list.SetComputeRootSignature(&root);
            writer.list.SetPipelineState(&pso);
            writer.list.SetComputeRootUnorderedAccessView(0, src_l0.GetGPUVirtualAddress());
            writer.list.SetComputeRootUnorderedAccessView(1, src_l1.GetGPUVirtualAddress());
            writer.list.Dispatch(256, 1, 1);
        }
        writer.close();

        let own = host.own_list().unwrap();
        record(
            Some(&[&src_l1, &dst_l1]),
            &own.list.list,
            &own.between,
            &[(&src_l0, 0, 0, 16)],
            &[(&dst_l0, 0, 0, 16)],
        );
        record(None, &own.list.list, &own.between, &[(&src_l1, 0, 256, 16)], &[(&dst_l1, 0, 256, 16)]);
        own.list.close();

        unsafe {
            let w_cl: ID3D12CommandList = writer.list.cast().unwrap();
            let o_cl: ID3D12CommandList = own.list.list.cast().unwrap();
            host.queue.ExecuteCommandLists(&[Some(w_cl)]);
            host.queue.ExecuteCommandLists(&[Some(o_cl)]);
        }
        let drain = host.new_list().unwrap();
        drain.close();
        host.execute(&[&drain]);
        assert_eq!(host.log_messages(), None);

        let got_l0 = unsafe { std::slice::from_raw_parts(dst_l0_ptr.cast::<u32>(), 4) };
        let got_l1 = unsafe { std::slice::from_raw_parts(dst_l1_ptr.cast::<u32>(), 4) };
        assert_eq!(got_l0, &[0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0xddee_ff00]);
        assert_eq!(got_l1, &[0x0102_0304, 0x0506_0708, 0x090a_0b0c, 0x0d0e_0f10]);
        POOL.lock().unwrap().push(own);
    }
}
