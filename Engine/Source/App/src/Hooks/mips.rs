use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use leila_game::hooks::Function;
use leila_hle::mips::{self as layer, Kind, Range};

struct At {
    m: &'static leila_game::mips::Mips,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("set before the replacements are placed")
}

const TEXINFO: u64 = 0x1FFF_FFFF_FFFF_FFF8;

unsafe fn get<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

unsafe fn put<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

#[repr(C, align(16))]
struct Block<const N: usize>([u8; N]);

impl<const N: usize> Block<N> {
    fn new() -> Self {
        Self([0; N])
    }
    fn at(&self) -> usize {
        self.0.as_ptr() as usize
    }
    fn at_mut(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }
    fn u32(&mut self, offset: usize, value: u32) {
        self.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn u64(&mut self, offset: usize, value: u64) {
        self.0[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn f32(&mut self, offset: usize, value: f32) {
        self.u32(offset, value.to_bits());
    }
    fn get32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.0[offset..offset + 4].try_into().expect("four bytes"))
    }
    fn get_u16(&self, offset: usize) -> u16 {
        u16::from_le_bytes(self.0[offset..offset + 2].try_into().expect("two bytes"))
    }
    fn u16(&mut self, offset: usize, value: u16) {
        self.0[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn get64(&self, offset: usize) -> u64 {
        u64::from_le_bytes(self.0[offset..offset + 8].try_into().expect("eight bytes"))
    }
    unsafe fn copy16(&mut self, offset: usize, from: usize) {
        let bytes: [u8; 16] = unsafe { get(from) };
        self.0[offset..offset + 16].copy_from_slice(&bytes);
    }
}

impl At {
    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }
    fn g(&self, rva: usize) -> usize {
        self.base + rva
    }
    unsafe fn call0(&self, rva: usize) -> u64 {
        let f: extern "system" fn() -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f()
    }
    unsafe fn call1(&self, rva: usize, a: u64) -> u64 {
        let f: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a)
    }
    unsafe fn call2(&self, rva: usize, a: u64, b: u64) -> u64 {
        let f: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b)
    }
    unsafe fn call3(&self, rva: usize, a: u64, b: u64, c: u64) -> u64 {
        let f: extern "system" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b, c)
    }
    unsafe fn call4(&self, rva: usize, a: u64, b: u64, c: u64, d: u64) -> u64 {
        let f: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(self.f(rva)) };
        f(a, b, c, d)
    }

    fn pool_release(&self, bytes: u64) {
        unsafe { self.call1(self.m.calls.pool_release, bytes) };
    }
    fn round_size(&self, bytes: u32) -> u32 {
        unsafe { self.call1(self.m.calls.round_size, u64::from(bytes)) as u32 }
    }
    fn name_hash(&self, texinfo: usize) -> u64 {
        unsafe { self.call1(self.m.calls.name_hash, texinfo as u64) }
    }
    fn read(&self, texinfo: usize, entry: u32, extra: u32, destination: *mut u8, size: u32) {
        let c = &self.m.calls;
        unsafe {
            let offset = self.call2(c.file_offset, texinfo as u64, u64::from(entry)).wrapping_add(u64::from(extra));
            let file = self.call1(c.file_object, u64::from(get::<u8>(texinfo + 4)));
            let f: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = std::mem::transmute(self.f(c.read));
            f(file, offset, destination as u64, 0, u64::from(size));
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn read_for(&self, handle: u64, wants: bool, texinfo: usize, entry: u32, extra: u32, offset: u32, size: u32) {
        if wants {
            self.read(texinfo, entry, extra, layer::read_into(handle, u64::from(offset), u64::from(size)), size);
        } else {
            layer::not_read(u64::from(size));
        }
    }
    fn take_storage(&self, texture: u64, from: u64) {
        unsafe { self.call2(self.m.calls.take_storage, texture, from) };
    }
    fn release_ref(&self, texture: u64) {
        unsafe { self.call1(self.m.calls.release_ref, texture) };
    }
    fn set_min_mip(&self, texture: u64, first: u32) {
        unsafe { self.call3(self.m.calls.set_min_mip, texture, 2, u64::from(first)) };
    }
    fn slot_set_min_mip(&self, texinfo: usize, first: u32) {
        unsafe { self.call2(self.m.calls.slot_set_min_mip, u64::from(get::<u16>(texinfo + 6)), u64::from(first)) };
    }
    fn create_texture(&self, owner: u64, class: Class, address: u64, view_size: u64) -> u64 {
        let mut placement = Block::<48>::new();
        placement.u64(0x10, address);
        placement.u64(0x18, view_size);
        let clear = Block::<16>::new();
        unsafe {
            let f: extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                std::mem::transmute(self.f(self.m.calls.create_texture));
            f(owner, class.desc() as u64, 1, 2, placement.at() as u64, 8, 0, clear.at() as u64, 0, 0)
        }
    }
    fn d3d_desc(&self, out: &mut Block<56>, desc: usize, bind: u16) {
        unsafe { self.call4(self.m.calls.d3d_desc, out.at_mut() as u64, desc as u64, u64::from(bind), 1) };
    }
    fn tracked(&self, texture: usize) -> bool {
        unsafe { get::<u16>(texture + 0x12).wrapping_sub(1) < get::<u16>(self.g(self.m.globals.tracked)) }
    }
    fn class(&self, texinfo: usize) -> Class {
        let key = unsafe { get::<u32>(texinfo) };
        Class(self.g(self.m.globals.classes) + 56 * (key as usize & 0xFFF))
    }
    fn content(&self, texinfo: usize) -> Option<layer::Content> {
        unsafe {
            let file = get::<usize>(self.g(self.m.globals.files) + 8 * usize::from(get::<u8>(texinfo + 4)));
            if file == 0 {
                return None;
            }
            let first = get::<usize>(file);
            let index = texinfo.checked_sub(first)? & 0x7_FFFF_FFF8;
            Some(layer::Content { path: get::<u32>(file + 36), index: (index / 8) as u32 })
        }
    }
    fn slot(&self, texinfo: usize) -> Slot {
        unsafe { Slot(get::<usize>(self.g(self.m.globals.slots)) + 16 * usize::from(get::<u16>(texinfo + 6))) }
    }
}

#[derive(Clone, Copy)]
struct Class(usize);

impl Class {
    fn word(self, offset: usize) -> u16 {
        unsafe { get(self.0 + offset) }
    }
    fn key(self) -> u32 {
        unsafe { get(self.0) }
    }
    fn d1(self) -> u32 {
        unsafe { get(self.0 + 4) }
    }
    fn n(self) -> u32 {
        (self.d1() >> 24) & 7
    }
    fn late_view(self) -> bool {
        self.d1() & 0x800_0000 != 0
    }
    fn entries(self) -> u32 {
        (self.d1() & 7) + u32::from(self.key() >= 0x1000_0000)
    }
    fn first(self, k: u32) -> u32 {
        self.entries().wrapping_sub(k)
    }
    fn offset(self, entry: u32) -> u16 {
        self.word(24 + 2 * entry as usize)
    }
    fn pages(self, entry: u32) -> u16 {
        self.word(32 + 2 * entry as usize)
    }
    fn slices(self) -> u16 {
        self.word(40)
    }
    fn stride(self) -> u16 {
        self.word(42)
    }
    fn size(self) -> u32 {
        unsafe { get(self.0 + 44) }
    }
    fn base(self) -> u16 {
        self.word(48)
    }
    fn desc(self) -> usize {
        self.0 + 8
    }
}

#[derive(Clone, Copy)]
struct Slot(usize);

impl Slot {
    fn texture(self) -> u64 {
        unsafe { get(self.0) }
    }
    fn set_texture(self, texture: u64) {
        unsafe { put(self.0, texture) }
    }
    fn dword8(self) -> u32 {
        unsafe { get(self.0 + 8) }
    }
    fn pending(self) -> &'static AtomicU8 {
        unsafe { &*((self.0 + 11) as *const AtomicU8) }
    }
    fn requested(self) -> u8 {
        unsafe { get(self.0 + 12) }
    }
    fn set_requested(self, levels: u32) {
        unsafe { put(self.0 + 12, levels as u8) }
    }
    fn resident(self) -> u8 {
        unsafe { get(self.0 + 14) }
    }
    fn set_resident(self, levels: u32) {
        unsafe { put(self.0 + 14, levels as u8) }
    }
    fn shown(self, class: Class) -> u32 {
        let levels = self.requested().min(self.resident());
        if levels != 0 { class.first(u32::from(levels)) } else { 15 }
    }
}

#[derive(Clone, Copy)]
struct Entry(usize);

impl Entry {
    fn levels(self) -> u64 {
        unsafe { get(self.0) }
    }
    fn texinfo(self) -> usize {
        (self.levels() & TEXINFO) as usize
    }
    fn cur(self) -> u32 {
        (self.levels() & 7) as u32
    }
    fn wanted(self) -> u32 {
        (self.levels() >> 61) as u32
    }
    fn memory(self) -> u64 {
        unsafe { get(self.0 + 8) }
    }
    fn set_memory(self, memory: u64) {
        unsafe { put(self.0 + 8, memory) }
    }
}

fn memory(texture: u64) -> u64 {
    unsafe { get(texture as usize + 0x18) }
}

fn set_memory(texture: u64, value: u64) {
    unsafe { put(texture as usize + 0x18, value) }
}

#[derive(Clone, Copy)]
enum Warn {
    NotHandle,
    SmallCount,
    AddressOfHandle,
    ViewOfHandle,
    Reader,
    ReaderImage,
    LoadedMemory,
    LoadedImage,
    LoadedCopy,
    ViewLayout,
    RampTexture,
}

static WARNED: [AtomicBool; 11] = [const { AtomicBool::new(false) }; 11];

fn warn(kind: Warn, what: impl FnOnce() -> String) {
    if !WARNED[kind as usize].swap(true, Ordering::Relaxed) {
        tracing::warn!("mips: {}", what());
    }
}

