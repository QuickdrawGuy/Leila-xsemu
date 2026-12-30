use std::sync::atomic::AtomicBool;

use super::*;

const FLOOR: u64 = 192 << 20;
const MOST_BYTES: u64 = 8 << 20;
const MOST_TEXTURES: usize = 16;
const MOST_TIME: std::time::Duration = std::time::Duration::from_micros(700);
const SLOTS_IN_ONE: usize = 1024;
const HELD_MS: u64 = 10_000;
#[cfg(test)]
static HELD_IN_TEST: AtomicU64 = AtomicU64::new(HELD_MS);

fn held_ms() -> u64 {
    #[cfg(test)]
    return HELD_IN_TEST.load(Relaxed);
    #[cfg(not(test))]
    HELD_MS
}

const HELD_FRAMES: u64 = 120;
const AGAIN_MS: u64 = 60_000;
const AGAIN_HURRIED_MS: u64 = 3_000;
const LOOKS: u32 = 3;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_TEX_COMPACT");
        tracing::info!(on, "card memory: streamed textures move out of the emptiest heaps while the card is over its target (LEILA_TEX_COMPACT; LEILA_CARD_ROOM too)");
        on
    }) || crate::cardroom::on() || crate::cardpack::textures()
}

static EMPTIED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn emptied() -> u64 {
    EMPTIED.load(Relaxed)
}

fn floor() -> u64 {
    if crate::cardroom::on() || crate::cardpack::textures() { crate::cardroom::TEXTURE_FLOOR } else { FLOOR }
}

static USED: AtomicBool = AtomicBool::new(false);

static MOVING: AtomicBool = AtomicBool::new(false);

pub(crate) fn moving() -> bool {
    MOVING.load(Relaxed)
}

static TOOK: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

struct Group {
    hosted: std::sync::Weak<Hosted>,
    bytes: u64,
    handles: Vec<u64>,
}

enum Stage {
    Finding(usize),
    Waiting(u64),
    Moving,
}

struct Heap {
    heap: usize,
    size: u64,
    stage: Stage,
    looks: u32,
    skipped: bool,
    groups: HashMap<usize, Group>,
}

#[derive(Default)]
pub(super) struct Compact {
    now: Option<Heap>,
    held: VecDeque<(u64, Arc<Hosted>)>,
    going: VecDeque<(u64, u64)>,
    again: u64,
    draining: bool,
    done: [u64; 2],
    no_room: u64,
    stay: [u64; 3],
    back: Back,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fate {
    Moves,
    Leaves,
    Later,
    Stays,
}

fn fate(m: &mut Mips, hosted: &Arc<Hosted>, handles: &[u64]) -> Fate {
    let mut name = None;
    let mut leaves = false;
    for &handle in handles {
        let Ok(r) = record_in(&mut m.slots, handle) else { return Fate::Leaves };
        if !r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, hosted)) {
            return Fate::Leaves;
        }
        if let Some(l) = &r.loaded {
            if l.had_object {
                return Fate::Stays;
            }
            if !l.sent || l.unsent.is_some() || l.landing.is_some() || l.moved_from.is_some() {
                return Fate::Later;
            }
        }
        leaves |= !r.changes.is_empty();
        name = r.shown_name;
    }
    if leaves {
        return Fate::Leaves;
    }
    let users = match name {
        Some(name) => m.store.by_name.get(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)).map_or(0, |s| s.users as usize),
        None => 1,
    };
    let sent = hosted.ready() && hosted.copied_before_any_reader();
    if users == handles.len() && sent { Fate::Moves } else { Fate::Later }
}

