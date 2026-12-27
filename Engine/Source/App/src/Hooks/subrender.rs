use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use leila_game::subrender::{Act, By, Fill, Subrender, Table};

const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    homes: Vec<usize>,
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

const SHARDS: usize = 64;

const TRACK_TLS_SIZE: usize = 2048;
const SHADOW_TLS_SIZE: usize = 512;

#[inline(always)]
fn hash_usize(x: usize) -> usize {
    let h = (x >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15usize);
    h ^ (h >> 32) ^ (h >> 16)
}

#[inline(always)]
fn hash_shadow_key(row: usize, thread: usize, index: usize) -> usize {
    let h = (hash_usize(row) ^ thread.wrapping_mul(0x517C_C1B7_2722_0A95usize))
        .wrapping_mul(0x9E37_79B9_7F4A_7C15usize)
        ^ index;
    h ^ (h >> 32) ^ (h >> 16)
}

type TrackMap = std::collections::HashMap<usize, &'static [std::sync::atomic::AtomicU64; 6]>;
static TRACK: [std::sync::RwLock<Option<TrackMap>>; SHARDS] = [const { std::sync::RwLock::new(None) }; SHARDS];

thread_local! {
    static TRACK_TLS: std::cell::UnsafeCell<Box<[(usize, Option<&'static [std::sync::atomic::AtomicU64; 6]>); TRACK_TLS_SIZE]>> =
        std::cell::UnsafeCell::new(vec![(0, None); TRACK_TLS_SIZE].into_boxed_slice().try_into().unwrap());
    static SHADOW_TLS: std::cell::UnsafeCell<Box<[((usize, usize, usize), usize); SHADOW_TLS_SIZE]>> =
        std::cell::UnsafeCell::new(vec![((0, 0, 0), 0); SHADOW_TLS_SIZE].into_boxed_slice().try_into().unwrap());
}

#[cold]
fn track_cell_slow(entry: usize) -> &'static [std::sync::atomic::AtomicU64; 6] {
    let shard = &TRACK[hash_usize(entry) & (SHARDS - 1)];
    if let Some(cells) = shard.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry).copied()) {
        return cells;
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    *map.get_or_insert_with(Default::default)
        .entry(entry)
        .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])))
}

extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let idx = hash_usize(entry) & (TRACK_TLS_SIZE - 1);
    let cells = TRACK_TLS.with(|tls| {
        let table = unsafe { &mut *tls.get() };
        let slot_ref = &mut table[idx];
        if slot_ref.0 == entry
            && let Some(cells) = slot_ref.1
        {
            return cells;
        }
        let cells = track_cell_slow(entry);
        *slot_ref = (entry, Some(cells));
        cells
    });
    &cells[at]
}

fn track_made(entry: usize, _: usize) {
    let shard = &TRACK[hash_usize(entry) & (SHARDS - 1)];
    if let Some(cells) = shard.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry).copied()) {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

#[repr(C, align(16))]
struct View([u8; 32]);

type ShadowMap = std::collections::HashMap<(usize, usize, usize), usize>;
static SHADOW_VIEWS: [std::sync::RwLock<Option<ShadowMap>>; SHARDS] = [const { std::sync::RwLock::new(None) }; SHARDS];

#[cold]
fn shadow_view_slow(key: (usize, usize, usize), hash: usize) -> usize {
    let shard = &SHADOW_VIEWS[hash & (SHARDS - 1)];
    if let Some(known) = shard.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&key).copied()) {
        return known;
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    *map.get_or_insert_with(Default::default)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
}

extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let thread = scaled >> 4;
    let key = (row, thread, index);
    let hash = hash_shadow_key(row, thread, index);
    let idx = hash & (SHADOW_TLS_SIZE - 1);
    let view = SHADOW_TLS.with(|tls| {
        let table = unsafe { &mut *tls.get() };
        let slot_ref = &mut table[idx];
        if slot_ref.0 == key && slot_ref.1 != 0 {
            return slot_ref.1;
        }
        let view = shadow_view_slow(key, hash);
        *slot_ref = (key, view);
        view
    });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn leila_shadow_view_r12();
    fn leila_shadow_view_r15();
    fn leila_track_load_first();
    fn leila_track_store_first();
    fn leila_track_clear_second();
    fn leila_track_load_second();
    fn leila_track_store_second();
    fn leila_track_clear_first();
}