fn stop_grace_value(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(60)
}

fn stop_grace_secs() -> u64 {
    static GRACE: OnceLock<u64> = OnceLock::new();
    *GRACE.get_or_init(|| stop_grace_value(std::env::var("LEILA_MIPS_STOP_GRACE").ok().as_deref()))
}

fn unreached(address: u64, what: &str) -> ! {
    tracing::error!("mips: the title's branch at {address:#x} was reached ({what}), which is not transcribed; stopping");
    let grace = stop_grace_secs();
    if grace != 0 {
        std::thread::sleep(std::time::Duration::from_secs(grace));
    }
    std::process::abort()
}

static SMALL: LazyLock<Mutex<HashMap<u64, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static CPU_READ: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn small(size: u32) -> bool {
    size as u16 != 0
}

fn hand_out(t: &At, kind: Kind, texinfo: usize, class: Class, first: u32, size: u32, hash: u64) -> u64 {
    let mut desc = Block::<56>::new();
    t.d3d_desc(&mut desc, class.desc(), 8);
    let cpu_read = hash == t.m.globals.readback_hash;
    let d = class.desc();
    let (array, dim, levels, flags12, flags13) =
        unsafe { (get::<u16>(d + 4), get::<u8>(d + 6), get::<u8>(d + 0xA), get::<u8>(d + 0xC), get::<i8>(d + 0xD)) };
    let shifted = kind == Kind::Whole
        && dim == 2
        && array < 7
        && flags13 >= 0
        && flags12 & 0x10 == 0
        && first != u32::from(levels).wrapping_sub(1);
    let range = Range {
        kind,
        texinfo,
        class: unsafe { get(class.0) },
        desc: std::array::from_fn(|i| desc.get32(4 * i)),
        first,
        size: u64::from(size),
        cpu_read,
        shifted,
        content: t.content(texinfo),
    };
    let handle = layer::hand_out(&range);
    if cpu_read {
        CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).insert(handle);
    }
    handle
}

fn hand_out_whole(t: &At, texinfo: usize, class: Class, first: u32, size: u32, hash: u64, counter: &mut i32) -> u64 {
    let handle = hand_out(t, Kind::Whole, texinfo, class, first, size, hash);
    if small(size) {
        SMALL.lock().unwrap_or_else(|e| e.into_inner()).insert(handle, size);
        *counter = counter.wrapping_add(size as i32);
    }
    handle
}

fn release_whole(handle: u64, size: u32) -> Option<u32> {
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("a whole range given back is no handle ({handle:#x})"));
        return None;
    }
    let counted = SMALL.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    layer::release(handle);
    match counted {
        Some(bytes) if bytes != size => {
            warn(Warn::SmallCount, || format!("a small handle given back at {size:#x} bytes was counted at {bytes:#x}"));
            Some(bytes)
        }
        Some(bytes) => Some(bytes),
        None if small(size) => {
            warn(Warn::SmallCount, || format!("a small handle given back at {size:#x} bytes was not counted"));
            Some(size)
        }
        None => None,
    }
}

fn release_in_place(handle: u64) {
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("an in-place range given back is no handle ({handle:#x})"));
        return;
    }
    CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    layer::release(handle);
}

fn set_levels(handle: u64, first: u32) {
    if layer::is_handle(handle) {
        layer::set_levels(handle, first);
    } else {
        warn(Warn::NotHandle, || format!("an in-place texture's memory is no handle ({handle:#x})"));
    }
}

extern "system" fn residency_update(job: u64) -> u64 {
    let t = at();
    let job = job as usize;
    let mut counter: i32 = 0;
    unsafe {
        let (read_at, write_at) = (get::<u32>(job + 0x68), get::<u32>(job + 0x6C));
        if write_at != read_at {
            let ring = get::<usize>(job + 0x60);
            let (capacity, entries) = (get::<u32>(ring + 0x10), get::<usize>(ring));
            let mut i = read_at;
            loop {
                let entry = Entry(entries + 16 * i as usize);
                let levels = entry.levels();
                if (levels & 7) as u8 > (levels >> 61) as u8 {
                    let texinfo = entry.texinfo();
                    if levels < 1 << 61 || u64::from(t.class(texinfo).n()) < levels >> 61 {
                        drop_levels(t, texinfo, entry, &mut counter);
                    }
                }
                i += 1;
                if i == capacity {
                    i = 0;
                }
                if write_at == i {
                    break;
                }
            }
        }
        let out = get::<i32>(job + 0x7C);
        if out < 0 {
            t.pool_release(out.wrapping_mul(-65536) as i64 as u64);
        }
        let mut i = get::<u32>(job + 0x68);
        let write_at = get::<u32>(job + 0x6C);
        if write_at != i {
            let ring = get::<usize>(job + 0x60);
            let (capacity, entries) = (get::<u32>(ring + 0x10), get::<usize>(ring));
            loop {
                let entry = Entry(entries + 16 * i as usize);
                let texinfo = entry.texinfo();
                let class = t.class(texinfo);
                let (cur, w, n) = (entry.cur(), entry.wanted(), class.n());
                if cur >= w {
                    if w >= 1 && n >= w {
                        let first = class.first(w);
                        let bytes = u32::from(class.pages(first)) << 12;
                        let size = t.round_size(bytes);
                        let handle = hand_out_whole(t, texinfo, class, first, size, t.name_hash(texinfo), &mut counter);
                        entry.set_memory(handle);
                        t.read_for(handle, layer::wants_reads(handle), texinfo, first, 0, 0, bytes);
                        layer::issued(handle);
                        t.slot(texinfo).set_requested(entry.wanted());
                    }
                } else {
                    if cur == 0 {
                        let texture = if n >= w {
                            let size = t.round_size(u32::from(class.pages(class.first(w))) << 12);
                            fresh_range(t, texinfo, class.first(w), size, class.size(), &mut counter)
                        } else {
                            let hash = t.name_hash(texinfo);
                            let handle = hand_out(t, Kind::InPlace, texinfo, class, class.first(w), class.size(), hash);
                            let view = u64::from(class.size().wrapping_sub(u32::from(class.base())));
                            t.create_texture(hash, class, handle, view)
                        };
                        if texture == 0 {
                            unreached(0x1_4012_3060, "tex_create gave no texture for a mip slot");
                        }
                        entry.set_memory(texture);
                    } else if n >= w {
                        let size = t.round_size(u32::from(class.pages(class.first(w))) << 12);
                        let handle = hand_out_whole(t, texinfo, class, class.first(w), size, t.name_hash(texinfo), &mut counter);
                        entry.set_memory(handle);
                    } else if n >= cur {
                        let hash = t.name_hash(texinfo);
                        let handle = hand_out(t, Kind::InPlace, texinfo, class, class.first(w), class.size(), hash);
                        entry.set_memory(handle);
                    }
                    commit_levels(t, entry.texinfo(), entry);
                }
                i += 1;
                if i == capacity {
                    i = 0;
                }
                if write_at == i {
                    break;
                }
            }
        }
        let pages_in = get::<i32>(job + 0x78);
        t.pool_release((i64::from(pages_in.wrapping_shl(16))).wrapping_sub(i64::from(counter)) as u64);
        put::<u64>(job + 0x58, u64::MAX);
        let pending = t.g(t.m.globals.jobs_pending);
        put::<usize>(pending, get::<usize>(get::<usize>(pending)));
        put::<usize>(job, 0);
        let reading = t.g(t.m.globals.jobs_reading);
        let tail = t.g(t.m.globals.jobs_reading_tail);
        let last = if get::<usize>(reading) != 0 { get::<usize>(tail) } else { reading };
        put::<usize>(last, job);
        put::<usize>(tail, job);
        let seq = t.call0(t.m.calls.issued_seq);
        put::<u64>(job + 0x58, seq);
        seq
    }
}

fn fresh_range(t: &At, texinfo: usize, first: u32, size: u32, view: u32, counter: &mut i32) -> u64 {
    let class = t.class(texinfo);
    let hash = t.name_hash(texinfo);
    let handle = hand_out_whole(t, texinfo, class, first, size, hash, counter);
    let view = if view != 0 { view } else { size };
    t.create_texture(hash, class, handle, u64::from(view))
}

fn slot_takes(t: &At, slot: Slot, memory: u64) {
    if slot.texture() != 0 {
        t.take_storage(slot.texture(), memory);
    } else {
        slot.set_texture(memory);
        slot.set_resident(0);
    }
}

fn commit_levels(t: &At, texinfo: usize, entry: Entry) {
    let slot = t.slot(texinfo);
    let (cur, w) = (entry.cur(), entry.wanted());
    if cur == 0 && w == 0 {
        slot.set_texture(entry.memory());
        slot.set_resident(0);
        return;
    }
    let class = t.class(texinfo);
    let n = class.n();
    if n >= w {
        let memory = entry.memory();
        let handle = if memory == 0 {
            self::memory(slot.texture())
        } else if cur != 0 {
            memory
        } else {
            let handle = self::memory(memory);
            slot_takes(t, slot, memory);
            handle
        };
        let first = class.first(entry.wanted());
        let bytes = u32::from(class.pages(first)) << 12;
        t.read_for(handle, layer::wants_reads(handle), texinfo, first, 0, 0, bytes);
        layer::issued(handle);
        return;
    }
    let (handle, held) = if cur == 0 {
        slot_takes(t, slot, entry.memory());
        (self::memory(slot.texture()), 0)
    } else if n < cur {
        let handle = self::memory(slot.texture());
        set_levels(handle, class.first(w));
        (handle, cur)
    } else {
        (entry.memory(), 0)
    };
    let wants = layer::wants_reads(handle);
    let next = class.first(held + 1);
    let start = if held == 0 { 0 } else { class.offset(next) };
    let slices = class.slices();
    if slices != 0 {
        let to = u32::from(class.offset(next)) << 12;
        let last = class.first(w);
        let bytes = u32::from(class.pages(last).wrapping_add(class.offset(last)).wrapping_sub(start)) << 12;
        if slices == 1 {
            t.read_for(handle, wants, texinfo, next, 0, to, bytes);
            layer::issued(handle);
            return;
        }
    }
    if (held as u8) < (w as u8) {
        let mut k = held;
        loop {
            k += 1;
            let at = class.first(k);
            let level = unsafe { t.call2(t.m.calls.level_bytes, u64::from(get::<u32>(texinfo)), u64::from(at)) } as u32;
            if slices != 0 {
                let part = level & 0xFFF_0000;
                let mut from = 0u32;
                for slice in 0..u32::from(slices) {
                    let to = u32::from(class.offset(at)).wrapping_add(slice.wrapping_mul(u32::from(class.stride()))) << 12;
                    t.read_for(handle, wants, texinfo, at, from, to, part);
                    from = from.wrapping_add(part);
                }
            }
            if k == w {
                break;
            }
        }
    }
    layer::issued(handle);
}