fn find(m: &Mips, heap: &mut Heap, from: usize, pace: crate::cardpack::Pace) -> usize {
    let most = m.slots.len().min(from + pace.slots);
    let began = std::time::Instant::now();
    let mut to = from;
    while to < most {
        let part = to..most.min(to + SLOTS_IN_ONE);
        to = part.end;
        for index in part {
            let slot = &m.slots[index];
            if let Some((_, _, hosted)) = slot.record.as_ref().and_then(|r| r.shown.as_ref())
                && hosted.heap() == heap.heap
            {
                let group = heap.groups.entry(Arc::as_ptr(hosted) as usize);
                let group = group.or_insert_with(|| Group { hosted: Arc::downgrade(hosted), bytes: hosted.bytes().unwrap_or(0), handles: Vec::new() });
                group.handles.push(handle_of(index as u32, slot.generation));
            }
        }
        if to - from >= crate::cardpack::USUAL.slots && began.elapsed() >= MOST_TIME {
            break;
        }
    }
    to
}

fn move_out(m: &mut Mips, hosted: &Arc<Hosted>, handles: &[u64]) -> Option<u64> {
    let copy = hosted.twin_elsewhere()?;
    move_into(m, hosted, handles, copy)
}

fn move_into(m: &mut Mips, hosted: &Arc<Hosted>, handles: &[u64], copy: Arc<Hosted>) -> Option<u64> {
    let [mips, slices, planes] = crate::resource::shape_of(copy.made()?, copy.desc());
    let all = (0..mips * slices * planes).map(|s| (s, s)).collect();
    let mut ops = vec![Op::Copy { from: hosted.clone(), into: copy.clone(), subresources: all }];
    for &handle in handles {
        let Ok(r) = record_in(&mut m.slots, handle) else { continue };
        let Some((first, shape, _)) = r.shown.clone() else { continue };
        exchange(handle, r, first, shape.clone(), copy.clone(), std::mem::take(&mut ops));
        r.shown = Some((first, shape, copy.clone()));
        if let Some(l) = r.loaded.as_mut() {
            l.moved_from = Some(hosted.clone());
        }
        if let Some(s) = r.shown_name.and_then(|name| m.store.by_name.get_mut(&name))
            && Arc::ptr_eq(&s.hosted, hosted)
        {
            s.hosted = copy.clone();
        }
    }
    m.compact.held.push_back((crate::host::moment(), hosted.clone()));
    copy.bytes()
}

pub(crate) fn frame() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::frame::current() + 1;
    let on = enabled();
    if on {
        USED.store(true, Relaxed);
    }
    if crate::cardmem::back::on() {
        with_mips(|m| bring_back(m, now));
    }
    if (on || USED.load(Relaxed)) && LAST.swap(now, Relaxed) != now {
        let began = std::time::Instant::now();
        let figures = crate::cardmem::figures();
        let mut pace = figures.map_or_else(|| crate::cardpack::pace(0, 0), |f| crate::cardpack::pace(f.used, f.budget));
        if !crate::cardpack::textures() {
            (pace.bytes, pace.textures) = (pace.bytes.max(MOST_BYTES), pace.textures.max(MOST_TEXTURES));
        }
        let over = figures.filter(|_| on).map_or(0, |f| {
            let over = f.used.saturating_sub(f.target());
            if !crate::cardpack::textures() {
                return over;
            }
            let free = crate::texheap::bytes().map_or(0, |[heaps, taken]| heaps.saturating_sub(taken));
            crate::cardpack::wanted(f.used, f.target(), free, moving(), crate::cardpack::hurried())
        });
        let fast = pace.fast() && over != 0;
        with_mips(|m| {
            step(m, over, pace);
            MOVING.store(over != 0 && (m.compact.now.is_some() || !m.compact.going.is_empty()), Relaxed);
        });
        let us = began.elapsed().as_micros() as u64;
        TOOK[0].fetch_add(1, Relaxed);
        TOOK[1].fetch_add(us, Relaxed);
        TOOK[2].fetch_max(us, Relaxed);
        if fast {
            TOOK[3].fetch_add(1, Relaxed);
            TOOK[4].fetch_max(us, Relaxed);
        }
    }
}

