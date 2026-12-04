#![cfg_attr(
    not(feature = "bench-remote"),
    allow(dead_code, reason = "the block is opened only with the bench-remote feature; the tests still use its logic")
)]

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SIZE: usize = 0x2000;
pub const MAGIC: u32 = 0x314D_5256;
pub const VERSION: u32 = 3;
pub const PADS: usize = 4;
pub const PINS: usize = 64;
pub const PIN_BYTES: usize = 64;
pub const WINDOW: (u64, u64) = (1 << 32, 1 << 37);

pub const MAGIC_AT: usize = 0x000;
pub const VERSION_AT: usize = 0x004;
pub const PID_AT: usize = 0x008;
pub const PADS_AT: usize = 0x00C;
pub const FRAMES_AT: usize = 0x010;
pub const FRAME_MICROS_AT: usize = 0x018;
pub const POLLS_AT: usize = 0x020;
pub const WINDOW_LO_AT: usize = 0x028;
pub const WINDOW_HI_AT: usize = 0x030;
pub const SHOT_TAKEN_AT: usize = 0x038;
pub const PAD_SEEN_AT: usize = 0x040;
pub const DRAWN_AT: usize = 0x050;
pub const PIN_STATUS_AT: usize = 0x080;
pub const PIN_STATUS_LEN: usize = 8;
pub const PAD_AT: usize = 0x400;
pub const PAD_LEN: usize = 40;
pub const SHOT_REQUEST_AT: usize = 0x600;
pub const SHOT_PATH_AT: usize = 0x608;
pub const SHOT_PATH_LEN: usize = 1016;
pub const PINS_SEQ_AT: usize = 0xA00;
pub const PIN_AT: usize = 0xA40;
pub const PIN_LEN: usize = 80;
pub const PATCHES: usize = 8;
pub const PATCH_BYTES: usize = 16;
pub const PATCH_STATUS_AT: usize = 0x058;
pub const PATCH_SEQ_AT: usize = 0x1E40;
pub const HEARTBEAT_AT: usize = 0x1E44;
pub const PATCH_AT: usize = 0x1E80;
pub const PATCH_LEN: usize = 40;
pub const TAGS_AT: usize = 0x1FC0;
pub const TAGS_LEN: usize = 64;
pub const TAGS_SEQ_AT: usize = TAGS_AT;
pub const TAGS_RECORD_LEN: usize = 32;
pub const TAGS_SEEN_AT: usize = 0x078;
pub const HEARTBEAT_STALE: Duration = Duration::from_secs(2);

const _: () = assert!(WINDOW_HI_AT + 8 <= SHOT_TAKEN_AT);
const _: () = assert!(SHOT_TAKEN_AT + 4 <= PAD_SEEN_AT);
const _: () = assert!(PAD_SEEN_AT + 4 * PADS <= DRAWN_AT);
const _: () = assert!(DRAWN_AT + 8 <= PATCH_STATUS_AT);
const _: () = assert!(PATCH_STATUS_AT + 4 * PATCHES <= TAGS_SEEN_AT);
const _: () = assert!(TAGS_SEEN_AT + 4 <= PIN_STATUS_AT);
const _: () = assert!(PIN_STATUS_AT + PIN_STATUS_LEN * PINS <= PAD_AT);
const _: () = assert!(PAD_AT + PAD_LEN * PADS <= SHOT_REQUEST_AT);
const _: () = assert!(SHOT_REQUEST_AT + 8 <= SHOT_PATH_AT);
const _: () = assert!(SHOT_PATH_AT + SHOT_PATH_LEN == PINS_SEQ_AT);
const _: () = assert!(PINS_SEQ_AT + 8 <= PIN_AT);
const _: () = assert!(PIN_AT + PIN_LEN * PINS <= PATCH_SEQ_AT);
const _: () = assert!(PATCH_SEQ_AT + 4 <= HEARTBEAT_AT);
const _: () = assert!(HEARTBEAT_AT + 4 <= PATCH_AT);
const _: () = assert!(PATCH_AT + PATCH_LEN * PATCHES <= TAGS_AT);
const _: () = assert!(TAGS_AT + TAGS_LEN == SIZE);
const _: () = assert!(TAGS_SEQ_AT + TAGS_RECORD_LEN <= TAGS_AT + TAGS_LEN);

pub const PIN_NEVER_TRIED: u32 = 0;
pub const PIN_WRITTEN: u32 = 1;
pub const PIN_REFUSED: u32 = 2;
pub const PIN_FAILED: u32 = 3;

pub const PIN_AT_PRESENT: u32 = 1;
pub const PIN_AT_POLL: u32 = 2;

pub const PATCH_NEVER_TRIED: u32 = 0;
pub const PATCH_IN_PLACE: u32 = 1;
pub const PATCH_REFUSED: u32 = 2;
pub const PATCH_FAILED: u32 = 3;
pub const PATCH_PUT_BACK: u32 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    Real,
    Scripted(Reading),
    Empty,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadRecord {
    seq: u32,
    mode: u32,
    reading: Reading,
}

impl PadRecord {
    fn slot(&self) -> Slot {
        match self.mode {
            1 => Slot::Scripted(self.reading),
            2 => Slot::Empty,
            _ => Slot::Real,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pin {
    address: u64,
    len: u32,
    on: u32,
    bytes: [u8; PIN_BYTES],
}

const PIN_OFF: Pin = Pin {
    address: 0,
    len: 0,
    on: 0,
    bytes: [0; PIN_BYTES],
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Patch {
    address: u64,
    len: u32,
    on: u32,
    bytes: [u8; PATCH_BYTES],
}

const PATCH_OFF: Patch = Patch {
    address: 0,
    len: 0,
    on: 0,
    bytes: [0; PATCH_BYTES],
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Placed {
    address: u64,
    len: usize,
    original: [u8; PATCH_BYTES],
    patched: [u8; PATCH_BYTES],
}

impl Placed {
    fn is(&self, patch: &Patch) -> bool {
        self.address == patch.address
            && self.len == patch.len as usize
            && self.patched[..self.len] == patch.bytes[..self.len]
    }

    fn overlaps(&self, address: u64, len: usize) -> bool {
        address < self.address + self.len as u64 && self.address < address + len as u64
    }
}

struct Patching {
    table: [Patch; PATCHES],
    placed: [Option<Placed>; PATCHES],
    beat: Option<(u32, Option<Instant>)>,
}

impl Patching {
    fn fresh(&mut self, beat: u32, now: Instant) -> bool {
        match self.beat {
            Some((last, _)) if last == beat => {}
            Some(_) => self.beat = Some((beat, Some(now))),
            None => self.beat = Some((beat, None)),
        }
        self.beat
            .and_then(|(_, changed)| changed)
            .is_some_and(|changed| now.saturating_duration_since(changed) < HEARTBEAT_STALE)
    }
}

pub struct Mapping {
    handle: windows_sys::Win32::Foundation::HANDLE,
    view: *mut u8,
}

impl Mapping {
    pub fn open(name: &OsStr) -> Result<Mapping, u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
        };
        let wide: Vec<u16> = name.encode_wide().chain(Some(0)).collect();
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                SIZE as u32,
                wide.as_ptr(),
            );
            if handle.is_null() {
                return Err(GetLastError());
            }
            let mapped = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, SIZE);
            let view = mapped.Value.cast::<u8>();
            if view.is_null() {
                let error = GetLastError();
                CloseHandle(handle);
                return Err(error);
            }
            Ok(Mapping { handle, view })
        }
    }