fn drop_levels(t: &At, texinfo: usize, entry: Entry, counter: &mut i32) {
    let slot = t.slot(texinfo);
    let (cur, w) = (entry.cur(), entry.wanted());
    if cur == 0 && w == 0 {
        if slot.dword8() == 0 && slot.texture() != 0 {
            t.release_ref(slot.texture());
            slot.set_texture(0);
            slot.set_resident(0);
        }
        return;
    }
    let class = t.class(texinfo);
    let n = class.n();
    let keep = if n >= cur {
        if w != 0 {
            unreached(0x1_443C_4F4E, "a whole set dropped to some levels");
        }
        let size = t.round_size(u32::from(class.pages(class.first(cur))) << 12);
        let texture = slot.texture();
        if let Some(bytes) = release_whole(self::memory(texture), size) {
            *counter = counter.wrapping_sub(bytes as i32);
        }
        set_memory(texture, 0);
        entry.memory() != 0 || slot.dword8() != 0
    } else if w == 0 {
        let (dword8, memory) = (slot.dword8(), entry.memory());
        free_texture_va(slot.texture());
        memory != 0 || dword8 != 0
    } else {
        let handle = self::memory(slot.texture());
        set_levels(handle, class.first(w));
        layer::issued(handle);
        if u32::from(slot.resident()) > w {
            slot.set_resident(w);
        }
        return;
    };
    if keep {
        t.take_storage(slot.texture(), 0);
        t.set_min_mip(slot.texture(), 0);
    } else {
        t.release_ref(slot.texture());
        slot.set_texture(0);
    }
    slot.set_resident(0);
}

fn free_texture_va(texture: u64) {
    let handle = memory(texture);
    if handle != 0 {
        release_in_place(handle);
        set_memory(texture, 0);
    }
}

extern "system" fn release_levels(texinfo: u64, entry: u64) -> u64 {
    let t = at();
    let (texinfo, entry) = (texinfo as usize, Entry(entry as usize));
    let cur = entry.cur();
    if cur == 0 {
        return 0;
    }
    let w = entry.wanted();
    let slot = t.slot(texinfo);
    let class = t.class(texinfo);
    let n = class.n();
    if n >= cur {
        slot.set_requested(w);
        slot.pending().fetch_sub(1, Ordering::SeqCst);
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
            let first = slot.shown(class);
            if class.late_view() {
                t.set_min_mip(slot.texture(), first);
            } else {
                t.slot_set_min_mip(texinfo, first);
            }
        }
        let size = t.round_size(u32::from(class.pages(class.first(entry.cur()))) << 12);
        if let Some(bytes) = release_whole(entry.memory(), size).or((!small(size)).then_some(size)) {
            if bytes != 0 {
                t.pool_release(u64::from(bytes));
            }
        }
    } else if n >= w {
        slot.set_requested(w);
        slot.pending().fetch_sub(1, Ordering::SeqCst);
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
            t.slot_set_min_mip(texinfo, slot.shown(class));
        }
        let at = class.first(entry.cur());
        let bytes = ((u32::from(class.offset(at)) + u32::from(class.pages(at))) << 12).wrapping_add(0xFFFF) & 0x3FFF_0000;
        release_in_place(entry.memory());
        t.pool_release(u64::from(bytes));
    }
    0
}

extern "system" fn release_ready(key: u64, levels: u64, old: u64) -> u64 {
    let t = at();
    let cur = (levels & 7) as u32;
    if cur == 0 {
        return 1;
    }
    let class = Class(t.g(t.m.globals.classes) + 56 * (key as usize & 0xFFF));
    let n = class.n();
    if n < cur && u64::from(n) < levels >> 61 {
        return 1;
    }
    if !layer::is_handle(old) {
        warn(Warn::NotHandle, || format!("a releasing job's old memory is no handle ({old:#x})"));
        return 1;
    }
    u64::from(!layer::reads_pending(old))
}

extern "system" fn drop_ready(texinfo: u64, levels: u64) -> u64 {
    let t = at();
    let texinfo = texinfo as usize;
    let (cur, w) = ((levels & 7) as u32, (levels >> 61) as u32);
    if cur == 0 && w == 0 {
        return 1;
    }
    let class = t.class(texinfo);
    if class.n() < cur {
        if class.slices() == 0 {
            return 1;
        }
    } else if w != 0 {
        return 1;
    }
    let handle = memory(t.slot(texinfo).texture());
    if !layer::is_handle(handle) {
        warn(Warn::NotHandle, || format!("a dropping texture's memory is no handle ({handle:#x})"));
        return 1;
    }
    u64::from(!layer::reads_pending(handle))
}

extern "system" fn swap_in(texinfo: u64, entry: u64) -> u64 {
    let (texinfo, entry) = (texinfo as usize, Entry(entry as usize));
    #[cfg(feature = "diagnostics")]
    let w = entry.wanted();
    swap_levels(at(), texinfo, entry);
    #[cfg(feature = "diagnostics")]
    if texinfo != 0 {
        leila_hle::texevents::mips::swapped(texinfo, w as u8);
    }
    0
}

fn swap_levels(t: &At, texinfo: usize, entry: Entry) {
    let slot = t.slot(texinfo);
    let texture = slot.texture();
    if texture == 0 {
        return;
    }
    let (cur, w) = (entry.cur(), entry.wanted());
    let class = t.class(texinfo);
    let n = class.n();
    if cur != 0 && (n >= cur || n >= w) {
        let old = memory(texture);
        let pitch = if n >= cur {
            let bytes = if n >= w {
                u32::from(class.pages(class.first(w))) << 12
            } else {
                class.size().wrapping_sub(u32::from(class.base()))
            };
            bytes >> 10
        } else {
            4 * u32::from(class.pages(class.first(w)))
        };
        set_memory(texture, entry.memory());
        unsafe {
            let at = texture as usize;
            put::<u16>(at + 0xC, get::<u16>(at + 0xC) & 0xF000 | 0x400);
            put::<u32>(at + 8, pitch);
        }
        entry.set_memory(old);
        slot.pending().fetch_add(1, Ordering::SeqCst);
    } else {
        if slot.pending().load(Ordering::SeqCst) == 0 {
            slot.set_resident(entry.wanted());
        }
        entry.set_memory(0);
        slot.set_requested(entry.wanted());
    }
    if !class.late_view() || entry.memory() == 0 {
        t.set_min_mip(slot.texture(), slot.shown(class));
    }
}

extern "system" fn slot_free_memory(texinfo: u64, at_texture: u64) -> u64 {
    let t = at();
    let texinfo = texinfo as usize;
    let texture = unsafe { get::<u64>(at_texture as usize) };
    if memory(texture) != 0 {
        let class = t.class(texinfo);
        let index = unsafe { get::<u16>(texinfo + 6) };
        let slot = t.slot(texinfo);
        let requested = u32::from(slot.requested());
        let in_place = if requested != 0 { class.n() < requested } else { class.n() == 0 };
        if in_place {
            free_texture_va(texture);
        } else {
            let bytes =
                unsafe { t.call2(t.m.calls.requested_bytes, u64::from(get::<u32>(texinfo)), u64::from(index)) } as u32;
            let size = t.round_size(bytes);
            let owner = slot.texture();
            let given = release_whole(memory(owner), size).or((!small(size)).then_some(size));
            set_memory(owner, 0);
            if let Some(bytes) = given {
                if bytes != 0 {
                    t.pool_release(u64::from(bytes));
                }
            }
        }
    }
    unsafe {
        put::<u64>(at_texture as usize, 0);
        t.call1(t.m.calls.push_free, texinfo as u64);
    }
    texture
}

fn texture_address(texture: usize) -> u64 {
    unsafe {
        let resource = get::<usize>(texture + 0x20);
        if resource != 0 {
            let address: extern "system" fn(usize) -> u64 = std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x58));
            address(resource)
        } else {
            get(texture + 0x18)
        }
    }
}

extern "system" fn gpu_address(texture: u64) -> u64 {
    let address = texture_address(texture as usize);
    if layer::is_handle(address) && !layer::is_loaded(address) {
        warn(Warn::AddressOfHandle, || {
            format!("tex_get_gpu_address asked of texture {texture:#x}, whose memory is a handle ({address:#x})")
        });
    }
    address
}

fn placed_view(t: &At, texture: usize, resource: &Block<56>, view: &Block<64>, slot: u64) -> u64 {
    if layer::is_handle(texture_address(texture)) {
        unsafe {
            layer::view(resource.at() as *const [u32; 14], view.at() as *const [u32; 16], slot);
            t.call2(t.m.calls.publish_record, slot, 0)
        }
    } else {
        unsafe { t.call3(t.m.calls.create_placed_srv, resource.at() as u64, view.at() as u64, slot) }
    }
}