fn step(m: &mut Mips, over: u64, pace: crate::cardpack::Pace) {
    while m.compact.held.front().is_some_and(|(at, _)| crate::host::long_ago(*at, held_ms(), HELD_FRAMES)) {
        m.compact.held.pop_front();
    }
    while m.compact.going.front().is_some_and(|(at, _)| crate::host::long_ago(*at, held_ms(), HELD_FRAMES)) {
        m.compact.going.pop_front();
    }
    if over == 0 {
        m.compact.now = None;
        if std::mem::take(&mut m.compact.draining) {
            crate::texheap::drain(0);
        }
        return;
    }
    let Some(mut heap) = m.compact.now.take() else {
        if matches!(m.compact.back.round, Some(Round::Listing(..) | Round::Timing | Round::Moving(_))) {
            return;
        }
        if m.compact.going.iter().map(|(_, size)| size).sum::<u64>() < over {
            begin(m);
        }
        return;
    };
    match heap.stage {
        Stage::Waiting(frame) => {
            if crate::frame::current() >= frame {
                heap.groups.clear();
                heap.stage = Stage::Finding(0);
            }
        }
        Stage::Finding(from) => {
            let to = find(m, &mut heap, from, pace);
            heap.stage = Stage::Finding(to);
            if to == m.slots.len() {
                heap.looks += 1;
                heap.stage = match all_can_leave(m, &heap) {
                    Ok(()) => Stage::Moving,
                    Err([0, _]) if heap.looks < LOOKS => Stage::Waiting(crate::frame::current() + pace.look_frames),
                    Err([objects, other]) => {
                        let stay = &mut m.compact.stay;
                        *stay = [stay[0] + 1, stay[1] + objects, stay[2] + other];
                        return;
                    }
                };
            }
        }
        Stage::Moving => {
            let (mut bytes, mut count) = (0, 0);
            let began = std::time::Instant::now();
            while bytes < pace.bytes && count < pace.textures {
                let Some(key) = heap.groups.iter().max_by_key(|(_, g)| g.bytes).map(|(&key, _)| key) else {
                    if std::mem::take(&mut heap.skipped) {
                        heap.stage = Stage::Waiting(crate::frame::current() + pace.look_frames);
                        break;
                    }
                    m.compact.done[0] += 1;
                    m.compact.going.push_back((crate::host::moment(), heap.size));
                    EMPTIED.fetch_add(1, Relaxed);
                    return;
                };
                let Some(group) = heap.groups.remove(&key) else { return };
                let Some(hosted) = group.hosted.upgrade() else { continue };
                match fate(m, &hosted, &group.handles) {
                    Fate::Moves => {}
                    Fate::Leaves => continue,
                    Fate::Later | Fate::Stays => {
                        heap.skipped = true;
                        continue;
                    }
                }
                let Some(moved) = move_out(m, &hosted, &group.handles) else {
                    m.compact.no_room += 1;
                    return;
                };
                m.compact.done[1] += moved;
                bytes += moved;
                count += 1;
                if began.elapsed() >= MOST_TIME {
                    break;
                }
            }
        }
    }
    m.compact.now = Some(heap);
}

fn begin(m: &mut Mips) {
    let hurried = crate::cardpack::hurried();
    let less = || hurried.then(|| crate::texheap::emptiest(crate::cardpack::HURRY_LEFT)).flatten();
    let Some(e) = crate::texheap::emptiest(floor()).or_else(less) else {
        let now = crate::host::now_ms();
        let again = if hurried { AGAIN_HURRIED_MS } else { AGAIN_MS };
        if m.compact.draining && m.compact.held.is_empty() && now.saturating_sub(m.compact.again) >= again {
            m.compact.again = now;
            m.compact.draining = false;
            crate::texheap::drain(0);
        }
        return;
    };
    if crate::texheap::drain(e.heap) {
        m.compact.draining = true;
        m.compact.now = Some(Heap { heap: e.heap, size: e.size, stage: Stage::Finding(0), looks: 0, skipped: false, groups: HashMap::new() });
    }
}