    pub fn base(&self) -> *mut u8 {
        self.view
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use crate::memcalls::sys::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast() });
            CloseHandle(self.handle);
        }
    }
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

pub struct Block {
    base: *mut u8,
    window: (u64, u64),
    pads: Mutex<[PadRecord; PADS]>,
    pins: Mutex<Box<[Pin; PINS]>>,
    patching: Mutex<Patching>,
    patch_allowed: AtomicBool,
    image: Mutex<Option<(u64, u64)>>,
    tags_opened: AtomicU32,
    tags: Mutex<TagsTaken>,
    _mapping: Option<Mapping>,
}

pub type Tags = [u32; 8];

const TAGS_KEPT: usize = 16;

#[derive(Default)]
struct TagsTaken {
    records: [(u64, Tags); TAGS_KEPT],
    len: usize,
}

impl TagsTaken {
    fn newest(&self) -> Option<&(u64, Tags)> {
        self.len.checked_sub(1).map(|i| &self.records[i])
    }

    fn push(&mut self, record: (u64, Tags)) {
        if self.len == TAGS_KEPT {
            self.records.rotate_left(1);
            self.records[TAGS_KEPT - 1] = record;
        } else {
            self.records[self.len] = record;
            self.len += 1;
        }
    }

    fn at(&self, present: u64) -> Option<(u64, Tags)> {
        self.records[..self.len].iter().rev().find(|&&(at, _)| at <= present).copied()
    }
}

unsafe impl Send for Block {}
unsafe impl Sync for Block {}

impl Block {
    pub unsafe fn new(base: *mut u8, window: (u64, u64)) -> Block {
        Block {
            base,
            window,
            pads: Mutex::new([PadRecord::default(); PADS]),
            pins: Mutex::new(Box::new([PIN_OFF; PINS])),
            patching: Mutex::new(Patching {
                table: [PATCH_OFF; PATCHES],
                placed: [None; PATCHES],
                beat: None,
            }),
            patch_allowed: AtomicBool::new(false),
            image: Mutex::new(None),
            tags_opened: AtomicU32::new(0),
            tags: Mutex::new(TagsTaken::default()),
            _mapping: None,
        }
    }

    pub fn allow_patches(&self, allowed: bool) {
        self.patch_allowed.store(allowed, Ordering::Relaxed);
    }

    pub fn set_image(&self, image: Option<(u64, u64)>) {
        *self.image.lock().unwrap_or_else(|e| e.into_inner()) = image;
    }

    fn u32_at(&self, offset: usize) -> &AtomicU32 {
        debug_assert!(offset + 4 <= SIZE && offset.is_multiple_of(4));
        unsafe { AtomicU32::from_ptr(self.base.add(offset).cast()) }
    }

    fn u64_at(&self, offset: usize) -> &AtomicU64 {
        debug_assert!(offset + 8 <= SIZE && offset.is_multiple_of(8));
        unsafe { AtomicU64::from_ptr(self.base.add(offset).cast()) }
    }

    fn byte(&self, offset: usize) -> u8 {
        debug_assert!(offset < SIZE);
        unsafe { self.base.add(offset).read_volatile() }
    }

    pub fn announce(&self) {
        self.u32_at(MAGIC_AT).store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        for at in [FRAMES_AT, FRAME_MICROS_AT, POLLS_AT, DRAWN_AT] {
            self.u64_at(at).store(0, Ordering::Relaxed);
        }
        for slot in 0..PADS {
            self.u32_at(PAD_SEEN_AT + 4 * slot).store(0, Ordering::Relaxed);
        }
        for word in 0..PINS * PIN_STATUS_LEN / 4 {
            self.u32_at(PIN_STATUS_AT + 4 * word).store(0, Ordering::Relaxed);
        }
        for i in 0..PATCHES {
            self.u32_at(PATCH_STATUS_AT + 4 * i).store(0, Ordering::Relaxed);
        }
        self.u32_at(TAGS_SEEN_AT).store(0, Ordering::Relaxed);
        let opened = self.u32_at(TAGS_SEQ_AT).load(Ordering::Acquire);
        self.tags_opened.store(opened, Ordering::Relaxed);
        self.u32_at(VERSION_AT).store(VERSION, Ordering::Relaxed);
        self.u32_at(PID_AT).store(std::process::id(), Ordering::Relaxed);
        self.u32_at(PADS_AT).store(PADS as u32, Ordering::Relaxed);
        self.u64_at(WINDOW_LO_AT).store(self.window.0, Ordering::Relaxed);
        self.u64_at(WINDOW_HI_AT).store(self.window.1, Ordering::Relaxed);
        self.u32_at(MAGIC_AT).store(MAGIC, Ordering::Release);
    }

    fn read_pad(&self, slot: usize) -> Option<PadRecord> {
        let at = PAD_AT + slot * PAD_LEN;
        let seq = self.u32_at(at).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let word = |i: usize| self.u32_at(at + 4 * i).load(Ordering::Relaxed);
        let record = PadRecord {
            seq,
            mode: word(1),
            reading: Reading {
                buttons: word(2),
                left_trigger: f32::from_bits(word(3)),
                right_trigger: f32::from_bits(word(4)),
                left_x: f32::from_bits(word(5)),
                left_y: f32::from_bits(word(6)),
                right_x: f32::from_bits(word(7)),
                right_y: f32::from_bits(word(8)),
            },
        };
        fence(Ordering::Acquire);
        (self.u32_at(at).load(Ordering::Relaxed) == seq).then_some(record)
    }

    pub fn poll(&self) -> [Slot; PADS] {
        let mut last = self.pads.lock().unwrap_or_else(|e| e.into_inner());
        let slots = std::array::from_fn(|slot| {
            if let Some(record) = self.read_pad(slot) {
                last[slot] = record;
            }
            self.u32_at(PAD_SEEN_AT + 4 * slot).store(last[slot].seq, Ordering::Relaxed);
            last[slot].slot()
        });
        drop(last);
        self.apply_pins_at(PIN_AT_POLL);
        let polls = self.u64_at(POLLS_AT);
        polls.store(polls.load(Ordering::Relaxed).wrapping_add(1), Ordering::Release);
        slots
    }

    fn read_pins(&self) -> Option<Box<[Pin; PINS]>> {
        let seq = self.u32_at(PINS_SEQ_AT).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let mut pins = Box::new([PIN_OFF; PINS]);
        for (i, pin) in pins.iter_mut().enumerate() {
            let at = PIN_AT + i * PIN_LEN;
            pin.address = self.u64_at(at).load(Ordering::Relaxed);
            pin.len = self.u32_at(at + 8).load(Ordering::Relaxed);
            pin.on = self.u32_at(at + 12).load(Ordering::Relaxed);
            for (j, chunk) in pin.bytes.chunks_exact_mut(8).enumerate() {
                let word = self.u64_at(at + 16 + 8 * j).load(Ordering::Relaxed);
                chunk.copy_from_slice(&word.to_le_bytes());
            }
        }
        fence(Ordering::Acquire);
        (self.u32_at(PINS_SEQ_AT).load(Ordering::Relaxed) == seq).then_some(pins)
    }

    pub fn apply_pins(&self) {
        self.apply_pins_at(PIN_AT_PRESENT);
    }