fn view_words(t: &At, texture: usize, srv: &Block<40>) -> Block<64> {
    let mut view = Block::<64>::new();
    unsafe { t.call2(t.m.calls.view_desc, view.at_mut() as u64, srv.at() as u64) };
    view.u64(0x28, texture_address(texture));
    let flags = unsafe { get::<u8>(texture + 0x45) };
    view.u32(0x3C, if flags & 0x40 != 0 { 0xFFFF_FFFC } else { 3 });
    view
}

extern "system" fn write_view(view: u64, texture: u64, params: u64) -> u64 {
    let t = at();
    let (view, tex, p) = (view as usize, texture as usize, params as usize);
    let mut slot = 0u64;
    unsafe {
        t.call1(t.m.calls.view_alloc, &mut slot as *mut u64 as u64);
        put::<u64>(view + 0x18, slot);
    }
    let pb = |o: usize| unsafe { get::<u8>(p + o) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let p32 = |o: usize| unsafe { get::<u32>(p + o) };
    let p64 = |o: usize| unsafe { get::<u64>(p + o) };
    let mut srv = Block::<40>::new();
    let texture_format = u32::from(tb(0x3F));
    let mut format = if pb(0x1A) != 0 { u32::from(pb(0x1A)) } else { texture_format };
    let mapping = p32(0);
    srv.u32(8, if mapping == 2 { 0x1688 } else { (mapping & 0xFFFF_EFFF) ^ 0x1924 });
    let c = u32::from(pb(0x18));
    match texture_format {
        0x37 => {
            if c != 1 {
                return 0;
            }
            format = 0x38;
        }
        0x76 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x77 + u32::from(c == 2);
        }
        0x14 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x15 + u32::from(c == 2);
        }
        0x28 => {
            if c != 1 {
                return 0;
            }
            format = 0x29;
        }
        _ => {
            if c != 0 && !(c == 1 && texture_format == 0x38) {
                return 0;
            }
        }
    }
    srv.u32(0, format);
    let f14 = p32(0x14) as f32;
    let (array, dim, msaa, flags13) = unsafe { (get::<u16>(tex + 0x3C), tb(0x3E), tb(0x41), get::<i8>(tex + 0x45)) };
    let kind = match pb(0x19) {
        0 => match dim {
            1 if msaa != 0 => if array > 1 || flags13 < 0 { 7 } else { 6 },
            1 => if array > 1 || flags13 < 0 { 5 } else { 4 },
            0 => if array > 1 || flags13 < 0 { 3 } else { 2 },
            2 => if array > 6 || flags13 < 0 { 10 } else { 9 },
            3 => 8,
            _ => return 0,
        },
        1 | 12 => return 0,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 => 5,
        7 => 7,
        8 => 9,
        9 => 10,
        10 | 11 => 8,
        _ => 0,
    };
    match kind {
        4 => {
            srv.u32(4, 4);
            srv.f32(0x1C, f14);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, u32::from(format == 0x16 || format == 0x78));
        }
        2 | 9 | 8 => {
            srv.u32(4, kind);
            srv.u64(0x10, p64(4));
            srv.f32(0x18, f14);
        }
        5 => {
            srv.u32(4, 5);
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x24, f14);
        }
        10 => {
            srv.u32(4, 10);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, p32(0xC).wrapping_mul(6));
            srv.u32(0x1C, p32(0x10));
            srv.f32(0x20, f14);
        }
        3 => {
            srv.u32(4, 3);
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x20, f14);
        }
        6 => {
            srv.u32(4, 6);
            srv.u32(0x10, 0);
        }
        7 => {
            srv.u32(4, 7);
            srv.u64(0x10, p64(0xC));
        }
        _ => {}
    }
    let alias = if pb(0x1B) == 1 { u32::from(tb(0x4B)) } else { 0 };
    if alias != 0 {
        srv.u32(0, alias);
    } else if t.tracked(tex) {
        unsafe { t.call3(t.m.calls.create_srv, get::<u64>(tex + 0x20), srv.at() as u64, slot) };
        return 1;
    }
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    if alias != 0 {
        unsafe {
            let object = get::<usize>(tex + 0x20);
            if layer::is_handle(get::<u64>(tex + 0x18)) {
                warn(Warn::ViewOfHandle, || format!("an alias-format view of texture {tex:#x}, whose memory is a handle"));
            }
            let describe: extern "system" fn(usize, usize) -> u64 =
                std::mem::transmute(get::<usize>(get::<usize>(object) + 0x50));
            describe(object, resource.at_mut());
        }
        resource.u32(0x20, alias);
        resource.0[0x30] &= 0xFA;
    } else {
        t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    }
    placed_view(t, tex, &resource, &words, slot);
    1
}

extern "system" fn rewrite_view(view: u64, first: u64, mode: u64) -> u64 {
    let t = at();
    let view = view as usize;
    let tex = unsafe { get::<usize>(view + 8) };
    let slot = unsafe { get::<u64>(view + 0x18) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let format = u32::from(tb(0x3F));
    let levels = u32::from(tb(0x42));
    let mut first = first as u32;
    if first == 15 {
        first = levels.wrapping_sub(1);
    }
    let mut srv = Block::<40>::new();
    srv.u32(0, format);
    let mode = mode as u32;
    srv.u32(8, if mode == 2 { 0x1688 } else { (mode & 0xFFFF_EFFF) ^ 0x1924 });
    let (array, dim, flags12, flags13) = unsafe { (get::<u16>(tex + 0x3C), tb(0x3E), tb(0x44), get::<i8>(tex + 0x45)) };
    let mut shifted = false;
    if (dim < 2 && array >= 2) || (dim == 2 && array >= 7) || flags13 < 0 {
        srv.u32(4, 5);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        srv.u32(0x1C, if dim == 3 { 1 } else { u32::from(array) });
        srv.u32(0x20, u32::from(format == 0x16));
        srv.u32(0x24, 0);
    } else if dim == 2 {
        srv.u32(4, 9);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        let handle = unsafe { get::<usize>(tex + 0x20) == 0 && layer::is_handle(get::<u64>(tex + 0x18)) };
        shifted = flags12 & 0x10 == 0 && !t.tracked(tex) && first != levels.wrapping_sub(1) && !handle;
    } else if dim == 3 && array >= 2 {
        srv.u32(4, 8);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
    } else {
        srv.u32(4, 4);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, u32::from(format == 0x16));
        srv.u32(0x1C, 0);
    }
    if !shifted && t.tracked(tex) {
        return unsafe { t.call3(t.m.calls.create_srv, get::<u64>(tex + 0x20), srv.at() as u64, slot) };
    }
    if shifted {
        srv.u32(0x10, 0);
    }
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    if shifted {
        let shift = first & 0x3F;
        resource.u64(0x10, resource.get64(0x10) >> shift);
        resource.u32(0x18, resource.get32(0x18) >> (first & 0x1F));
        resource.u16(0x1E, resource.get_u16(0x1E).wrapping_sub(first as u16));
    }
    placed_view(t, tex, &resource, &words, slot)
}

static NO_IMAGE: AtomicU64 = AtomicU64::new(0);

fn tls_ready(t: &At) {
    let array: usize;
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    unsafe {
        let block = get::<usize>(array + 8 * get::<u32>(t.g(t.m.globals.tls_index)) as usize);
        if get::<u8>(block + 8) == 0 {
            t.call0(t.m.calls.tls_init);
        }
    }
}