std::arch::global_asm!(
    "
    .globl leila_track_cell
leila_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl leila_shadow_view
leila_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl leila_shadow_view_r12
leila_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call leila_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl leila_shadow_view_r15
leila_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call leila_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl leila_track_load_first
leila_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl leila_track_store_first
leila_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl leila_track_clear_second
leila_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl leila_track_load_second
leila_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl leila_track_store_second
leila_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl leila_track_clear_first
leila_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call leila_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        leila_loader::replay_for(live.added);
    });
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    crate::rage_opt::bump_frame_epoch();
    let result = original(list, b, c, d);
    crate::subrender_lpt::flush_pending_wakes();
    result
}

static RESET: AtomicUsize = AtomicUsize::new(0);

extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

static PARTICLES: AtomicUsize = AtomicUsize::new(0);

extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]);
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]);
    stub.extend([0x40, 0x88, 0xB0]);
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]);
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]);
    stub.push(0xC3);
    stub
}

fn default_workers(most: usize, logical: usize) -> Option<usize> {
    if most <= BUILT {
        return None;
    }
    Some((logical / 2).clamp(BUILT + 1, most))
}

fn asked_with(asked: Option<&str>, most: usize, logical: usize, sched: bool, cores: usize) -> Option<usize> {
    if let Some(text) = asked {
        return match parse_workers(text, cores, most) {
            Ok(threads) => threads,
            Err(()) => {
                tracing::warn!(
                    "recording threads: LEILA_SUBRENDER_WORKERS={text} is not {BUILT} to {most} or `auto`; the title keeps its {BUILT}"
                );
                None
            }
        };
    }
    if sched {
        return default_workers(most, logical);
    }
    (most > BUILT).then_some(most)
}

fn asked(most: usize) -> Option<usize> {
    let asked = std::env::var("LEILA_SUBRENDER_WORKERS").ok();
    let sched = leila_core::switch::on("LEILA_THIN_SCHED");
    let logical = std::thread::available_parallelism().map_or(8, |n| n.get());
    let cores = leila_hle::modules::placement::physical_cores().unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(BUILT, |n| n.get())
    });
    asked_with(asked.as_deref(), most, logical, sched, cores)
}

fn parse_workers(text: &str, cores: usize, most: usize) -> Result<Option<usize>, ()> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("auto") {
        let n = cores.clamp(BUILT, most.max(BUILT));
        return Ok((n > BUILT).then_some(n));
    }
    match text.parse::<usize>() {
        Ok(n) if n == BUILT => Ok(None),
        Ok(n) if (BUILT + 1..=most).contains(&n) => Ok(Some(n)),
        _ => Err(()),
    }
}