    pub fn apply_pins_at(&self, when: u32) {
        let mut last = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pins) = self.read_pins() {
            *last = pins;
        }
        let image = if self.patch_allowed.load(Ordering::Relaxed) {
            *self.image.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            None
        };
        for (i, pin) in last.iter().enumerate().filter(|(_, p)| p.on & when != 0) {
            let status_at = PIN_STATUS_AT + i * PIN_STATUS_LEN;
            let len = pin.len as usize;
            let inside = pin.address.checked_add(u64::from(pin.len)).is_some_and(|end| {
                let within = |(lo, hi): (u64, u64)| pin.address >= lo && end <= hi;
                within(self.window) || image.is_some_and(within)
            });
            let status = if !inside || len == 0 || len > PIN_BYTES {
                PIN_REFUSED
            } else if write_own(pin.address, &pin.bytes[..len]) {
                let applied = self.u32_at(status_at + 4);
                applied.store(applied.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
                PIN_WRITTEN
            } else {
                PIN_FAILED
            };
            self.u32_at(status_at).store(status, Ordering::Release);
        }
    }

    fn read_patches(&self) -> Option<[Patch; PATCHES]> {
        let seq = self.u32_at(PATCH_SEQ_AT).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let mut patches = [PATCH_OFF; PATCHES];
        for (i, patch) in patches.iter_mut().enumerate() {
            let at = PATCH_AT + i * PATCH_LEN;
            patch.address = self.u64_at(at).load(Ordering::Relaxed);
            patch.len = self.u32_at(at + 8).load(Ordering::Relaxed);
            patch.on = self.u32_at(at + 12).load(Ordering::Relaxed);
            for (j, chunk) in patch.bytes.chunks_exact_mut(8).enumerate() {
                let word = self.u64_at(at + 16 + 8 * j).load(Ordering::Relaxed);
                chunk.copy_from_slice(&word.to_le_bytes());
            }
        }
        fence(Ordering::Acquire);
        (self.u32_at(PATCH_SEQ_AT).load(Ordering::Relaxed) == seq).then_some(patches)
    }

    pub fn apply_patches(&self, now: Instant) {
        let allowed = self.patch_allowed.load(Ordering::Relaxed);
        let image = *self.image.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self.patching.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(table) = self.read_patches() {
            state.table = table;
        }
        let fresh = state.fresh(self.u32_at(HEARTBEAT_AT).load(Ordering::Acquire), now);
        let wanted = |patch: &Patch| fresh && patch.on == 1;
        for i in 0..PATCHES {
            let status = self.u32_at(PATCH_STATUS_AT + 4 * i);
            let patch = state.table[i];
            if let Some(placed) = state.placed[i]
                && !(wanted(&patch) && placed.is(&patch))
            {
                if swap_code(placed.address, &placed.original[..placed.len]).is_none() {
                    status.store(PATCH_FAILED, Ordering::Release);
                    continue;
                }
                state.placed[i] = None;
                tracing::info!(
                    entry = i,
                    address = format_args!("{:#x}", placed.address),
                    len = placed.len,
                    "remote patch taken out: the title's own bytes are back"
                );
                status.store(PATCH_PUT_BACK, Ordering::Release);
            }
        }
        for i in 0..PATCHES {
            let status = self.u32_at(PATCH_STATUS_AT + 4 * i);
            let patch = state.table[i];
            if !wanted(&patch) || state.placed[i].is_some() {
                continue;
            }
            let len = patch.len as usize;
            let inside = image.is_some_and(|(lo, hi)| {
                let end = patch.address.checked_add(len as u64);
                end.is_some_and(|end| patch.address >= lo && end <= hi)
            });
            let clashes = inside && (0..PATCHES).any(|j| {
                j != i && state.placed[j].is_some_and(|p| p.overlaps(patch.address, len))
            });
            if !allowed || !inside || len == 0 || len > PATCH_BYTES || clashes {
                status.store(PATCH_REFUSED, Ordering::Release);
                continue;
            }
            let Some(original) = swap_code(patch.address, &patch.bytes[..len]) else {
                status.store(PATCH_FAILED, Ordering::Release);
                continue;
            };
            state.placed[i] = Some(Placed {
                address: patch.address,
                len,
                original,
                patched: patch.bytes,
            });
            tracing::info!(
                entry = i,
                address = format_args!("{:#x}", patch.address),
                len,
                "remote patch put in"
            );
            status.store(PATCH_IN_PLACE, Ordering::Release);
        }
    }

    pub fn shot(&self) -> Option<PathBuf> {
        let request = self.u32_at(SHOT_REQUEST_AT).load(Ordering::Acquire);
        if request == self.u32_at(SHOT_TAKEN_AT).load(Ordering::Relaxed) {
            return None;
        }
        let bytes: Vec<u8> = (0..SHOT_PATH_LEN)
            .map(|i| self.byte(SHOT_PATH_AT + i))
            .take_while(|&b| b != 0)
            .collect();
        let path = shot_path(&bytes);
        let path = match path {
            None => {
                tracing::warn!(
                    request,
                    path = %String::from_utf8_lossy(&bytes),
                    "remote screenshot not taken: the path is not absolute UTF-8 ending in .png"
                );
                None
            }
            Some(path) if inside_source_tree(&path) => {
                tracing::warn!(
                    request,
                    path = %path.display(),
                    "remote screenshot not taken: the path is inside a Leila source tree"
                );
                None
            }
            path => path,
        };
        self.u32_at(SHOT_TAKEN_AT).store(request, Ordering::Release);
        path
    }

    fn read_tags(&self) -> Option<Tags> {
        let seq = self.u32_at(TAGS_SEQ_AT).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let mut tags: Tags = [seq; 8];
        for (i, word) in tags.iter_mut().enumerate().skip(1) {
            *word = self.u32_at(TAGS_SEQ_AT + 4 * i).load(Ordering::Relaxed);
        }
        fence(Ordering::Acquire);
        (self.u32_at(TAGS_SEQ_AT).load(Ordering::Relaxed) == seq).then_some(tags)
    }

    pub fn take_tags(&self, frame: u64) {
        let Some(tags) = self.read_tags() else {
            return;
        };
        if tags[0] == self.tags_opened.load(Ordering::Relaxed) {
            return;
        }
        let mut taken = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        if taken.newest().is_some_and(|&(_, last)| last[0] == tags[0]) {
            return;
        }
        taken.push((frame, tags));
        drop(taken);
        self.u32_at(TAGS_SEEN_AT).store(tags[0], Ordering::Release);
    }

    pub fn tags(&self, present: u64) -> Option<(u64, Tags)> {
        self.tags.lock().unwrap_or_else(|e| e.into_inner()).at(present)
    }

    pub fn presented_at(&self, frame: u64, micros: u64, drawn: u64) {
        self.u64_at(DRAWN_AT).store(drawn, Ordering::Relaxed);
        self.u64_at(FRAME_MICROS_AT).store(micros, Ordering::Relaxed);
        self.u64_at(FRAMES_AT).store(frame, Ordering::Release);
    }
}