extern "system" fn readback_once() -> u64 {
    let t = at();
    let g = &t.m.globals;
    unsafe {
        if get::<u8>(t.g(g.readback_done)) != 0 {
            return 0;
        }
        let dictionary = u64::from(get::<u32>(t.g(g.readback_dict)));
        if t.call1(t.m.calls.dict_ready, dictionary) as u8 == 0 {
            return 0;
        }
        let texture = t.call2(t.m.calls.texture_by_hash, dictionary, g.readback_hash);
        put::<u64>(t.g(g.readback_texture), texture);
        if texture == 0 {
            return 0;
        }
        let handle = memory(texture);
        if !layer::is_handle(handle) {
            warn(Warn::Reader, || format!("the CPU reader's texture's memory is no handle ({handle:#x})"));
            return 0;
        }
        if !CPU_READ.lock().unwrap_or_else(|e| e.into_inner()).contains(&handle) {
            warn(Warn::Reader, || format!("the CPU reader's texture's handle {handle:#x} was not handed out for it"));
        }
        let Some(image) = layer::cpu_image(handle) else {
            if NO_IMAGE.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::debug!("mips: the CPU reader's texture has no plain image yet; it is asked again at the next call");
            }
            return 0;
        };
        let item = t.call1(t.m.calls.readback_item, texture) as usize;
        put::<u64>(t.g(g.readback_item), item as u64);
        if item == 0 {
            return 0;
        }
        tls_ready(t);
        let (width, height) = (u32::from(get::<u16>(item + 8)), u32::from(get::<u16>(item + 0xA)));
        let depth = if get::<u8>(item + 0xE) == 3 { u32::from(get::<u16>(item + 0xC)).max(1) } else { 1 };
        let format = get::<u8>(item + 0xF);
        let blocks =
            format.wrapping_sub(70) < 15 || format.wrapping_sub(94) < 6 || format.wrapping_sub(121) < 4;
        let layout: Option<(u32, u32, u64, u64)> = if blocks {
            let block = (2 * t.call1(t.m.calls.bits_per_element, u64::from(format)) as u32) & 0x1FFF_FFFE;
            let (wide, high) = (((width + 3) & !3) >> 2, ((height + 3) & !3) >> 2);
            let row = block.wrapping_mul(wide);
            Some((row, high, u64::from(row), u64::from(row) * u64::from(high)))
        } else {
            let object = get::<usize>(item + 0x38);
            if object != 0 && get::<usize>(get::<usize>(object) + 24) == t.f(t.m.calls.linear_offset) {
                let row = get::<u32>(object + 48).wrapping_mul(width);
                Some((row, height, u64::from(get::<u32>(object + 32)), u64::from(get::<u32>(object + 36))))
            } else {
                None
            }
        };
        let fits = image.width == width && image.height == height && image.depth == depth;
        let Some((row, rows, pitch, slice)) = layout.filter(|_| fits) else {
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's image ({}x{}x{}) does not fit its item ({width}x{height}x{depth}, format {format}), \
                     or the item's layout is not the title's plain one: its table is left empty",
                    image.width, image.height, image.depth
                )
            });
            finish_readback(t, item);
            return 0;
        };
        if image.row_bytes != row || image.rows != rows || pitch < u64::from(row) {
            warn(Warn::ReaderImage, || {
                format!(
                    "the CPU reader's image has rows of {} bytes, {} a slice; its item reads {row}, {rows} at a pitch of {pitch}",
                    image.row_bytes, image.rows
                )
            });
        }
        let copy = u64::from(image.row_bytes.min(row));
        let length = slice * u64::from(depth - 1) + pitch * u64::from(rows.max(1) - 1) + u64::from(row);
        let mut plain = vec![0u8; length as usize];
        for z in 0..u64::from(depth) {
            for y in 0..u64::from(rows.min(image.rows)) {
                let from = ((z * u64::from(image.rows) + y) * u64::from(image.row_bytes)) as usize;
                let to = (slice * z + pitch * y) as usize;
                if let Some(bytes) = image.bytes.get(from..from + copy as usize) {
                    plain[to..to + copy as usize].copy_from_slice(bytes);
                }
            }
        }
        put::<u64>(item + 0x18, plain.as_ptr() as u64);
        put::<u8>(item + 0x4A, 1);
        put::<u8>(get::<usize>(crate::hooks::title_tls_block() + 0x12A8) + 0x121A4, 1);
        let texel: extern "system" fn(usize, usize, u64, u64, u64, u64, u64, u64, u64) -> u64 =
            std::mem::transmute(get::<usize>(get::<usize>(item)));
        let table = t.g(g.readback_table);
        let mut out = Block::<16>::new();
        let mut row_start = 0i32;
        for x in 0..width {
            for y in 0..height {
                texel(item, out.at_mut(), u64::from(x), u64::from(y), 0, 0, 0, 2, 0);
                let index = row_start.wrapping_add(y as i32) as i64;
                put::<[u8; 16]>((table as i64 + 16 * index) as usize, out.0);
            }
            row_start = row_start.wrapping_add(height as i32);
        }
        drop(plain);
        finish_readback(t, item);
        tracing::debug!(
            "mips: the CPU reader's texture read ({width}x{height}) after {} calls with no image",
            NO_IMAGE.load(Ordering::Relaxed)
        );
    }
    0
}

fn finish_readback(t: &At, item: usize) {
    let g = &t.m.globals;
    tls_ready(t);
    unsafe {
        t.call1(t.m.calls.item_free_dest, item as u64);
        t.call1(t.m.calls.item_free, item as u64);
        put::<u64>(t.g(g.readback_item), 0);
        put::<u8>(t.g(g.readback_done), 1);
    }
}

extern "system" fn init_loaded(texture: u64, map: u64) -> u64 {
    let t = at();
    let c = &t.m.calls;
    let tex = texture as usize;
    unsafe {
        t.call2(c.place_base, texture, map);
        put::<usize>(tex, t.g(t.m.globals.loaded_vtable));
        let bind = get::<u16>(tex + 0xE);
        if t.call1(c.needs_state_track, u64::from(bind)) as u8 != 0 {
            let slices = if get::<u8>(tex + 0x3E) != 3 { u32::from(get::<u16>(tex + 0x3C)) } else { 1 };
            t.call4(c.alloc_state_track, texture, u64::from(get::<u8>(tex + 0x42)), u64::from(slices), u64::from(bind));
        }
        let size = (u32::from(get::<u16>(tex + 0xC)) & 0xFFF).wrapping_mul(get::<u32>(tex + 8));
        let plain = || t.call1(c.plain_size, (tex + 0x38) as u64) as u32;
        if size < plain() {
            let mut levels = get::<u8>(tex + 0x42).wrapping_sub(1);
            loop {
                put::<u8>(tex + 0x42, levels);
                if levels < 2 {
                    break;
                }
                let bytes = plain();
                levels = levels.wrapping_sub(1);
                if size >= bytes {
                    break;
                }
            }
        }
        let memory = get::<u64>(tex + 0x18);
        let handle = if memory == 0 || layer::is_handle(memory) {
            warn(Warn::LoadedMemory, || {
                format!("loaded texture {tex:#x} placed with memory {memory:#x}: no handle is handed out for it")
            });
            None
        } else {
            let mut desc = Block::<56>::new();
            t.d3d_desc(&mut desc, tex + 0x38, bind);
            let (rows, words) = row_dimensions(get::<u16>(tex + 0x38));
            Some(layer::hand_out_loaded(&layer::Loaded {
                texture: tex,
                desc: std::array::from_fn(|i| desc.get32(4 * i)),
                memory: memory as usize,
                size: u64::from(size),
                row_prefix_len: (rows * words * 4) as usize,
            }))
        };
        let mut placement = Block::<48>::new();
        placement.u64(0x10, handle.unwrap_or(memory));
        placement.u64(0x18, u64::from(size));
        let created = t.call4(c.create_resource, texture, placement.at() as u64, 0, 0) as u8 != 0;
        if let Some(handle) = handle {
            layer::field_names(handle, get::<u64>(tex + 0x18) == handle);
        }
        if !created {
            unreached(0x1_4032_522D, "tex_create_d3d_resource failed for a loaded texture");
        }
        t.call1(c.view_init, get::<u64>(tex + 0x28));
        let srv = get::<usize>(tex + 0x28);
        let (array, flags13) = (get::<u16>(tex + 0x3C), get::<i8>(tex + 0x45));
        let (dimension, kind) = match get::<u8>(tex + 0x3E) {
            0 => (0u8, if array <= 1 && flags13 >= 0 { 0x20u8 } else { 0x30 }),
            1 if get::<u8>(tex + 0x41) != 0 => (1, if array <= 1 && flags13 >= 0 { 0x50 } else { 0x70 }),
            1 => (1, if array <= 1 && flags13 >= 0 { 0x40 } else { 0x60 }),
            2 => (2, if array <= 6 && flags13 >= 0 { 0x80 } else { 0x90 }),
            3 => (3, 0xA0),
            _ => (4, 0x10),
        };
        put::<usize>(srv + 8, tex);
        put::<u8>(srv + 0x10, kind | dimension);
        put::<u32>(srv + 0x12, u32::MAX);
        put::<u16>(srv + 0x16, u16::MAX);
        let mut params = Block::<32>::new();
        params.copy16(4, t.g(t.m.globals.view_params_all));
        params.u64(0x14, 0);
        params.u32(0, u32::from(get::<u16>(tex + 0x4C)));
        let mut packed = Block::<16>::new();
        t.call3(c.view_params_clamp, texture, packed.at_mut() as u64, params.at_mut() as u64);
        if write_view(srv as u64, texture, params.at() as u64) as u8 == 0 {
            unreached(0x1_4032_5233, "desc_write_texture_srv failed for a loaded texture");
        }
    }
    texture
}

extern "system" fn release(texture: u64) -> u64 {
    let t = at();
    let c = &t.m.calls;
    let tex = texture as usize;
    unsafe {
        let memory = get::<u64>(tex + 0x18);
        if get::<u8>(tex + 0x44) & 0x40 != 0 && memory != 0 {
            unreached(0x1_44FB_0508, "tex_release of a texture with description flag 0x40 and memory");
        }
        let mut parts = Block::<32>::new();
        parts.u64(0, get::<u64>(tex + 0x20));
        let mut flags = get::<u16>(tex + 0x10);
        let address = if flags & 4 != 0 {
            let address = gpu_address(texture);
            flags = get::<u16>(tex + 0x10);
            address
        } else {
            0
        };
        parts.u64(8, address);
        parts.u32(0x10, get::<u32>(tex + 0x14));
        parts.0[0x14] = (flags & 3) as u8;
        parts.0[0x15] = ((flags >> 6) & 1) as u8;
        if get::<u8>(tex + 0xE) & 0x40 != 0 {
            let private = flags & 4 != 0 || {
                let mut node = get::<u64>(tex + 0x30);
                let mut private = true;
                while node != 0 {
                    let word = get::<u64>(node as usize);
                    if word & 7 == 2 {
                        private = get::<u8>(node as usize + 0x11) == 0xFF;
                        break;
                    }
                    node = word & !7;
                }
                private
            };
            if private && get::<u8>(tex + 0x45) & 4 != 0 {
                let at = t.call2(c.cpu_address_of, memory, get::<u64>(tex + 0x20));
                let free: extern "system" fn(u64, u64, u32) -> i32 =
                    std::mem::transmute(get::<usize>(t.g(t.m.globals.virtual_free)));
                free(at, 0, 0x8000);
            }
        }
        t.call1(c.release_parts, parts.at() as u64);
        put::<u64>(tex + 0x20, 0);
        if layer::is_loaded(memory) {
            layer::field_names(memory, false);
            RAMP_IMAGES.write().unwrap_or_else(|e| e.into_inner()).remove(&memory);
            ROWS_MEMORY.write().unwrap_or_else(|e| e.into_inner()).remove(&memory);
        }
    }
    0
}

fn loaded_handle(texture: usize) -> Option<u64> {
    if texture == 0 {
        return None;
    }
    let address = texture_address(texture);
    layer::is_loaded(address).then_some(address)
}

fn block_format(format: u8) -> bool {
    format.wrapping_sub(70) < 15 || format.wrapping_sub(94) < 6 || format.wrapping_sub(121) < 4
}