fn all_can_leave(m: &mut Mips, heap: &Heap) -> Result<(), [u64; 2]> {
    let (mut leaves, mut stays) = (0, 0);
    for group in heap.groups.values() {
        let Some(hosted) = group.hosted.upgrade() else { continue };
        let bytes = hosted.bytes().unwrap_or(0);
        match fate(m, &hosted, &group.handles) {
            Fate::Stays => stays += bytes,
            Fate::Later => {}
            Fate::Moves | Fate::Leaves => leaves += bytes,
        }
    }
    let held: u64 = m.compact.held.iter().filter(|(_, h)| h.heap() == heap.heap).filter_map(|(_, h)| h.bytes()).sum();
    let kept: Vec<(u64, Name, u64)> = m
        .store
        .kept
        .iter()
        .filter_map(|(&since, &name)| {
            let s = m.store.by_name.get(&name)?;
            (s.hosted.heap() == heap.heap).then_some((since, name, s.bytes))
        })
        .collect();
    let used = crate::texheap::used_in(heap.heap);
    let other = used.saturating_sub(leaves + stays + held + kept.iter().map(|k| k.2).sum::<u64>());
    if stays + other > 0 {
        return Err([stays, other]);
    }
    for (since, name, bytes) in kept {
        m.store.kept.remove(&since);
        m.store.by_name.remove(&name);
        m.store.kept_bytes = m.store.kept_bytes.saturating_sub(bytes);
    }
    Ok(())
}

#[derive(Default)]
struct Back {
    rule: back::Rule,
    round: Option<Round>,
    frame: u64,
    left: u64,
    next: u64,
}

enum Round {
    Listing(usize, HashMap<usize, Arc<Hosted>>),
    Timing,
    Moving(Move),
    Settling(u64, u64),
}

#[derive(Default)]
struct Move {
    out: Vec<usize>,
    good: std::collections::HashSet<usize>,
    now: Option<Heap>,
    fresh: Option<usize>,
    filler: Option<ID3D12Resource>,
    moved: u64,
}

#[derive(PartialEq, Eq)]
enum Part {
    On,
    Done,
    Not,
}

use crate::cardmem::back;

fn bring_back(m: &mut Mips, frame: u64) {
    if std::mem::replace(&mut m.compact.back.frame, frame) == frame || back::dead() && m.compact.back.round.is_none() {
        return;
    }
    if m.compact.back.rule.stopped() && m.compact.back.round.is_none() {
        return;
    }
    let now = crate::host::now_ms();
    let (at, out) = back::out(now);
    let room = crate::cardmem::figures().and_then(|f| f.target().checked_sub(f.used));
    let look = back::Look { now, frame, out, room, play: crate::cardhome::plays(now) };
    if now >= m.compact.back.next {
        m.compact.back.next = now + back::LOOK_MS;
        m.compact.back.left = back::LOOK_BYTES;
    }
    let begins = m.compact.now.is_none() && !m.compact.draining && m.compact.back.rule.begins(look);
    let round = match m.compact.back.round.take() {
        None if begins => {
            tracing::info!(
                "card memory: {} MB of the game wait in the PC's memory and {} MB are free on the card: the texture heaps out there \
                 are looked for (LEILA_CARD_RETURN)",
                out.unwrap_or(0) >> 20,
                room.unwrap_or(0) >> 20
            );
            Some(Round::Listing(0, HashMap::new()))
        }
        None => None,
        Some(Round::Settling(until, moved)) => {
            if at < until {
                Some(Round::Settling(until, moved))
            } else {
                say_ended(m.compact.back.rule.ended(now, out), moved, out);
                None
            }
        }
        Some(round) if room.is_none() || !look.play || back::dead() => {
            let moved = if let Round::Moving(mv) = round { mv.moved } else { 0 };
            crate::texheap::drain(0);
            if back::dead() {
                m.compact.back.rule.stop();
                None
            } else {
                Some(settle(now, moved))
            }
        }
        Some(Round::Listing(from, mut seen)) => {
            let to = list(m, from, &mut seen);
            if to < m.slots.len() {
                Some(Round::Listing(to, seen))
            } else {
                let samples = seen.into_iter().filter_map(|(heap, of)| {
                    Some(back::Sample { heap, texture: of.made()?.clone(), of: Some(of), part: 0, fresh: false })
                });
                let _ = back::answer();
                back::time(samples.collect()).then_some(Round::Timing).or_else(|| Some(settle(now, 0)))
            }
        }
        Some(Round::Timing) => match back::answer() {
            None => Some(Round::Timing),
            Some(answer) => {
                let told: Vec<(usize, bool)> = answer.samples.iter().zip(&answer.lies).filter_map(|(s, l)| Some((s.heap, (*l)?))).collect();
                let out: Vec<usize> = told.iter().filter(|t| !t.1).map(|t| t.0).collect();
                tracing::info!(
                    "card memory: of {} texture heaps timed {} lie in the PC's memory, {} could not be told (LEILA_CARD_RETURN)",
                    answer.lies.len(),
                    out.len(),
                    answer.lies.len() - told.len()
                );
                for &heap in &out {
                    crate::texheap::drain(heap);
                }
                let good = told.iter().filter(|t| t.1).map(|t| t.0).collect();
                Some(Round::Moving(Move { out, good, ..Default::default() }))
            }
        },
        Some(Round::Moving(mut mv)) => {
            if bring(m, &mut mv, room.unwrap_or(0)) {
                Some(Round::Moving(mv))
            } else {
                crate::texheap::drain(0);
                Some(settle(now, mv.moved))
            }
        }
    };
    m.compact.back.round = round;
}