fn shot_path(bytes: &[u8]) -> Option<PathBuf> {
    if bytes.len() >= SHOT_PATH_LEN {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let png = text.len() >= 4 && text.as_bytes()[text.len() - 4..].eq_ignore_ascii_case(b".png");
    let path = PathBuf::from(text);
    (png && path.is_absolute()).then_some(path)
}

fn inside_source_tree(path: &std::path::Path) -> bool {
    let Ok(path) = std::path::absolute(path) else {
        return true;
    };
    path.ancestors().any(|a| a.join(".leila-root").is_file())
}

fn write_own(address: u64, bytes: &[u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut done = 0;
    let ok = unsafe {
        let process = GetCurrentProcess();
        let source = bytes.as_ptr().cast();
        WriteProcessMemory(process, address as _, source, bytes.len(), &mut done) != 0
    };
    ok && done == bytes.len()
}

fn protect(address: u64, len: usize) -> Option<[(u64, u32); 2]> {
    use crate::memcalls::sys::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    let mut olds = [(address, 0), (address + len as u64 - 1, 0)];
    for k in 0..2 {
        let mut old = 0;
        let at = olds[k].0 as *const _;
        if unsafe { VirtualProtect(at, 1, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            unprotect(&olds[..k]);
            return None;
        }
        olds[k].1 = old;
    }
    Some(olds)
}

fn unprotect(olds: &[(u64, u32)]) -> bool {
    use crate::memcalls::sys::VirtualProtect;
    olds.iter().rev().fold(true, |ok, &(at, old)| {
        let mut unused = 0;
        ok & (unsafe { VirtualProtect(at as *const _, 1, old, &mut unused) } != 0)
    })
}

fn swap_code(address: u64, bytes: &[u8]) -> Option<[u8; PATCH_BYTES]> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let len = bytes.len();
    if len == 0 || len > PATCH_BYTES {
        return None;
    }
    let at = address as *mut u8;
    let olds = protect(address, len)?;
    let mut original = [0; PATCH_BYTES];
    unsafe {
        std::ptr::copy_nonoverlapping(at, original.as_mut_ptr(), len);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, len);
    }
    let mut done = Some(original);
    if !unprotect(&olds) {
        tracing::warn!(
            address = format_args!("{address:#x}"),
            "remote patch: the old protection could not be put back"
        );
        if protect(address, len).is_some() {
            unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), at, len) };
            unprotect(&olds);
            done = None;
        }
    }
    unsafe { FlushInstructionCache(GetCurrentProcess(), at.cast(), len) };
    done
}

static TITLE_IMAGE: Mutex<Option<(u64, u64)>> = Mutex::new(None);

pub fn set_title_image(base: u64, end: u64) {
    *TITLE_IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some((base, end));
}

fn title_image() -> Option<(u64, u64)> {
    *TITLE_IMAGE.lock().unwrap_or_else(|e| e.into_inner())
}

static BLOCK: OnceLock<Option<Block>> = OnceLock::new();

#[cfg(not(feature = "bench-remote"))]
fn block() -> Option<&'static Block> {
    None
}

#[cfg(feature = "bench-remote")]
fn block() -> Option<&'static Block> {
    BLOCK
        .get_or_init(|| {
            let name = std::env::var_os("LEILA_REMOTE").filter(|v| !v.is_empty())?;
            match Mapping::open(&name) {
                Ok(mapping) => {
                    let mut block = unsafe { Block::new(mapping.base(), WINDOW) };
                    block._mapping = Some(mapping);
                    let patches = std::env::var_os("LEILA_REMOTE_PATCH")
                        .is_some_and(|v| v == "1");
                    block.allow_patches(patches);
                    block.announce();
                    let name = name.to_string_lossy();
                    tracing::info!(name = %name, size = SIZE, patches, "remote block open");
                    Some(block)
                }
                Err(error) => {
                    tracing::warn!(
                        name = %name.to_string_lossy(),
                        error,
                        "remote block not opened: the mapping could not be made; \
                         LEILA_REMOTE ignored"
                    );
                    None
                }
            }
        })
        .as_ref()
}

pub fn poll_pads() -> Option<[Slot; PADS]> {
    block().map(Block::poll)
}

pub fn tags(present: u64) -> Option<(u64, Tags)> {
    BLOCK.get()?.as_ref()?.tags(present)
}