#[derive(Clone, Copy)]
struct Measures {
    row: u32,
    slice: u32,
    rows: u32,
    depth: u32,
}

unsafe fn lay_out(image: &layer::CpuImage, m: Measures, to: *mut u8, len: usize, what: &str) {
    let slice = image.row_bytes as usize * image.rows as usize;
    let slices = if slice != 0 { image.bytes.len() / slice } else { 0 };
    if image.row_bytes != m.row || image.rows != m.rows || slices < m.depth as usize {
        warn(Warn::LoadedImage, || {
            format!(
                "{what}: the level's image has rows of {} bytes, {} a slice, {slices} slices; its layout {} bytes, {} \
                 rows, {} slices",
                image.row_bytes, image.rows, m.row, m.rows, m.depth
            )
        });
    }
    let copy = image.row_bytes.min(m.row) as usize;
    for z in 0..(m.depth as usize).min(slices) {
        for y in 0..m.rows.min(image.rows) as usize {
            let from = z * slice + y * image.row_bytes as usize;
            let at = z * m.slice as usize + y * m.row as usize;
            if at + copy <= len
                && let Some(bytes) = image.bytes.get(from..from + copy)
            {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.add(at), copy) };
            }
        }
    }
}

#[allow(dead_code)]
#[repr(C)]
pub struct PlainLayout {
    vtable: &'static LayoutVtable,
    computer: u64,
    tiled_row: u32,
    level: u32,
    subresource: u32,
    slice_index: u32,
    row: u32,
    slice: u32,
    rows: u32,
    depth: u32,
    bytes_per_element: u32,
    pad: u32,
    size: u64,
    slice_size: u64,
    element: u32,
}

const _: () = assert!(std::mem::offset_of!(PlainLayout, row) == 32);
const _: () = assert!(std::mem::offset_of!(PlainLayout, bytes_per_element) == 48);
const _: () = assert!(std::mem::offset_of!(PlainLayout, slice_size) == 64);
const _: () = assert!(std::mem::offset_of!(PlainLayout, element) == 72);

impl PlainLayout {
    fn measures(&self) -> Measures {
        Measures { row: self.row, slice: self.slice, rows: self.rows, depth: self.depth }
    }
}

#[allow(dead_code)]
#[repr(C)]
struct LayoutVtable {
    destroy: extern "system" fn(*mut PlainLayout, u32) -> *mut PlainLayout,
    bytes_per_element: extern "system" fn(*const PlainLayout) -> u32,
    texel_offset: extern "system" fn(*const PlainLayout, u32, u32, u32, u32) -> u64,
    linear_offset: extern "system" fn(*const PlainLayout, u32, u32, u32) -> u32,
    tile_copy: extern "system" fn(*const PlainLayout, *mut u8, *const u8) -> u8,
    detile_copy: extern "system" fn(*const PlainLayout, *mut u8, *const u8) -> u8,
    slice_size: extern "system" fn(*const PlainLayout) -> u64,
    plain_size: extern "system" fn(*const PlainLayout) -> u32,
}

static LAYOUT_VTABLE: LayoutVtable = LayoutVtable {
    destroy: layout_destroy,
    bytes_per_element: layout_bytes_per_element,
    texel_offset: layout_texel_offset,
    linear_offset: layout_linear_offset,
    tile_copy: layout_copy,
    detile_copy: layout_copy,
    slice_size: layout_slice_size,
    plain_size: layout_plain_size,
};

extern "system" fn layout_destroy(layout: *mut PlainLayout, _delete: u32) -> *mut PlainLayout {
    layout
}

extern "system" fn layout_bytes_per_element(layout: *const PlainLayout) -> u32 {
    unsafe { (*layout).bytes_per_element }
}

extern "system" fn layout_texel_offset(layout: *const PlainLayout, x: u32, y: u32, z: u32, _sample: u32) -> u64 {
    let l = unsafe { &*layout };
    let z = if l.slice_index != 0 { l.slice_index } else { z };
    u64::from(x) * u64::from(l.element) + u64::from(y) * u64::from(l.row) + u64::from(z) * u64::from(l.slice)
}

extern "system" fn layout_linear_offset(layout: *const PlainLayout, x: u32, y: u32, z: u32) -> u32 {
    let l = unsafe { &*layout };
    l.bytes_per_element.wrapping_mul(x).wrapping_add(l.row.wrapping_mul(y)).wrapping_add(l.slice.wrapping_mul(z))
}

extern "system" fn layout_copy(layout: *const PlainLayout, to: *mut u8, from: *const u8) -> u8 {
    unsafe {
        let bytes = (*layout).slice as usize * (*layout).depth as usize;
        if to as *const u8 != from && bytes != 0 {
            std::ptr::copy_nonoverlapping(from, to, bytes);
        }
    }
    1
}

extern "system" fn layout_slice_size(layout: *const PlainLayout) -> u64 {
    unsafe { (*layout).slice_size }
}

extern "system" fn layout_plain_size(layout: *const PlainLayout) -> u32 {
    unsafe { (*layout).slice.wrapping_mul((*layout).depth) }
}

pub unsafe fn plain_layout(block: usize) -> usize {
    let t = at();
    let c = &t.m.calls;
    let layout = unsafe {
        let format = get::<u8>(block + 7);
        let level = get::<u32>(block + 16);
        let slice_index = get::<u32>(block + 20);
        let shift = if block_format(format) { 2 } else { 0 };
        let bits = t.call1(t.m.calls.bits_per_element, u64::from(format)) as u32;
        let (format, level64) = (u64::from(format), u64::from(level));
        let row = (t.call3(c.row_pitch, u64::from(get::<u16>(block)), format, level64) as u32) << shift;
        let slice = t.call2(c.slice_pitch, block as u64, level64) as u32;
        let rows = (t.call3(c.level_extent, u64::from(get::<u16>(block + 2)), format, level64) as u32) >> shift;
        let depth = t.call3(c.level_depth, u64::from(get::<u16>(block + 4)), u64::from(get::<u8>(block + 6)), level64) as u32;
        PlainLayout {
            vtable: &LAYOUT_VTABLE,
            computer: 0,
            tiled_row: row,
            level,
            subresource: level.wrapping_add(slice_index.wrapping_mul(u32::from(get::<u8>(block + 0xA)))),
            slice_index: 0,
            row,
            slice,
            rows,
            depth,
            bytes_per_element: bits >> 3,
            pad: 0,
            size: u64::from(slice) * u64::from(depth),
            slice_size: u64::from(slice),
            element: if shift != 0 { (2 * bits) & 0x1FFF_FFFE } else { bits >> 3 },
        }
    };
    Box::leak(Box::new(layout)) as *mut PlainLayout as usize
}

static VIEW_IMAGES: Mutex<Vec<Box<[u8]>>> = Mutex::new(Vec::new());

fn fill(index: usize) {
    use leila_game::mips::{ViewLayout, ViewTexture};
    let t = at();
    let f = &t.m.fills[index];
    let view = t.g(f.view);
    let function = 0x1_4000_0000 + f.function.rva as u64;
    unsafe {
        if get::<u64>(view + 8) != 0 {
            return;
        }
        let (texture, swizzle_of) = match f.texture {
            ViewTexture::Global(at) => {
                let texture = get::<usize>(t.g(at));
                if texture == 0 {
                    return;
                }
                (texture, texture)
            }
            ViewTexture::Getter { call, thrice: true } => {
                if t.call0(call) == 0 {
                    return;
                }
                let texture = t.call0(call) as usize;
                let other = t.call0(call) as usize;
                if texture == 0 {
                    return;
                }
                (texture, other)
            }
            ViewTexture::Getter { call, thrice: false } => {
                let texture = t.call0(call) as usize;
                if texture == 0 {
                    return;
                }
                (texture, texture)
            }
        };
        let swizzled = usize::from(get::<u8>(swizzle_of + 0x40) == 9);
        let (width, height) = (get::<u16>(texture + 0x38), get::<u16>(texture + 0x3A));
        let (entry, high) = match f.layout {
            ViewLayout::Fixed(entry) => (entry, height),
            ViewLayout::ByHeight { height: h, at, otherwise } => {
                if height == h { (at, h) } else { (otherwise, height) }
            }
        };
        let title_layout = get::<usize>(t.g(t.m.globals.view_layouts) + 8 * (entry + 10 * swizzled));
        let size = u64::from(high) << 32 | u64::from(width);
        let (layout, texels) = match loaded_handle(texture) {
            Some(handle) => loaded_view(texture, handle, title_layout, function),
            None => (title_layout, t.call2(t.m.calls.cpu_address_of, get(texture + 0x18), get(texture + 0x20))),
        };
        put::<usize>(view + 24, layout);
        put::<u64>(view + 16, size);
        put::<u64>(view + 8, texels);
    }
}

unsafe fn loaded_view(texture: usize, handle: u64, title_layout: usize, function: u64) -> (usize, u64) {
    unsafe {
        let level = if title_layout != 0 {
            get::<u32>(title_layout + 20)
        } else {
            warn(Warn::ViewLayout, || format!("the view filled at {function:#x} has no layout of the title's: level 0 is read"));
            0
        };
        let mut block = Block::<32>::new();
        block.0[..14].copy_from_slice(&get::<[u8; 14]>(texture + 0x38));
        block.0[14] = (get::<u16>(texture + 0x10) & 3) as u8;
        block.u32(16, level);
        block.u32(24, u32::from(get::<u16>(texture + 0xE)));
        let layout = plain_layout(block.at());
        let l = &*(layout as *const PlainLayout);
        let (title_row, title_rows) =
            if title_layout != 0 { (get::<u32>(title_layout + 32), get::<u32>(title_layout + 40)) } else { (l.row, l.rows) };
        if (title_row, title_rows) != (l.row, l.rows) {
            let (row, rows) = (l.row, l.rows);
            warn(Warn::ViewLayout, || {
                format!(
                    "the view filled at {function:#x}: the title's layout is for rows of {title_row} bytes, {title_rows} \
                     rows; its texture's level {level} has {row}, {rows}"
                )
            });
        }
        let Some(image) = layer::level_image(handle, level) else {
            unreached(function, "a CPU sampler view's texture has no plain image (the layer's premise line says why)");
        };
        let mut plain = vec![0u8; l.size as usize].into_boxed_slice();
        lay_out(&image, l.measures(), plain.as_mut_ptr(), plain.len(), "a CPU sampler view");
        let texels = plain.as_ptr() as u64;
        VIEW_IMAGES.lock().unwrap_or_else(|e| e.into_inner()).push(plain);
        (layout, texels)
    }
}