fn settle(now: u64, moved: u64) -> Round {
    Round::Settling(now + if moved == 0 { 0 } else { 2 * held_ms() }, moved)
}

fn say_ended(went: back::Went, moved: u64, out: Option<u64>) {
    let next = match went {
        back::Went::Back => "it came back",
        back::Went::Nothing => "nothing came back; tried again later",
        back::Went::Last => "nothing came back; not tried again in this run",
    };
    tracing::info!(
        "card memory: {} MB of textures moved to heaps on the card, {} MB of the game wait in the PC's memory now: {next} \
         (LEILA_CARD_RETURN)",
        moved >> 20,
        out.unwrap_or(0) >> 20
    );
}

fn list(m: &mut Mips, from: usize, seen: &mut HashMap<usize, Arc<Hosted>>) -> usize {
    let Some(host) = crate::host::host_if_initialized() else { return m.slots.len() };
    let to = m.slots.len().min(from + SLOTS_IN_ONE);
    for slot in &m.slots[from..to] {
        let Some(r) = slot.record.as_ref() else { continue };
        let Some((_, _, hosted)) = r.shown.as_ref() else { continue };
        let still = r.changes.is_empty()
            && r.loaded.as_ref().is_none_or(|l| l.sent && l.unsent.is_none() && l.landing.is_none() && !l.had_object);
        let larger = || seen.get(&hosted.heap()).is_none_or(|s| s.bytes() < hosted.bytes());
        if still
            && hosted.heap() != 0
            && hosted.ready()
            && hosted.copied_before_any_reader()
            && larger()
            && back::can_tell(&host, hosted)
        {
            seen.insert(hosted.heap(), hosted.clone());
        }
    }
    to
}

fn bring(m: &mut Mips, mv: &mut Move, room: u64) -> bool {
    if let Some(heap) = mv.fresh {
        let Some(answer) = back::answer() else { return true };
        mv.fresh = None;
        if answer.lies.iter().any(|l| *l != Some(true)) {
            tracing::info!("card memory: a new texture heap is not the card's memory: not used (LEILA_CARD_RETURN)");
            mv.filler = None;
            return false;
        }
        mv.good.insert(heap);
    }
    let Some(mut heap) = mv.now.take() else {
        let Some(heap) = mv.out.pop() else { return false };
        let size = crate::texheap::block_size();
        mv.now = Some(Heap { heap, size, stage: Stage::Finding(0), looks: 0, skipped: false, groups: HashMap::new() });
        return true;
    };
    let pace = crate::cardpack::USUAL;
    let part = match heap.stage {
        Stage::Waiting(frame) => {
            if crate::frame::current() >= frame {
                heap.groups.clear();
                heap.stage = Stage::Finding(0);
            }
            Part::On
        }
        Stage::Finding(from) => {
            let to = find(m, &mut heap, from, pace);
            heap.stage = Stage::Finding(to);
            if to < m.slots.len() {
                Part::On
            } else {
                heap.looks += 1;
                match all_can_leave(m, &heap) {
                    Ok(()) => {
                        heap.stage = Stage::Moving;
                        Part::On
                    }
                    Err([0, _]) if heap.looks < LOOKS => {
                        heap.stage = Stage::Waiting(crate::frame::current() + pace.look_frames);
                        Part::On
                    }
                    Err(_) => Part::Not,
                }
            }
        }
        Stage::Moving => bring_part(m, mv, &mut heap, room),
    };
    match part {
        Part::On => mv.now = Some(heap),
        Part::Done => {
            m.compact.going.push_back((crate::host::moment(), heap.size));
            EMPTIED.fetch_add(1, Relaxed);
        }
        Part::Not => {}
    }
    true
}

