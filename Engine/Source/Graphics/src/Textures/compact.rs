use std::sync::atomic::AtomicBool;

use super::*;

const FLOOR: u64 = 192 << 20;
const MOST_BYTES: u64 = 8 << 20;
const MOST_TEXTURES: usize = 16;
const MOST_SLOTS: usize = 2048;
const HELD_MS: u64 = 10_000;
const HELD_FRAMES: u64 = 120;
const AGAIN_MS: u64 = 60_000;
const LOOKS: u32 = 3;
const LOOK_FRAMES: u64 = 30;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_TEX_COMPACT");
        tracing::info!(on, "card memory: streamed textures move out of the emptiest heaps while the card is over its target (LEILA_TEX_COMPACT; LEILA_CARD_ROOM too)");
        on
    }) || crate::cardroom::on()
}

static EMPTIED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn emptied() -> u64 {
    EMPTIED.load(Relaxed)
}

fn floor() -> u64 {
    if crate::cardroom::on() { crate::cardroom::TEXTURE_FLOOR } else { FLOOR }
}

static USED: AtomicBool = AtomicBool::new(false);

struct Group {
    hosted: std::sync::Weak<Hosted>,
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

fn move_out(m: &mut Mips, hosted: &Arc<Hosted>, handles: &[u64]) -> Option<u64> {
    let copy = hosted.twin_elsewhere()?;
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
    if (on || USED.load(Relaxed)) && LAST.swap(now, Relaxed) != now {
        let over = crate::cardmem::figures().filter(|_| on).map_or(0, |f| f.used.saturating_sub(f.target()));
        with_mips(|m| step(m, over));
    }
}

fn step(m: &mut Mips, over: u64) {
    while m.compact.held.front().is_some_and(|(at, _)| crate::host::long_ago(*at, HELD_MS, HELD_FRAMES)) {
        m.compact.held.pop_front();
    }
    while m.compact.going.front().is_some_and(|(at, _)| crate::host::long_ago(*at, HELD_MS, HELD_FRAMES)) {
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
            let to = m.slots.len().min(from + MOST_SLOTS);
            for index in from..to {
                let slot = &m.slots[index];
                if let Some((_, _, hosted)) = slot.record.as_ref().and_then(|r| r.shown.as_ref())
                    && hosted.heap() == heap.heap
                {
                    let group = heap.groups.entry(Arc::as_ptr(hosted) as usize);
                    let group = group.or_insert_with(|| Group { hosted: Arc::downgrade(hosted), handles: Vec::new() });
                    group.handles.push(handle_of(index as u32, slot.generation));
                }
            }
            heap.stage = Stage::Finding(to);
            if to == m.slots.len() {
                heap.looks += 1;
                heap.stage = match all_can_leave(m, &heap) {
                    Ok(()) => Stage::Moving,
                    Err([0, _]) if heap.looks < LOOKS => Stage::Waiting(crate::frame::current() + LOOK_FRAMES),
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
            while bytes < MOST_BYTES && count < MOST_TEXTURES {
                let Some(key) = heap.groups.keys().next().copied() else {
                    if std::mem::take(&mut heap.skipped) {
                        heap.stage = Stage::Waiting(crate::frame::current() + LOOK_FRAMES);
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
            }
        }
    }
    m.compact.now = Some(heap);
}

fn begin(m: &mut Mips) {
    let Some(e) = crate::texheap::emptiest(floor()) else {
        let now = crate::host::now_ms();
        if m.compact.draining && m.compact.held.is_empty() && now.saturating_sub(m.compact.again) >= AGAIN_MS {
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

pub(crate) fn second() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if !(enabled() || USED.load(Relaxed)) || now.saturating_sub(LAST.load(Relaxed)) < 30_000 {
        return;
    }
    LAST.store(now, Relaxed);
    let Some([heaps, taken]) = crate::texheap::bytes() else { return };
    let (done, no_room, stay, held) = with_mips(|m| {
        let c = &m.compact;
        (c.done, c.no_room, c.stay, c.held.iter().filter_map(|(_, h)| h.bytes()).sum::<u64>())
    });
    tracing::info!(
        "texture heaps: {} MB, free in them {} MB; since the start moved out of {} heaps, {} MB of textures ({} MB of them \
         still held where they were); stopped for want of room {}; left alone {} heaps for {} MB with a resource \
         object and {} MB not ready or of no handle",
        heaps >> 20, heaps.saturating_sub(taken) >> 20, done[0], done[1] >> 20, held >> 20, no_room,
        stay[0], stay[1] >> 20, stay[2] >> 20,
    );
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