static RAMP_IMAGES: LazyLock<std::sync::RwLock<HashMap<u64, Box<[u8]>>>> = LazyLock::new(Default::default);

const RAMP_FORMAT: u64 = 0x1C;

extern "system" fn ramp_address(memory: u64, resource: u64) -> u64 {
    let t = at();
    let handle = if resource != 0 {
        unsafe {
            let address: extern "system" fn(u64) -> u64 = std::mem::transmute(get::<usize>(get::<usize>(resource as usize) + 0x58));
            address(resource)
        }
    } else {
        memory
    };
    if !layer::is_loaded(handle) {
        warn(Warn::RampTexture, || {
            format!("the colour ramp's texture (memory {memory:#x}, resource {resource:#x}) has no loaded handle: read at its memory through a plain layout")
        });
        return unsafe { t.call2(t.m.calls.cpu_address_of, memory, resource) };
    }
    if let Some(image) = RAMP_IMAGES.read().unwrap_or_else(|e| e.into_inner()).get(&handle) {
        return image.as_ptr() as u64;
    }
    let Some(image) = layer::level_image(handle, 0) else {
        warn(Warn::RampTexture, || format!("the colour ramp's texture at handle {handle:#x} has no plain image: not sampled"));
        return 0;
    };
    let row = unsafe { t.call3(t.m.calls.row_pitch, u64::from(image.width), RAMP_FORMAT, 0) as u32 };
    let m = Measures { row, slice: row.wrapping_mul(image.rows), rows: image.rows, depth: 1 };
    let mut plain = vec![0u8; m.slice as usize].into_boxed_slice();
    unsafe { lay_out(&image, m, plain.as_mut_ptr(), plain.len(), "the colour ramp") };
    let mut images = RAMP_IMAGES.write().unwrap_or_else(|e| e.into_inner());
    images.entry(handle).or_insert(plain).as_ptr() as u64
}

extern "system" fn ramp_layout(block: u64) -> u64 {
    unsafe { plain_layout(block as usize) as u64 }
}

static ROWS_MEMORY: LazyLock<std::sync::RwLock<HashMap<u64, std::sync::Arc<[u8]>>>> = LazyLock::new(Default::default);

const ROW_END: u32 = 0xFFFF_BBFF;

fn row_dimensions(width: u16) -> (u32, u32) {
    let shift = 8 - (width & 7);
    (u32::from(width) >> shift, 1 << shift)
}

extern "system" fn rows_from_memory(object: u64) {
    let t = at();
    let c = &t.m.calls;
    let o = object as usize;
    unsafe {
        let archetype = get::<u64>(o + 8);
        if archetype == 0 {
            return;
        }
        let drawable = t.call1(c.archetype_drawable, archetype) as usize;
        if drawable == 0 {
            return;
        }
        let mut list = (get::<u64>(get::<usize>(drawable + 0x10) + 0x30) & !7) as usize;
        let had = get::<u32>(o + 0x24) as usize;
        let rows_at = get::<usize>(o + 0x28);
        for e in (0..had).map(|i| rows_at + 16 * i) {
            put::<u32>(e + 4, 0);
            let values = get::<u64>(e + 8);
            if values != 0 {
                t.call1(c.free, values);
            }
            put::<u32>(e, 0);
            put::<u64>(e + 8, 0);
        }
        put::<u32>(o + 0x24, 0);
        if list == 0 {
            return;
        }
        let default = get::<u64>(t.g(t.m.globals.default_view));
        let (tex, rows, row_len) = loop {
            let tex = get::<usize>(list);
            if tex == 0 {
                return;
            }
            list += 8;
            if get::<u64>(tex + 0x28) != default && get::<u64>(tex + 0x18) != 0 {
                let (rows, words) = row_dimensions(get::<u16>(tex + 0x38));
                if rows != 0 {
                    break (tex, rows, words);
                }
            }
        };
        if get::<u32>(o + 0x20) < rows {
            let room = t.call2(c.alloc_aligned, 8, u64::from(rows << 4));
            if get::<u32>(o + 0x24) != 0 {
                unreached(0x1_4404_DA28, "the object has rows after they were cleared");
            }
            let old = get::<u64>(o + 0x28);
            if old != 0 {
                t.call1(c.free, old);
            }
            put::<u64>(o + 0x28, room);
            put::<u32>(o + 0x20, rows);
        }
        let rows_at = get::<usize>(o + 0x28);
        if rows_at == 0 {
            unreached(0x1_4404_D8FF, "no memory for the object's rows");
        }
        std::ptr::write_bytes(rows_at as *mut u8, 0, 16 * rows as usize);
        put::<u32>(o + 0x24, rows);
        let memory = get::<u64>(tex + 0x18);
        let placed = if layer::is_loaded(memory) {
            Some(rows_memory(memory, 4 * rows as usize * row_len as usize))
        } else if layer::is_handle(memory) {
            unreached(0x1_4404_D956, "the rows' texture is a mip texture, whose memory is a handle")
        } else {
            None
        };
        let mut values = Vec::with_capacity(row_len as usize);
        for row in 0..rows {
            let at = (u64::from((0x100u32 >> (get::<u8>(tex + 0x38) & 7)).wrapping_mul(row)) << 2) as usize;
            values.clear();
            for i in 0..row_len as usize {
                let value = match &placed {
                    Some(bytes) => match bytes.get(at + 4 * i..at + 4 * i + 4) {
                        Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                        None => unreached(0x1_4404_D956, "a row read past the end of its loaded texture's memory"),
                    },
                    None => get::<u32>(get::<usize>(tex + 0x18) + at + 4 * i),
                };
                if value == ROW_END {
                    break;
                }
                values.push(value);
            }
            let count = values.len() as u32;
            let kept = if count == 0 {
                0
            } else {
                let kept = t.call2(c.alloc_aligned, 4, u64::from(count) << 2);
                if kept == 0 {
                    unreached(0x1_4404_DA0A, "no memory for a row's values");
                }
                std::ptr::copy_nonoverlapping(values.as_ptr(), kept as *mut u32, count as usize);
                kept
            };
            let e = get::<usize>(o + 0x28) + 16 * row as usize;
            put::<u32>(e + 4, 0);
            let old = get::<u64>(e + 8);
            if old != 0 {
                t.call1(c.free, old);
            }
            put::<u32>(e, count);
            put::<u32>(e + 4, count);
            put::<u64>(e + 8, kept);
        }
    }
}

fn rows_memory(handle: u64, len: usize) -> std::sync::Arc<[u8]> {
    if let Some(bytes) = layer::placed_row_prefix(handle, len) {
        return bytes;
    }
    if let Some(bytes) = ROWS_MEMORY.read().unwrap_or_else(|e| e.into_inner()).get(&handle)
        && bytes.len() >= len
    {
        return bytes.clone();
    }
    let Some(bytes) = layer::memory_start(handle, len) else {
        unreached(0x1_4404_D956, "the rows' loaded texture has no memory the layer can rebuild")
    };
    let bytes: std::sync::Arc<[u8]> = bytes.into();
    ROWS_MEMORY.write().unwrap_or_else(|e| e.into_inner()).insert(handle, bytes.clone());
    bytes
}

extern "system" fn fill0() -> u64 {
    fill(0);
    0
}
extern "system" fn fill1() -> u64 {
    fill(1);
    0
}
extern "system" fn fill2() -> u64 {
    fill(2);
    0
}
extern "system" fn fill3() -> u64 {
    fill(3);
    0
}
extern "system" fn fill4() -> u64 {
    fill(4);
    0
}
extern "system" fn fill5() -> u64 {
    fill(5);
    0
}
extern "system" fn fill6() -> u64 {
    fill(6);
    0
}
extern "system" fn fill7() -> u64 {
    fill(7);
    0
}

const FILLS: [(&str, extern "system" fn() -> u64); 8] = [
    ("tex_cpu_view_fill_rgba8_256x128_q", fill0),
    ("tex_cpu_view_fill_heightmap_bc7_q", fill1),
    ("tex_cpu_view_fill_watersystemheightmap_q", fill2),
    ("tex_cpu_view_fill_efc05bbf_q", fill3),
    ("tex_cpu_view_fill_9eaefcc6_q", fill4),
    ("tex_cpu_view_fill_98d5b7cd_q", fill5),
    ("tex_cpu_view_fill_f8abfe2d_q", fill6),
    ("tex_cpu_view_fill_230beef4_q", fill7),
];

fn readback_item(t: &At, texture: u64, level: u32, copy_out: bool) -> usize {
    unsafe { t.call3(t.m.calls.readback_sync_level, texture, u64::from(level), u64::from(copy_out)) as usize }
}