fn bring_part(m: &mut Mips, mv: &mut Move, heap: &mut Heap, room: u64) -> Part {
    let pace = crate::cardpack::USUAL;
    let began = std::time::Instant::now();
    let (mut bytes, mut count) = (0, 0);
    while bytes < pace.bytes && count < pace.textures && m.compact.back.left > 0 && began.elapsed() < MOST_TIME {
        let Some(key) = heap.groups.iter().max_by_key(|(_, g)| g.bytes).map(|(&key, _)| key) else {
            if std::mem::take(&mut heap.skipped) {
                heap.stage = Stage::Waiting(crate::frame::current() + pace.look_frames);
                return Part::On;
            }
            return Part::Done;
        };
        let Some(group) = heap.groups.remove(&key) else { return Part::Not };
        let Some(hosted) = group.hosted.upgrade() else { continue };
        count += 1;
        match fate(m, &hosted, &group.handles) {
            Fate::Moves => {}
            Fate::Leaves => continue,
            Fate::Later | Fate::Stays => {
                heap.skipped = true;
                continue;
            }
        }
        match hosted.twin_elsewhere() {
            Some(copy) if mv.good.contains(&copy.heap()) => {
                let moved = move_into(m, &hosted, &group.handles, copy).unwrap_or(0);
                mv.filler = None;
                mv.moved += moved;
                m.compact.done[1] += moved;
                m.compact.back.left = m.compact.back.left.saturating_sub(moved);
                bytes += moved;
            }
            Some(copy) => {
                crate::texheap::drain(copy.heap());
                heap.groups.insert(key, group);
            }
            None => {
                heap.groups.insert(key, group);
                let block = crate::texheap::block_size();
                if mv.filler.is_some() || room < 2 * block {
                    return Part::Not;
                }
                let Some(host) = crate::host::host_if_initialized() else { return Part::Not };
                let Some((new, filler)) = back::new_heap(&host) else { return Part::Not };
                let sample = |part| back::Sample { heap: new, texture: filler.clone(), of: None, part, fresh: true };
                if !back::time([0, 2, 4].map(sample).into()) {
                    return Part::Not;
                }
                (mv.fresh, mv.filler) = (Some(new), Some(filler));
                return Part::On;
            }
        }
    }
    Part::On
}

pub(crate) fn second() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if !(enabled() || USED.load(Relaxed)) || now.saturating_sub(LAST.load(Relaxed)) < 30_000 {
        return;
    }
    LAST.store(now, Relaxed);
    let Some([heaps, taken]) = crate::texheap::bytes() else { return };
    let [frames, us, longest, fast, fast_longest] = TOOK.each_ref().map(|t| t.swap(0, Relaxed));
    let (done, no_room, stay, held) = with_mips(|m| {
        let c = &m.compact;
        (c.done, c.no_room, c.stay, c.held.iter().filter_map(|(_, h)| h.bytes()).sum::<u64>())
    });
    tracing::info!(
        "texture heaps: {} MB, free in them {} MB; since the start moved out of {} heaps, {} MB of textures ({} MB of them \
         still held where they were); stopped for want of room {}; left alone {} heaps for {} MB with a resource \
         object and {} MB not ready or of no handle; {:.3} ms a frame on the processor, {:.3} ms the longest; at the faster \
         pace (LEILA_CARD_PACK_FAST) {fast} of {frames} frames, {:.3} ms the longest",
        heaps >> 20, heaps.saturating_sub(taken) >> 20, done[0], done[1] >> 20, held >> 20, no_room,
        stay[0], stay[1] >> 20, stay[2] >> 20, us as f64 / 1e3 / frames.max(1) as f64, longest as f64 / 1e3,
        fast_longest as f64 / 1e3,
    );
}