pub fn presented(frame: u64) {
    let Some(block) = block() else {
        return;
    };
    block.apply_pins();
    block.take_tags(frame);
    block.set_image(title_image());
    block.apply_patches(Instant::now());
    if let Some(path) = block.shot() {
        tracing::info!(path = %path.display(), "remote screenshot asked for");
        crate::screenshot::request(path);
    }
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64);
    block.presented_at(frame, micros, crate::draw::drawn());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer() -> Vec<u64> {
        vec![0; SIZE / 8]
    }

    fn base(buffer: &mut [u64]) -> *mut u8 {
        buffer.as_mut_ptr().cast()
    }

    fn put32(base: *mut u8, offset: usize, value: u32) {
        unsafe { base.add(offset).cast::<u32>().write_unaligned(value) }
    }

    fn put64(base: *mut u8, offset: usize, value: u64) {
        unsafe { base.add(offset).cast::<u64>().write_unaligned(value) }
    }

    fn get32(base: *mut u8, offset: usize) -> u32 {
        unsafe { base.add(offset).cast::<u32>().read_unaligned() }
    }

    fn pad(base: *mut u8, slot: usize, seq: u32, mode: u32, buttons: u32, axes: [f32; 6]) {
        let at = PAD_AT + slot * PAD_LEN;
        put32(base, at, seq);
        put32(base, at + 4, mode);
        put32(base, at + 8, buttons);
        for (i, axis) in axes.iter().enumerate() {
            put32(base, at + 12 + 4 * i, axis.to_bits());
        }
    }

    const STILL: [f32; 6] = [0.0; 6];

    fn pin(base: *mut u8, i: usize, address: u64, len: u32, on: u32, bytes: &[u8]) {
        let at = PIN_AT + i * PIN_LEN;
        put64(base, at, address);
        put32(base, at + 8, len);
        put32(base, at + 12, on);
        for (j, &b) in bytes.iter().enumerate() {
            unsafe { base.add(at + 16 + j).write(b) }
        }
    }

    fn status(base: *mut u8, i: usize) -> (u32, u32) {
        let at = PIN_STATUS_AT + i * PIN_STATUS_LEN;
        (get32(base, at), get32(base, at + 4))
    }

    fn shot_request(base: *mut u8, request: u32, path: &str) {
        let field = SHOT_PATH_AT;
        for (j, b) in path.bytes().chain(Some(0)).enumerate() {
            unsafe { base.add(field + j).write(b) }
        }
        put32(base, SHOT_REQUEST_AT, request);
    }

    #[test]
    fn the_offsets_are_the_published_layout() {
        assert_eq!(SIZE, 0x2000);
        assert_eq!(MAGIC.to_le_bytes(), *b"VRM1");
        assert_eq!(
            [MAGIC_AT, VERSION_AT, PID_AT, PADS_AT, FRAMES_AT, FRAME_MICROS_AT, POLLS_AT],
            [0x000, 0x004, 0x008, 0x00C, 0x010, 0x018, 0x020]
        );
        assert_eq!(
            [WINDOW_LO_AT, WINDOW_HI_AT, SHOT_TAKEN_AT, PAD_SEEN_AT, DRAWN_AT],
            [0x028, 0x030, 0x038, 0x040, 0x050]
        );
        assert_eq!((PIN_STATUS_AT, PIN_STATUS_LEN), (0x080, 8));
        assert_eq!((PAD_AT, PAD_LEN, PADS), (0x400, 40, 4));
        assert_eq!((SHOT_REQUEST_AT, SHOT_PATH_AT, SHOT_PATH_LEN), (0x600, 0x608, 1016));
        assert_eq!((PINS_SEQ_AT, PIN_AT, PIN_LEN, PINS, PIN_BYTES), (0xA00, 0xA40, 80, 64, 64));
        assert_eq!(WINDOW, (1 << 32, 1 << 37));
        assert_eq!(VERSION, 3);
        assert_eq!(PATCH_STATUS_AT, 0x058);
        assert_eq!((PATCH_SEQ_AT, HEARTBEAT_AT, PATCH_AT), (0x1E40, 0x1E44, 0x1E80));
        assert_eq!((PATCH_LEN, PATCHES, PATCH_BYTES), (40, 8, 16));
        assert_eq!((TAGS_AT, TAGS_LEN), (0x1FC0, 64));
        assert_eq!((TAGS_SEQ_AT, TAGS_RECORD_LEN, TAGS_SEEN_AT), (0x1FC0, 32, 0x078));
        assert_eq!(
            [PATCH_NEVER_TRIED, PATCH_IN_PLACE, PATCH_REFUSED, PATCH_FAILED, PATCH_PUT_BACK],
            [0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn the_header_is_written_with_the_window() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        block.announce();
        assert_eq!(get32(b, MAGIC_AT), MAGIC);
        assert_eq!(get32(b, VERSION_AT), 3);
        assert_eq!(get32(b, PID_AT), std::process::id());
        assert_eq!(get32(b, PADS_AT), 4);
        assert_eq!(block.u64_at(WINDOW_LO_AT).load(Ordering::Relaxed), 1 << 32);
        assert_eq!(block.u64_at(WINDOW_HI_AT).load(Ordering::Relaxed), 1 << 37);
    }

    #[test]
    fn opening_a_reused_block_zeroes_the_layer_counters_but_keeps_shot_taken() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        put32(b, MAGIC_AT, MAGIC);
        put32(b, PID_AT, 1);
        put64(b, FRAMES_AT, 5000);
        put64(b, FRAME_MICROS_AT, 1_700_000_000_000_000);
        put64(b, POLLS_AT, 9000);
        put32(b, SHOT_TAKEN_AT, 7);
        for slot in 0..PADS {
            put32(b, PAD_SEEN_AT + 4 * slot, 12);
        }
        for i in 0..PINS {
            put32(b, PIN_STATUS_AT + i * PIN_STATUS_LEN, PIN_WRITTEN);
            put32(b, PIN_STATUS_AT + i * PIN_STATUS_LEN + 4, 33);
        }
        for i in 0..PATCHES {
            put32(b, PATCH_STATUS_AT + 4 * i, PATCH_IN_PLACE);
        }
        put32(b, TAGS_SEEN_AT, 40);
        block.announce();
        assert_eq!(get32(b, TAGS_SEEN_AT), 0, "tags_seen is the layer's and starts again");
        for i in 0..PATCHES {
            assert_eq!(get32(b, PATCH_STATUS_AT + 4 * i), PATCH_NEVER_TRIED, "patch {i}");
        }
        assert_eq!(get32(b, MAGIC_AT), MAGIC);
        assert_eq!(get32(b, PID_AT), std::process::id());
        for at in [FRAMES_AT, FRAME_MICROS_AT, POLLS_AT, DRAWN_AT] {
            assert_eq!(block.u64_at(at).load(Ordering::Relaxed), 0, "{at:#x}");
        }
        for slot in 0..PADS {
            assert_eq!(get32(b, PAD_SEEN_AT + 4 * slot), 0);
        }
        for i in 0..PINS {
            assert_eq!(status(b, i), (PIN_NEVER_TRIED, 0), "pin {i}");
        }
        assert_eq!(get32(b, SHOT_TAKEN_AT), 7, "an old request is not taken again");
    }

    fn tag(base: *mut u8, seq: u32, segment: u32, values: [f32; 6]) {
        put32(base, TAGS_SEQ_AT, seq);
        put32(base, TAGS_SEQ_AT + 4, segment);
        for (i, v) in values.iter().enumerate() {
            put32(base, TAGS_SEQ_AT + 8 + 4 * i, v.to_bits());
        }
    }

    fn tag_values(tags: Tags) -> (u32, u32, [f32; 6]) {
        (tags[0], tags[1], std::array::from_fn(|i| f32::from_bits(tags[2 + i])))
    }

    #[test]
    fn an_even_tag_record_is_taken_with_its_present_and_tags_seen_follows() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        block.announce();
        block.take_tags(1);
        assert_eq!(block.tags(u64::MAX), None, "a zeroed record is not one");
        tag(b, 2, 7, [1.5, -2.0, 3.25, 90.0, 12.5, 1.75]);
        block.take_tags(5);
        let (at, tags) = block.tags(5).expect("taken");
        assert_eq!(at, 5);
        assert_eq!(tag_values(tags), (2, 7, [1.5, -2.0, 3.25, 90.0, 12.5, 1.75]), "every field from its offset");
        assert_eq!(get32(b, TAGS_SEEN_AT), 2);
        block.take_tags(6);
        assert_eq!(block.tags(6).map(|t| t.0), Some(5));
        assert_eq!(block.tags(4), None, "nothing was taken by Present 4");
    }

    #[test]
    fn a_row_built_behind_the_title_gets_the_record_of_its_own_present() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        block.announce();
        for (frame, seq) in [(10, 2), (11, 4), (12, 6)] {
            tag(b, seq, seq, [frame as f32; 6]);
            block.take_tags(frame);
        }
        assert_eq!(block.tags(10).map(|(at, t)| (at, t[1])), Some((10, 2)));
        assert_eq!(block.tags(11).map(|(at, t)| (at, t[1])), Some((11, 4)));
        assert_eq!(block.tags(99).map(|(at, t)| (at, t[1])), Some((12, 6)));
        for frame in 13..13 + TAGS_KEPT as u64 {
            tag(b, 2 * frame as u32, 0, [0.0; 6]);
            block.take_tags(frame);
        }
        assert_eq!(block.tags(12), None);
        assert_eq!(block.tags(13).map(|t| t.0), Some(13));
    }

    #[test]
    fn an_odd_or_torn_tag_record_keeps_the_last_good_one() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        block.announce();
        tag(b, 4, 1, [1.0; 6]);
        block.take_tags(10);
        tag(b, 5, 2, [2.0; 6]);
        block.take_tags(11);
        assert_eq!(block.tags(11).map(|(at, t)| (at, tag_values(t))), Some((10, (4, 1, [1.0; 6]))));
        assert_eq!(get32(b, TAGS_SEEN_AT), 4);
        put32(b, TAGS_SEQ_AT, 6);
        block.take_tags(12);
        let (at, tags) = block.tags(12).unwrap();
        assert_eq!((at, tag_values(tags)), (12, (6, 2, [2.0; 6])));
        assert!(block.read_tags().is_some());
        put32(b, TAGS_SEQ_AT, 7);
        assert!(block.read_tags().is_none());
    }

    #[test]
    fn a_tag_record_left_from_before_the_block_was_opened_is_not_taken() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        tag(b, 40, 9, [5.0; 6]);
        put32(b, TAGS_SEEN_AT, 40);
        block.announce();
        assert_eq!(get32(b, TAGS_SEEN_AT), 0);
        for frame in 1..4 {
            block.take_tags(frame);
        }
        assert_eq!(block.tags(u64::MAX), None, "a dead tool's place does not fill the rows");
        assert_eq!(get32(b, TAGS_SEEN_AT), 0);
        tag(b, 42, 9, [6.0; 6]);
        block.take_tags(4);
        assert_eq!(block.tags(4).map(|(at, t)| (at, t[0])), Some((4, 42)));
        assert_eq!(get32(b, TAGS_SEEN_AT), 42);
    }

    #[test]
    fn pad_modes_choose_real_scripted_or_no_pad() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        assert_eq!(block.poll(), [Slot::Real; PADS], "a zeroed block passes the pads through");
        pad(b, 0, 2, 0, 4, STILL);
        pad(b, 1, 2, 1, 4 | 1, [0.25, 0.75, -0.5, 0.5, -0.125, 0.875]);
        pad(b, 2, 2, 2, 0, STILL);
        pad(b, 3, 2, 7, 4, STILL);
        let slots = block.poll();
        assert_eq!(slots[0], Slot::Real);
        assert_eq!(
            slots[1],
            Slot::Scripted(Reading {
                buttons: 5,
                left_trigger: 0.25,
                right_trigger: 0.75,
                left_x: -0.5,
                left_y: 0.5,
                right_x: -0.125,
                right_y: 0.875,
            }),
            "every field from its published offset"
        );
        assert_eq!(slots[2], Slot::Empty);
        assert_eq!(slots[3], Slot::Real, "an unknown mode counts as 0");
        assert_eq!(block.u64_at(POLLS_AT).load(Ordering::Relaxed), 2);
    }

    #[test]
    fn an_odd_pad_seq_keeps_the_last_good_record_and_pad_seen_follows_it() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        pad(b, 1, 3, 1, 4, STILL);
        assert_eq!(block.poll()[1], Slot::Real, "odd before any good record: mode 0");
        assert_eq!(get32(b, PAD_SEEN_AT + 4), 0);
        pad(b, 1, 4, 1, 4, STILL);
        let scripted = Slot::Scripted(Reading {
            buttons: 4,
            ..Reading::default()
        });
        assert_eq!(block.poll()[1], scripted);
        assert_eq!(get32(b, PAD_SEEN_AT + 4), 4);
        pad(b, 1, 5, 2, 0, STILL);
        assert_eq!(block.poll()[1], scripted);
        assert_eq!(get32(b, PAD_SEEN_AT + 4), 4);
        put32(b, PAD_AT + PAD_LEN, 6);
        assert_eq!(block.poll()[1], Slot::Empty);
        assert_eq!(get32(b, PAD_SEEN_AT + 4), 6);
        assert_eq!(get32(b, PAD_SEEN_AT), 0, "other slots keep theirs");
    }

    #[test]
    fn a_pin_is_written_at_presents_at_polls_or_both_as_its_on_bits_say() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let mut target = [0u8; 16];
        let at = target.as_mut_ptr() as u64;
        let block = unsafe { Block::new(b, (at, at + 16)) };
        pin(b, 0, at, 1, PIN_AT_PRESENT, &[1]);
        pin(b, 1, at + 1, 1, PIN_AT_POLL, &[2]);
        pin(b, 2, at + 2, 1, PIN_AT_PRESENT | PIN_AT_POLL, &[3]);
        block.poll();
        assert_eq!(
            [status(b, 0), status(b, 1), status(b, 2)],
            [(0, 0), (PIN_WRITTEN, 1), (PIN_WRITTEN, 1)]
        );
        block.apply_pins();
        assert_eq!(
            [status(b, 0), status(b, 1), status(b, 2)],
            [(PIN_WRITTEN, 1), (PIN_WRITTEN, 1), (PIN_WRITTEN, 2)]
        );
        let seen = unsafe { std::ptr::read_volatile(&target) };
        assert_eq!(seen[..4], [1, 2, 3, 0]);
    }

    #[test]
    fn a_pin_in_the_image_is_written_only_with_the_patch_switch_on() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let mut target = [0u8; 16];
        let at = target.as_mut_ptr() as u64;
        let block = unsafe { Block::new(b, (1 << 40, (1 << 40) + 16)) };
        block.set_image(Some((at, at + 16)));
        pin(b, 0, at + 2, 2, PIN_AT_PRESENT, &[5, 6]);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_REFUSED, 0));
        block.allow_patches(true);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_WRITTEN, 1));
        let seen = unsafe { std::ptr::read_volatile(&target) };
        assert_eq!(seen[1..5], [0, 5, 6, 0]);
        block.set_image(None);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_REFUSED, 1));
    }

    #[test]
    fn a_pin_inside_the_window_is_written_and_counted() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let mut target = [0u8; 16];
        let at = target.as_mut_ptr() as u64;
        let block = unsafe { Block::new(b, (at, at + 16)) };
        pin(b, 0, at + 4, 3, 1, &[7, 8, 9]);
        block.apply_pins();
        let seen = unsafe { std::ptr::read_volatile(&target) };
        assert_eq!(seen[3..8], [0, 7, 8, 9, 0]);
        assert_eq!(status(b, 0), (PIN_WRITTEN, 1));
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_WRITTEN, 2), "a pin is written at every Present");
        assert_eq!(status(b, 1), (PIN_NEVER_TRIED, 0));
    }

    #[test]
    fn pins_outside_the_window_or_of_bad_length_are_refused() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let mut target = [0u8; 128];
        let at = target.as_mut_ptr() as u64;
        let block = unsafe { Block::new(b, (at, at + 128)) };
        pin(b, 0, at + 126, 4, 1, &[1; 4]);
        pin(b, 1, at - 1, 1, 1, &[1]);
        pin(b, 2, at, 0, 1, &[]);
        pin(b, 3, at, 65, 1, &[1; 64]);
        pin(b, 4, u64::MAX - 1, 4, 1, &[1; 4]);
        block.apply_pins();
        for i in 0..5 {
            assert_eq!(status(b, i), (PIN_REFUSED, 0), "pin {i}");
        }
        let seen = unsafe { std::ptr::read_volatile(&target) };
        assert!(seen.iter().all(|&x| x == 0));
    }

    #[test]
    fn a_pin_on_reserved_memory_fails_cleanly() {
        use crate::memcalls::sys::{
            MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        let mut buf = buffer();
        let b = base(&mut buf);
        let reserved =
            unsafe { VirtualAlloc(std::ptr::null(), 0x10000, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reserved.is_null());
        let at = reserved as u64;
        let block = unsafe { Block::new(b, (at, at + 0x10000)) };
        pin(b, 0, at + 0x100, 4, 1, &[1, 2, 3, 4]);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_FAILED, 0));
        unsafe { VirtualFree(reserved, 0, MEM_RELEASE) };
    }

    #[test]
    fn an_odd_pins_seq_reuses_the_previous_table_and_off_pins_keep_their_status() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let mut target = [0u8; 8];
        let at = target.as_mut_ptr() as u64;
        let block = unsafe { Block::new(b, (at, at + 8)) };
        put32(b, PINS_SEQ_AT, 2);
        pin(b, 0, at, 1, 1, &[5]);
        pin(b, 1, at + 8, 1, 1, &[5]);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_WRITTEN, 1));
        assert_eq!(status(b, 1), (PIN_REFUSED, 0));
        put32(b, PINS_SEQ_AT, 3);
        pin(b, 0, at, 1, 0, &[6]);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_WRITTEN, 2));
        assert_eq!(unsafe { std::ptr::read_volatile(&target) }[0], 5);
        pin(b, 1, at + 8, 1, 0, &[5]);
        put32(b, PINS_SEQ_AT, 4);
        block.apply_pins();
        assert_eq!(status(b, 0), (PIN_WRITTEN, 2));
        assert_eq!(status(b, 1), (PIN_REFUSED, 0));
    }

    struct CodePage(*mut u8);

    impl CodePage {
        fn new() -> CodePage {
            use crate::memcalls::sys::{
                MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
                VirtualProtect,
            };
            unsafe {
                let page = VirtualAlloc(
                    std::ptr::null(),
                    0x1000,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
                .cast::<u8>();
                assert!(!page.is_null());
                for j in 0..0x1000 {
                    page.add(j).write(j as u8);
                }
                let mut old = 0;
                assert_ne!(VirtualProtect(page.cast(), 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
                CodePage(page)
            }
        }

        fn at(&self) -> u64 {
            self.0 as u64
        }

        fn image(&self) -> Option<(u64, u64)> {
            Some((self.at(), self.at() + 0x1000))
        }

        fn bytes(&self, offset: usize, len: usize) -> Vec<u8> {
            (offset..offset + len).map(|j| unsafe { self.0.add(j).read_volatile() }).collect()
        }

        fn protection(&self) -> u32 {
            use crate::memcalls::sys::{MEMORY_BASIC_INFORMATION, VirtualQuery};
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let size = unsafe { VirtualQuery(self.0.cast(), &mut info, size_of_val(&info)) };
            assert_ne!(size, 0);
            info.Protect
        }
    }

    impl Drop for CodePage {
        fn drop(&mut self) {
            use crate::memcalls::sys::{MEM_RELEASE, VirtualFree};
            unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
        }
    }

    fn own(offset: usize, len: usize) -> Vec<u8> {
        (offset..offset + len).map(|j| j as u8).collect()
    }

    fn patch_block(b: *mut u8, page: &CodePage) -> Block {
        let block = unsafe { Block::new(b, WINDOW) };
        block.allow_patches(true);
        block.set_image(page.image());
        block
    }

    fn patch(base: *mut u8, i: usize, address: u64, len: u32, on: u32, bytes: &[u8]) {
        let at = PATCH_AT + i * PATCH_LEN;
        put64(base, at, address);
        put32(base, at + 8, len);
        put32(base, at + 12, on);
        for j in 0..PATCH_BYTES {
            unsafe { base.add(at + 16 + j).write(bytes.get(j).copied().unwrap_or(0)) }
        }
    }

    fn patch_status(base: *mut u8, i: usize) -> u32 {
        get32(base, PATCH_STATUS_AT + 4 * i)
    }

    fn ms(t0: Instant, millis: u64) -> Instant {
        t0 + Duration::from_millis(millis)
    }

    #[test]
    fn a_wanted_patch_goes_in_and_the_original_comes_back_when_turned_off() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let block = patch_block(b, &page);
        let t0 = Instant::now();
        block.apply_patches(t0);
        patch(b, 0, page.at() + 0x10, 3, 1, &[0xAA, 0xBB, 0xCC]);
        put32(b, HEARTBEAT_AT, 1);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0xF, 5), [0x0F, 0xAA, 0xBB, 0xCC, 0x13]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE, "kept, not put in again");
        assert_eq!(patch_status(b, 1), PATCH_NEVER_TRIED);
        patch(b, 0, page.at() + 0x10, 3, 0, &[0xAA, 0xBB, 0xCC]);
        block.apply_patches(ms(t0, 300));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK);
        assert_eq!(page.bytes(0xF, 5), own(0xF, 5));
        block.apply_patches(ms(t0, 400));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK, "an off entry keeps its status");
    }

    #[test]
    fn a_stale_heartbeat_puts_the_original_back() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let block = patch_block(b, &page);
        patch(b, 0, page.at() + 0x40, 2, 1, &[0x90, 0x90]);
        put32(b, HEARTBEAT_AT, 7);
        let t0 = Instant::now();
        block.apply_patches(t0);
        block.apply_patches(ms(t0, 500));
        assert_eq!(patch_status(b, 0), PATCH_NEVER_TRIED, "a heartbeat not seen to change");
        assert_eq!(page.bytes(0x40, 2), own(0x40, 2));
        put32(b, HEARTBEAT_AT, 8);
        block.apply_patches(ms(t0, 600));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x40, 2), [0x90, 0x90]);
        block.apply_patches(ms(t0, 2500));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE, "1.9 s without a beat: still fresh");
        block.apply_patches(ms(t0, 2600));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK, "2 s without a beat: stale");
        assert_eq!(page.bytes(0x40, 2), own(0x40, 2));
        put32(b, HEARTBEAT_AT, 9);
        block.apply_patches(ms(t0, 2700));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE, "back in when the tool beats again");
        assert_eq!(page.bytes(0x40, 2), [0x90, 0x90]);
    }

    #[test]
    fn a_patch_is_refused_with_the_switch_off_outside_the_image_len_0_or_17_or_no_image() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let at = page.at();
        let block = unsafe { Block::new(b, WINDOW) };
        block.allow_patches(true);
        let t0 = Instant::now();
        block.apply_patches(t0);
        patch(b, 0, at + 0x80, 2, 1, &[0x90, 0x90]);
        put32(b, HEARTBEAT_AT, 1);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_REFUSED, "before the image is known");
        block.set_image(page.image());
        block.allow_patches(false);
        patch(b, 1, at - 1, 2, 1, &[0x90, 0x90]);
        patch(b, 2, at + 0xFFF, 2, 1, &[0x90, 0x90]);
        patch(b, 3, at + 0x80, 0, 1, &[]);
        patch(b, 4, at + 0x80, 17, 1, &[0x90; 16]);
        patch(b, 5, u64::MAX - 1, 4, 1, &[0x90; 4]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 0), PATCH_REFUSED, "with the switch off");
        assert_eq!(page.bytes(0, 0x1000), own(0, 0x1000));
        block.allow_patches(true);
        block.apply_patches(ms(t0, 300));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        for i in 1..6 {
            assert_eq!(patch_status(b, i), PATCH_REFUSED, "patch {i}");
        }
        assert_eq!(page.bytes(0x7F, 4), [0x7F, 0x90, 0x90, 0x82]);
        assert_eq!(page.bytes(0xFF0, 0x10), own(0xFF0, 0x10));
    }

    #[test]
    fn changing_an_entrys_bytes_restores_the_first_patch_before_applying_the_second() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let block = patch_block(b, &page);
        let t0 = Instant::now();
        block.apply_patches(t0);
        put32(b, HEARTBEAT_AT, 1);
        patch(b, 0, page.at() + 0x20, 4, 1, &[1, 2, 3, 4]);
        block.apply_patches(ms(t0, 100));
        assert_eq!(page.bytes(0x20, 6), [1, 2, 3, 4, 0x24, 0x25]);
        patch(b, 0, page.at() + 0x22, 4, 1, &[9, 9, 9, 9]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x20, 6), [0x20, 0x21, 9, 9, 9, 9]);
        patch(b, 0, page.at() + 0x22, 4, 1, &[8, 8, 8, 8]);
        block.apply_patches(ms(t0, 300));
        assert_eq!(page.bytes(0x20, 6), [0x20, 0x21, 8, 8, 8, 8]);
        patch(b, 0, page.at() + 0x22, 4, 0, &[]);
        block.apply_patches(ms(t0, 400));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK);
        assert_eq!(page.bytes(0x20, 6), own(0x20, 6), "the title's own bytes, all of them");
    }

    #[test]
    fn a_patch_over_another_entrys_patch_is_refused_and_both_off_leave_the_own_bytes() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let block = patch_block(b, &page);
        let t0 = Instant::now();
        block.apply_patches(t0);
        put32(b, HEARTBEAT_AT, 1);
        patch(b, 0, page.at() + 0x30, 4, 1, &[0x90; 4]);
        patch(b, 1, page.at() + 0x32, 4, 1, &[0xCC; 4]);
        patch(b, 2, page.at() + 0x30, 4, 1, &[0xCC; 4]);
        patch(b, 3, page.at() + 0x34, 2, 1, &[0xC3, 0xC3]);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(patch_status(b, 1), PATCH_REFUSED);
        assert_eq!(patch_status(b, 2), PATCH_REFUSED);
        assert_eq!(patch_status(b, 3), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x30, 6), [0x90, 0x90, 0x90, 0x90, 0xC3, 0xC3]);
        patch(b, 0, page.at() + 0x30, 4, 0, &[]);
        patch(b, 2, page.at() + 0x30, 4, 0, &[]);
        patch(b, 3, page.at() + 0x34, 2, 0, &[]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 1), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x30, 6), [0x30, 0x31, 0xCC, 0xCC, 0xCC, 0xCC]);
        block.apply_patches(ms(t0, 2200));
        assert_eq!(patch_status(b, 1), PATCH_PUT_BACK);
        assert_eq!(page.bytes(0x30, 6), own(0x30, 6), "the title's own bytes, all of them");
    }

    #[test]
    fn a_patch_across_two_pages_keeps_each_pages_protection() {
        use crate::memcalls::sys::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
            PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery,
        };
        let pages = unsafe {
            let pages =
                VirtualAlloc(std::ptr::null(), 0x2000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            assert!(!pages.is_null());
            let mut old = 0;
            assert_ne!(VirtualProtect(pages, 0x1000, PAGE_EXECUTE_READ, &mut old), 0);
            pages.cast::<u8>()
        };
        let protection = |at: *mut u8| {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            assert_ne!(unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) }, 0);
            info.Protect
        };
        let at = pages as u64 + 0xFFE;
        assert_eq!(swap_code(at, &[1, 2, 3, 4]), Some([0; PATCH_BYTES]));
        assert_eq!(unsafe { pages.add(0xFFF).read_volatile() }, 2);
        assert_eq!(protection(pages), PAGE_EXECUTE_READ);
        assert_eq!(protection(unsafe { pages.add(0x1000) }), PAGE_READWRITE);
        unsafe { VirtualFree(pages.cast(), 0, MEM_RELEASE) };
    }

    #[test]
    fn a_patch_on_a_page_execute_read_page_works_and_leaves_the_page_execute_read() {
        use crate::memcalls::sys::PAGE_EXECUTE_READ;
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        assert_eq!(page.protection(), PAGE_EXECUTE_READ);
        let block = patch_block(b, &page);
        let t0 = Instant::now();
        block.apply_patches(t0);
        put32(b, HEARTBEAT_AT, 1);
        patch(b, 0, page.at() + 0x100, 16, 1, &[0xCC; 16]);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x100, 16), [0xCC; 16]);
        assert_eq!(page.protection(), PAGE_EXECUTE_READ);
        patch(b, 0, page.at() + 0x100, 16, 0, &[]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK);
        assert_eq!(page.bytes(0x100, 16), own(0x100, 16));
        assert_eq!(page.protection(), PAGE_EXECUTE_READ);
    }

    #[test]
    fn a_patch_on_memory_that_is_not_there_fails_cleanly() {
        use crate::memcalls::sys::{
            MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };
        let mut buf = buffer();
        let b = base(&mut buf);
        let reserved =
            unsafe { VirtualAlloc(std::ptr::null(), 0x10000, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reserved.is_null());
        let at = reserved as u64;
        let block = unsafe { Block::new(b, WINDOW) };
        block.allow_patches(true);
        block.set_image(Some((at, at + 0x10000)));
        let t0 = Instant::now();
        block.apply_patches(t0);
        put32(b, HEARTBEAT_AT, 1);
        patch(b, 0, at + 0x100, 2, 1, &[0x90, 0x90]);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_FAILED);
        unsafe { VirtualFree(reserved, 0, MEM_RELEASE) };
    }

    #[test]
    fn an_odd_patch_seq_keeps_the_last_table() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let page = CodePage::new();
        let block = patch_block(b, &page);
        let t0 = Instant::now();
        block.apply_patches(t0);
        put32(b, HEARTBEAT_AT, 1);
        put32(b, PATCH_SEQ_AT, 2);
        patch(b, 0, page.at() + 0x200, 1, 1, &[0xC3]);
        block.apply_patches(ms(t0, 100));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        put32(b, PATCH_SEQ_AT, 3);
        patch(b, 0, page.at() + 0x200, 1, 0, &[]);
        block.apply_patches(ms(t0, 200));
        assert_eq!(patch_status(b, 0), PATCH_IN_PLACE);
        assert_eq!(page.bytes(0x200, 1), [0xC3]);
        put32(b, PATCH_SEQ_AT, 4);
        block.apply_patches(ms(t0, 300));
        assert_eq!(patch_status(b, 0), PATCH_PUT_BACK);
        assert_eq!(page.bytes(0x200, 1), own(0x200, 1));
    }

    #[test]
    fn a_good_shot_path_is_handed_on_once_per_request() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        assert_eq!(block.shot(), None, "no request yet");
        shot_request(b, 1, r"C:\shots\one.PNG");
        assert_eq!(block.shot(), Some(PathBuf::from(r"C:\shots\one.PNG")));
        assert_eq!(get32(b, SHOT_TAKEN_AT), 1);
        assert_eq!(block.shot(), None, "the same request is not taken twice");
        shot_request(b, 2, r"C:\shots\two.png");
        assert_eq!(block.shot(), Some(PathBuf::from(r"C:\shots\two.png")));
    }

    #[test]
    fn a_bad_shot_path_is_not_handed_on_but_shot_taken_follows() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        shot_request(b, 1, r"shots\relative.png");
        assert_eq!(block.shot(), None);
        assert_eq!(get32(b, SHOT_TAKEN_AT), 1);
        shot_request(b, 2, r"C:\shots\picture.bmp");
        assert_eq!(block.shot(), None);
        assert_eq!(get32(b, SHOT_TAKEN_AT), 2);
        shot_request(b, 3, "C:\\x.png");
        unsafe { b.add(SHOT_PATH_AT + 3).write(0xff) };
        assert_eq!(block.shot(), None);
        assert_eq!(get32(b, SHOT_TAKEN_AT), 3);
        let full = format!(r"C:\{}.png", "a".repeat(SHOT_PATH_LEN - 7));
        assert_eq!(full.len(), SHOT_PATH_LEN);
        for (j, byte) in full.bytes().enumerate() {
            unsafe { b.add(SHOT_PATH_AT + j).write(byte) };
        }
        put32(b, SHOT_REQUEST_AT, 4);
        assert_eq!(block.shot(), None);
        assert_eq!(get32(b, SHOT_TAKEN_AT), 4);
        let inside = format!(r"{}\shots\a.png", env!("CARGO_MANIFEST_DIR"));
        shot_request(b, 5, &inside);
        assert_eq!(block.shot(), None);
        assert_eq!(get32(b, SHOT_TAKEN_AT), 5);
    }

    #[test]
    fn frames_and_their_time_are_stored() {
        let mut buf = buffer();
        let b = base(&mut buf);
        let block = unsafe { Block::new(b, WINDOW) };
        block.presented_at(42, 1_700_000_000_000_000, 123_456);
        assert_eq!(block.u64_at(DRAWN_AT).load(Ordering::Relaxed), 123_456);
        assert_eq!(block.u64_at(FRAMES_AT).load(Ordering::Relaxed), 42);
        let micros = block.u64_at(FRAME_MICROS_AT).load(Ordering::Relaxed);
        assert_eq!(micros, 1_700_000_000_000_000);
    }

    #[test]
    fn the_same_name_opened_twice_gives_two_views_of_the_same_bytes() {
        let name = format!("leila-remote-test-{}", std::process::id());
        let first = Mapping::open(OsStr::new(&name)).expect("created");
        let second = Mapping::open(OsStr::new(&name)).expect("opened");
        assert_ne!(first.base(), second.base());
        put32(first.base(), PAD_AT, 0x1234_5678);
        assert_eq!(get32(second.base(), PAD_AT), 0x1234_5678);
        assert_eq!(get32(second.base(), SIZE - 4), 0, "zero-filled by the system");
    }
}