unsafe fn give_image(t: &At, item: usize, handle: u64, site: u64) {
    let c = &t.m.calls;
    unsafe {
        if get::<u64>(item + 0x50) != 0 {
            warn(Warn::LoadedCopy, || {
                format!("readback item {item:#x} of loaded handle {handle:#x} has a GPU copy destination")
            });
        }
        let layout = get::<usize>(item + 0x38);
        if layout == 0 || get::<usize>(layout) != t.g(t.m.globals.layout_vtable) {
            unreached(site, "a loaded texture's readback item has no layout object of the title's");
        }
        let plain_size: extern "system" fn(usize) -> u32 = std::mem::transmute(get::<usize>(get::<usize>(layout) + 56));
        let size = plain_size(layout);
        put::<u32>(item + 0x24, size);
        let to = t.call1(c.new16, u64::from(size)) as usize;
        if to == 0 {
            unreached(site, "xmem_new16 gave no memory for a readback item's image");
        }
        let level = get::<u32>(item + 0x40);
        let Some(image) = layer::level_image(handle, level) else {
            unreached(site, "a wind readback's texture has no plain image (the layer's premise line says why)");
        };
        let measures = Measures {
            row: get::<u32>(layout + 32),
            slice: get::<u32>(layout + 36),
            rows: get::<u32>(layout + 40),
            depth: get::<u32>(layout + 44),
        };
        lay_out(&image, measures, to as *mut u8, size as usize, "a wind readback item");
        t.call1(c.item_free_source, item as u64);
        put::<u64>(item + 0x18, to as u64);
        let mut bytes = get::<u32>(item + 0x24);
        if bytes == 0 {
            bytes = t.call1(c.plain_size, (item + 8) as u64) as u32;
        }
        put::<u32>(item + 0x24, bytes);
        put::<u8>(item + 0x4A, 1);
        put::<u8>(item + 0x49, 1);
    }
}

extern "system" fn bc_level0(texture: u64) -> u64 {
    let t = at();
    let tex = texture as usize;
    unsafe {
        let cache = t.call1(t.m.calls.new16, 0x4508) as usize;
        let handle = loaded_handle(tex);
        let item = readback_item(t, texture, 0, handle.is_none());
        if let Some(handle) = handle
            && item != 0
        {
            give_image(t, item, handle, 0x1_456E_19AE);
        }
        put::<u64>(cache, item as u64);
        if !block_format(get::<u8>(tex + 0x3F)) {
            unreached(0x1_456E_1A3C, "the wind's level 0 readback of a texture of no block format");
        }
        std::ptr::write_bytes((cache + 0x4008) as *mut u8, 0xFF, 0x400);
        std::ptr::write_bytes((cache + 0x4408) as *mut u8, 0, 0x100);
        cache as u64
    }
}

extern "system" fn wind_levels(entry: u64) -> u64 {
    let t = at();
    let c = &t.m.calls;
    let e = entry as usize;
    unsafe {
        let texture = get::<u64>(e + 0xD0);
        if texture == 0 || get::<u32>(e + 0xDC) != 0 {
            return texture;
        }
        let mut levels = 1u32;
        if get::<u8>(e + 0xB9) == 1 {
            levels = u32::from(get::<u8>(texture as usize + 0x42));
            if levels == 0 {
                put::<u32>(e + 0xDC, 0);
                return texture;
            }
        }
        let count = if get::<u32>(e + 0xD8) >= levels {
            0
        } else {
            t.call2(c.array_reserve, (e + 0xD8) as u64, u64::from(levels));
            get::<u32>(e + 0xDC)
        };
        if count != levels {
            let items = get::<usize>(e + 0xE0);
            std::ptr::write_bytes((items + 8 * count as usize) as *mut u8, 0, 8 * levels.wrapping_sub(count) as usize);
        }
        put::<u32>(e + 0xDC, levels);
        let handle = loaded_handle(texture as usize);
        for level in 0..levels {
            let cache = t.call1(c.new16, 0x1010) as usize;
            if cache != 0 {
                let item = readback_item(t, get::<u64>(e + 0xD0), level, false);
                if let Some(handle) = handle
                    && item != 0
                {
                    give_image(t, item, handle, 0x1_4097_83AA);
                }
                for i in (0..0x1000).step_by(16) {
                    put::<u32>(cache + i, u32::MAX);
                    put::<u16>(cache + i + 12, 0);
                    put::<u64>(cache + i + 4, 0xDEAD_BEEF_DEAD_BEEF);
                }
                put::<u64>(cache + 0x1008, item as u64);
                put::<u32>(cache + 0x1000, 0x100);
            }
            put::<usize>(get::<usize>(e + 0xE0) + 8 * level as usize, cache);
        }
        get::<u64>(e + 0xE0)
    }
}

pub fn install(blake3_hex: &str, base: usize) -> Result<(), String> {
    let Some(m) = leila_game::mips::mips(blake3_hex) else {
        return Err("no table of mip streaming's functions for this build (mips): the layer serves mip levels only \
                    under handles, through their replacements"
            .into());
    };
    let mut replacements: Vec<(&str, &Function, usize)> = vec![
        ("tex_mip_residency_update_q", &m.residency_update, residency_update as *const () as usize),
        ("tex_mip_release_levels_q", &m.release_levels, release_levels as *const () as usize),
        ("tex_mip_release_ready_q", &m.release_ready, release_ready as *const () as usize),
        ("tex_mip_drop_ready_q", &m.drop_ready, drop_ready as *const () as usize),
        ("tex_mip_swap_in_levels", &m.swap_in, swap_in as *const () as usize),
        ("tex_mip_slot_free_memory_q", &m.slot_free_memory, slot_free_memory as *const () as usize),
        ("tex_get_gpu_address", &m.gpu_address, gpu_address as *const () as usize),
        ("desc_write_texture_srv", &m.write_view, write_view as *const () as usize),
        ("desc_rewrite_texture_srv_mip_range", &m.rewrite_view, rewrite_view as *const () as usize),
        ("tex_hashed_texture_readback_once_q", &m.readback_once, readback_once as *const () as usize),
        ("tex_init_loaded_q", &m.init_loaded, init_loaded as *const () as usize),
        ("tex_release", &m.release, release as *const () as usize),
        ("tex_bc_readback_sync_level0_q", &m.bc_level0, bc_level0 as *const () as usize),
        ("tex_wind_entry_level_readbacks_create_q", &m.wind_levels, wind_levels as *const () as usize),
        ("tex_rows_u32_read_from_memory_q", &m.rows_from_memory, rows_from_memory as *const () as usize),
    ];
    for ((name, hook), f) in FILLS.iter().zip(&m.fills) {
        replacements.push((*name, &f.function, *hook as *const () as usize));
    }
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (mips): the layer serves mip levels only under \
             handles, through their replacements",
            f.rva
        ));
    }
    let sites = [
        ("tex_cpu_address_of_q", &m.ramp_address, ramp_address as *const () as usize),
        ("tex_xg_layout_create_q", &m.ramp_layout, ramp_layout as *const () as usize),
    ];
    if let Some((name, site, _)) =
        sites.iter().find(|(_, s, _)| unsafe { std::slice::from_raw_parts((base + s.rva) as *const u8, 5) } != s.bytes)
    {
        return Err(format!(
            "the colour ramp's call of {name} at title+{:#x} is not the code the table names (mips): the layer serves \
             mip levels only under handles, through their replacements",
            site.rva
        ));
    }
    let _ = AT.set(At { m, base });
    for (name, site, hook) in sites {
        match unsafe { leila_loader::call_site(base + site.rva, &site.bytes, hook) } {
            Ok(()) => tracing::debug!("hook: the colour ramp's call of {name} at title+{:#x} calls the layer (mips)", site.rva),
            Err(e) => panic!("the colour ramp's call of {name} at title+{:#x} not changed after it was compared: {e}", site.rva),
        }
    }
    for (name, f, hook) in replacements {
        match unsafe { leila_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (mips)", f.rva),
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; mip streaming \
                              would be half replaced", f.rva),
        }
    }
    Ok(())
}

#[cfg(test)]
mod row_tests {
    use super::*;

    #[test]
    fn loaded_rows_survive_placement_without_a_gpu_image() {
        let (rows, words) = row_dimensions(13);
        assert_eq!((rows, words), (1, 8));
        let len = (rows * words * 4) as usize;
        let mut placement: Vec<u8> = [0x12345678, ROW_END, 2, 3, 4, 5, 6, 7, 8].into_iter().flat_map(u32::to_le_bytes).collect();
        let expected = placement[..len].to_vec();
        let handle = layer::hand_out_loaded(&layer::Loaded {
            texture: 0,
            desc: [0; 14],
            memory: placement.as_ptr() as usize,
            size: placement.len() as u64,
            row_prefix_len: len,
        });
        layer::field_names(handle, true);
        placement.fill(0);
        assert!(layer::memory_start(handle, len).is_none());
        assert!(layer::placed_row_prefix(handle, len + 1).is_none());
        let recovered = rows_memory(handle, len);
        layer::field_names(handle, false);
        assert!(layer::placed_row_prefix(handle, len).is_none());
        assert_eq!(&*recovered, expected.as_slice());
    }

    #[test]
    fn stop_grace_defaults_off_and_is_capped() {
        assert_eq!(stop_grace_value(None), 0);
        assert_eq!(stop_grace_value(Some("")), 0);
        assert_eq!(stop_grace_value(Some("0")), 0);
        assert_eq!(stop_grace_value(Some("5")), 5);
        assert_eq!(stop_grace_value(Some(" 10 ")), 10);
        assert_eq!(stop_grace_value(Some("60")), 60);
        assert_eq!(stop_grace_value(Some("1000")), 60);
        assert_eq!(stop_grace_value(Some("-1")), 0);
        assert_eq!(stop_grace_value(Some("abc")), 0);
    }

    #[test]
    fn a_short_placement_supplies_only_its_original_words() {
        let bytes: Vec<u8> = [42, ROW_END].into_iter().flat_map(u32::to_le_bytes).collect();
        let handle = layer::hand_out_loaded(&layer::Loaded {
            texture: 0,
            desc: [0; 14],
            memory: bytes.as_ptr() as usize,
            size: bytes.len() as u64,
            row_prefix_len: 32,
        });
        layer::field_names(handle, true);
        let recovered = rows_memory(handle, 32);
        layer::field_names(handle, false);
        assert_eq!(&*recovered, bytes.as_slice());
    }
}