#[cfg(test)]
mod back_tests {
    use super::*;

    fn loaded(seed: u32) -> u64 {
        let desc: [u32; 14] = [3, 0, 0, 0, 1024, 0, 1024, 1 | 3 << 16, 28, 1, 0, 0, 0, 0];
        let key = crate::resource::placed_desc_key(&desc);
        let size = crate::texevents::handle_shape(&key, 0).expect("a console layout").layout().size as usize;
        let mut x = seed.wrapping_mul(0x9e37_79b9) | 1;
        let bytes: Vec<u8> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x.to_le_bytes()
        })
        .flatten()
        .take(size)
        .collect();
        let of = Loaded { texture: seed as usize, desc, memory: bytes.as_ptr() as usize, size: size as u64, row_prefix_len: 0 };
        let handle = hand_out_loaded(&of);
        field_names(handle, true);
        handle
    }

    fn frame(host: &crate::host::Host) {
        let mut list = host.new_list().expect("list");
        list.mark_title();
        list.close();
        host.execute(&[&list]);
        crate::frame::pass_for_test(1);
    }

    fn shown(handle: u64) -> Arc<Hosted> {
        with_mips(|m| record(m, handle).ok().and_then(|r| r.shown.clone()).expect("shown").2)
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn textures_move_to_new_heaps_that_were_timed_first() {
        let envs = [("LEILA_ASYNC_COMPUTE", "1"), ("LEILA_GPU_TIMING", "0"), ("LEILA_CARD_RETURN", "1")];
        crate::host::alone_in_process::alone(module_path!(), "textures_move_to_new_heaps_that_were_timed_first", &envs, || {
            let host = crate::host::host().expect("D3D12 host");
            assert!(back::on(), "a card with memory of its own");
            let all: Vec<u64> = (1..=20).map(loaded).collect();
            (0..60).for_each(|_| frame(host));
            let texels = |handle| level_image(handle, 0).expect("level 0").bytes;
            let before: Vec<_> = all.iter().map(|&h| (shown(h).heap(), texels(h))).collect();
            let mut seen = HashMap::new();
            let mut from = 0;
            while from < with_mips(|m| m.slots.len()) {
                from = with_mips(|m| list(m, from, &mut seen));
            }
            let mut out: Vec<usize> = before.iter().map(|b| b.0).collect();
            out.sort_unstable();
            out.dedup();
            assert!(out.iter().all(|heap| seen.contains_key(heap)), "one that can be timed in each");
            drop(seen);
            out.iter().for_each(|&heap| assert!(crate::texheap::drain(heap)));
            let mut mv = Move { out, ..Default::default() };
            let mut frames = 0;
            while with_mips(|m| {
                m.compact.back.left = back::LOOK_BYTES;
                bring(m, &mut mv, 2 << 30)
            }) {
                frame(host);
                std::thread::sleep(std::time::Duration::from_millis(1));
                frames += 1;
                assert!(frames < 20_000 && !back::dead());
            }
            (0..4).for_each(|_| frame(host));
            println!("{} MB moved in {frames} frames, {} new heaps", mv.moved >> 20, mv.good.len());
            assert!(!mv.good.is_empty());
            for (&handle, (heap, was)) in all.iter().zip(&before) {
                assert!(mv.good.contains(&shown(handle).heap()) && shown(handle).heap() != *heap);
                assert!(texels(handle) == *was, "its texels");
            }
            crate::texheap::drain(0);
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
        });
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