pub fn recording_threads(blake3_hex: &str, base: usize) {
    let Some(s) = leila_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    let Some(threads) = asked((BUILT + s.added.len().min(leila_loader::MAX_ADDED)).min(8)) else {
        crate::subrender_lpt::install(s, base, BUILT);
        crate::title_async::install(&s.async_mask, base);
        return;
    };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = leila_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    let moved: Vec<leila_loader::Moved> = s
        .tables
        .iter()
        .map(|t| leila_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    let homes = match unsafe { leila_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            crate::subrender_lpt::install(s, base, threads);
            tracing::info!(
                "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off"
            );
        }
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        leila_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { leila_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { leila_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &leila_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    leila_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    leila_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { leila_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { leila_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { leila_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    unsafe { leila_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { leila_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        leila_track_load_first,
        leila_track_store_first,
        leila_track_clear_second,
        leila_track_load_second,
        leila_track_store_second,
        leila_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { leila_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [leila_shadow_view_r12, leila_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { leila_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { leila_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_without_sched_is_most() {
        assert_eq!(asked_with(None, 8, 12, false, 6), Some(8));
        assert_eq!(asked_with(None, 5, 16, false, 8), None);
    }

    #[test]
    fn sched_default_scales_with_logical_processors() {
        assert_eq!(asked_with(None, 8, 8, true, 4), Some(6));
        assert_eq!(asked_with(None, 8, 12, true, 6), Some(6));
        assert_eq!(asked_with(None, 8, 14, true, 6), Some(7));
        assert_eq!(asked_with(None, 8, 16, true, 8), Some(8));
        assert_eq!(asked_with(None, 8, 32, true, 16), Some(8));
        assert_eq!(asked_with(Some("5"), 8, 12, true, 6), None);
        assert_eq!(asked_with(Some("7"), 8, 12, true, 6), Some(7));
        assert_eq!(asked_with(Some("bad"), 8, 12, true, 6), None);
        assert_eq!(BUILT, 5);
    }

    #[test]
    fn explicit_worker_count_wins_and_thin_sched_precedes_default_auto() {
        assert_eq!(asked_with(Some("6"), 8, 4, true, 6), Some(6));
        assert_eq!(asked_with(Some(" 5 "), 8, 32, true, 6), None);
        assert_eq!(asked_with(Some("9"), 8, 32, true, 6), None);
        assert_eq!(asked_with(Some("junk"), 8, 32, true, 6), None);
        assert_eq!(asked_with(Some("auto"), 8, 32, true, 6), Some(6));
        assert_eq!(asked_with(None, 8, 32, true, 6), Some(8));
        assert_eq!(asked_with(None, 8, 14, true, 6), Some(7));
    }

    #[test]
    fn auto_workers_follow_the_hosts_physical_cores() {
        assert_eq!(parse_workers("auto", 4, 8), Ok(None));
        assert_eq!(parse_workers("auto", 5, 8), Ok(None));
        assert_eq!(parse_workers(" AUTO ", 6, 8), Ok(Some(6)));
        assert_eq!(parse_workers("auto", 8, 8), Ok(Some(8)));
        assert_eq!(parse_workers("auto", 16, 8), Ok(Some(8)));
        assert_eq!(parse_workers("auto", 8, 5), Ok(None));
        assert_eq!(parse_workers("auto", 0, 8), Ok(None));
    }

    #[test]
    fn explicit_worker_counts_are_unchanged_and_bad_values_are_rejected() {
        assert_eq!(parse_workers("5", 4, 8), Ok(None));
        assert_eq!(parse_workers("6", 4, 8), Ok(Some(6)));
        assert_eq!(parse_workers("8", 4, 8), Ok(Some(8)));
        assert_eq!(parse_workers("4", 4, 8), Err(()));
        assert_eq!(parse_workers("9", 4, 8), Err(()));
        assert_eq!(parse_workers("junk", 4, 8), Err(()));
        assert_eq!(BUILT, 5);
    }

    #[test]
    fn track_cell_tls_returns_stable_pointers_and_observes_in_place_reset() {
        let entry = 0x1000_2040usize;
        let p1 = track_cell(entry, BUILT, 0);
        let p2 = track_cell(entry, BUILT, 0);
        assert_eq!(p1, p2);
        unsafe { (*p1).store(0xDEAD_BEEF, Ordering::Relaxed) };
        track_made(entry, 0);
        assert_eq!(unsafe { (*p2).load(Ordering::Relaxed) }, 0);

        let other = std::thread::spawn(move || track_cell(entry, BUILT, 0) as usize).join().unwrap();
        assert_eq!(other, p1 as usize);
    }

    #[test]
    fn shadow_view_tls_copies_first_view_and_reuses_slot() {
        let mut first_view = [0u8; 32];
        for (i, b) in first_view.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3);
        }
        let table = [first_view.as_ptr() as usize];
        let table_ptr = table.as_ptr() as usize;
        let row = &table_ptr as *const usize as usize;
        let v1 = shadow_view(row, 5 << 4, 0);
        let v2 = shadow_view(row, 5 << 4, 0);
        assert_eq!(v1, v2);
        let copied = unsafe { std::slice::from_raw_parts(v1 as *const u8, 32) };
        assert_eq!(copied, &first_view);
    }

    #[test]
    fn hash_usize_spreads_power_of_two_spaced_addresses_across_shards_and_tls() {
        let mut shards = std::collections::HashSet::new();
        let mut slots = std::collections::HashSet::new();
        for i in 0..64usize {
            let addr = 0x1_0000_0000usize + i * 4096;
            let h = hash_usize(addr);
            shards.insert(h & (SHARDS - 1));
            slots.insert(h & (TRACK_TLS_SIZE - 1));
        }
        assert!(shards.len() >= 32, "expected wide shard spread, got {}", shards.len());
        assert!(slots.len() >= 56, "expected wide TLS spread, got {}", slots.len());
    }
}
