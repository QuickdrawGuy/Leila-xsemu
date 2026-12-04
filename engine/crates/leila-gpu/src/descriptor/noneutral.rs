use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::View;

pub(crate) fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var("LEILA_NO_NEUTRAL").ok().as_deref()))
}

fn parse_mode(v: Option<&str>) -> u8 {
    match v.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

pub(crate) fn on() -> bool {
    mode() > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    Ready,
    Upload,
    Tiny,
    Kept,
    Zero,
    Null,
    Neutral,
}

impl Way {
    fn code(self) -> u64 {
        self as u64
    }

    fn of_code(code: u64) -> Way {
        [Way::Ready, Way::Upload, Way::Tiny, Way::Kept, Way::Zero, Way::Null, Way::Neutral]
            .get(code as usize)
            .copied()
            .unwrap_or(Way::Neutral)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Texture,
    Null,
    Structure,
    Multisampled,
    Target,
}

pub(crate) const CLASSES: usize = 5;

const UNKNOWN: u32 = 0;
const BUFFER: u32 = 1;
const TEXTURE2DMS: u32 = 6;
const TEXTURE2DMS_ARRAY: u32 = 7;
const STRUCTURE: u32 = 11;

pub(crate) fn class_of(null: bool, dimension: Option<u32>, fills: bool) -> Class {
    match dimension {
        Some(STRUCTURE) => Class::Structure,
        _ if null => Class::Null,
        Some(UNKNOWN | BUFFER) => Class::Null,
        Some(d) if d > STRUCTURE => Class::Null,
        Some(TEXTURE2DMS | TEXTURE2DMS_ARRAY) => Class::Multisampled,
        _ if !fills => Class::Target,
        _ => Class::Texture,
    }
}

pub(crate) fn class(view: &View) -> Class {
    match view {
        View::Shader(r, desc) => {
            let null = *r == 0;
            class_of(null, desc.map(|d| d[1]), !null && crate::resource::title_fills(*r as crate::object::This))
        }
        View::Placed(false, resource, desc) => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            class_of(address == 0, Some(desc[1]), crate::resource::placed_fills(resource))
        }
        _ => Class::Null,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unmade {
    Null,
    Structure,
    PlacedNotMade,
    Refused,
    NotAllowed,
}

const UNMADE: usize = 5;

pub(crate) fn unmade(why: Unmade) {
    COUNTS.unmade[why as usize].fetch_add(1, Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Before {
    Nothing,
    Same,
    Other { kept: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) ready: bool,
    pub(crate) upload: bool,
    pub(crate) before: Before,
}

pub(crate) fn decide(mode: u8, facts: Facts, tiny: impl FnOnce() -> bool, zero: impl FnOnce() -> bool) -> Way {
    if facts.ready {
        return Way::Ready;
    }
    if facts.before == Before::Same {
        return Way::Kept;
    }
    let kept = matches!(facts.before, Before::Other { kept: true });
    if mode == 0 {
        return if kept { Way::Kept } else { Way::Neutral };
    }
    if facts.upload {
        return Way::Upload;
    }
    if kept && mode == 1 {
        return Way::Kept;
    }
    if tiny() {
        return Way::Tiny;
    }
    if matches!(facts.before, Before::Other { .. }) {
        return Way::Kept;
    }
    if zero() {
        return Way::Zero;
    }
    Way::Neutral
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Later,
    AtOnce,
    ShowAfter,
    NewLater,
    Table,
}

const SITES: usize = 5;

pub(crate) struct Counters {
    pub(crate) written: [AtomicU64; SITES],
    pub(crate) ready: [AtomicU64; SITES],
    pub(crate) upload: AtomicU64,
    pub(crate) tiny: [AtomicU64; SITES],
    pub(crate) kept: [AtomicU64; SITES],
    pub(crate) zero: [AtomicU64; SITES],
    pub(crate) null: AtomicU64,
    pub(crate) neutral: [AtomicU64; SITES],
    pub(crate) neutral_read: AtomicU64,
    pub(crate) neutral_marked: AtomicU64,
    pub(crate) neutral_unmarked: AtomicU64,
    pub(crate) neutral_unknown: AtomicU64,
    pub(crate) again: AtomicU64,
    pub(crate) again_tiny: AtomicU64,
    pub(crate) other: [AtomicU64; CLASSES],
    pub(crate) other_null: AtomicU64,
    pub(crate) other_zero: AtomicU64,
    pub(crate) other_neutral: AtomicU64,
    pub(crate) unmade: [AtomicU64; UNMADE],
    pub(crate) tiny_made: AtomicU64,
    pub(crate) tiny_cached: AtomicU64,
    pub(crate) tiny_fresh: AtomicU64,
    pub(crate) tiny_zeros: AtomicU64,
    pub(crate) no_tiny: [AtomicU64; NO_TINY],
    pub(crate) zero_why: [AtomicU64; NO_TINY],
    pub(crate) upload_ns: AtomicU64,
    pub(crate) tiny_ns: AtomicU64,
    pub(crate) tiny_most_ns: AtomicU64,
}

pub(crate) static COUNTS: Counters = Counters {
    written: [const { AtomicU64::new(0) }; SITES],
    ready: [const { AtomicU64::new(0) }; SITES],
    upload: AtomicU64::new(0),
    tiny: [const { AtomicU64::new(0) }; SITES],
    kept: [const { AtomicU64::new(0) }; SITES],
    zero: [const { AtomicU64::new(0) }; SITES],
    null: AtomicU64::new(0),
    neutral: [const { AtomicU64::new(0) }; SITES],
    neutral_read: AtomicU64::new(0),
    neutral_marked: AtomicU64::new(0),
    neutral_unmarked: AtomicU64::new(0),
    neutral_unknown: AtomicU64::new(0),
    again: AtomicU64::new(0),
    again_tiny: AtomicU64::new(0),
    other: [const { AtomicU64::new(0) }; CLASSES],
    other_null: AtomicU64::new(0),
    other_zero: AtomicU64::new(0),
    other_neutral: AtomicU64::new(0),
    unmade: [const { AtomicU64::new(0) }; UNMADE],
    tiny_made: AtomicU64::new(0),
    tiny_cached: AtomicU64::new(0),
    tiny_fresh: AtomicU64::new(0),
    tiny_zeros: AtomicU64::new(0),
    no_tiny: [const { AtomicU64::new(0) }; NO_TINY],
    zero_why: [const { AtomicU64::new(0) }; NO_TINY],
    upload_ns: AtomicU64::new(0),
    tiny_ns: AtomicU64::new(0),
    tiny_most_ns: AtomicU64::new(0),
};

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub(crate) fn count(site: Site, class: Class, way: Way, index: Option<u32>, read: bool) {
    START.get_or_init(std::time::Instant::now);
    let s = site as usize;
    let c = &COUNTS;
    if class != Class::Texture {
        if matches!(way, Way::Ready | Way::Upload | Way::Kept) {
            return;
        }
        c.other[class as usize].fetch_add(1, Relaxed);
        match way {
            Way::Null => c.other_null.fetch_add(1, Relaxed),
            Way::Zero => c.other_zero.fetch_add(1, Relaxed),
            Way::Neutral => {
                if read {
                    c.neutral_read.fetch_add(1, Relaxed);
                }
                if let Some(index) = index {
                    watch(index);
                }
                c.other_neutral.fetch_add(1, Relaxed)
            }
            _ => 0,
        };
        return;
    }
    c.written[s].fetch_add(1, Relaxed);
    match way {
        Way::Ready => c.ready[s].fetch_add(1, Relaxed),
        Way::Upload => c.upload.fetch_add(1, Relaxed),
        Way::Tiny => c.tiny[s].fetch_add(1, Relaxed),
        Way::Kept => c.kept[s].fetch_add(1, Relaxed),
        Way::Zero => c.zero[s].fetch_add(1, Relaxed),
        Way::Null => c.null.fetch_add(1, Relaxed),
        Way::Neutral => {
            if read {
                c.neutral_read.fetch_add(1, Relaxed);
            }
            if let Some(index) = index {
                watch(index);
            }
            c.neutral[s].fetch_add(1, Relaxed)
        }
    };
}

pub(crate) fn stand_word(raw: usize, way: Way) -> u64 {
    (raw as u64 & !7) | way.code()
}

pub(crate) fn stand_way(word: u64, raw: usize) -> Option<Way> {
    (word != 0 && word & !7 == raw as u64 & !7).then(|| Way::of_code(word & 7))
}

pub(crate) fn again(was: Way) -> bool {
    COUNTS.again.fetch_add(1, Relaxed);
    matches!(was, Way::Tiny | Way::Zero | Way::Neutral | Way::Null)
}

pub(crate) static LET_GO: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Showed {
    Nothing,
    Neutral,
    Unmade,
    OtherDimension,
    OtherTexture,
}

static SHOWED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn showed(what: Showed) {
    SHOWED[what as usize].fetch_add(1, Relaxed);
}

static WATCHED: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());
const MOST_WATCHED: usize = 1 << 16;

fn watch(index: u32) {
    let mut w = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    if w.len() < MOST_WATCHED {
        w.push((index, crate::frame::current()));
    } else {
        COUNTS.neutral_unknown.fetch_add(1, Relaxed);
    }
}

fn ask_marks(now: u64, settle: u64) {
    let asked: Vec<(u32, u64)> = {
        let mut w = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
        let (old, young): (Vec<_>, Vec<_>) = w.drain(..).partition(|&(_, f)| f + settle <= now);
        *w = young;
        old
    };
    for (index, from) in asked {
        let counter = match crate::sampled::sampled_since(index, from) {
            Some(true) => &COUNTS.neutral_marked,
            Some(false) => &COUNTS.neutral_unmarked,
            None => &COUNTS.neutral_unknown,
        };
        counter.fetch_add(1, Relaxed);
    }
}

pub(crate) fn tick() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame < last + 600 || LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    ask_marks(frame, 60);
    report();
}

fn sum(a: &[AtomicU64]) -> u64 {
    a.iter().map(|n| n.load(Relaxed)).sum()
}

pub(crate) fn verdict(read: u64, unchecked: u64) -> String {
    match (read, unchecked) {
        (0, 0) => "CLEAN".to_owned(),
        (0, n) => format!("UNCHECKED: {n} title slots showed the stand-in, the marks could not say if a draw read them (LEILA_SAMPLED_MARKS=1 tells)"),
        (n, _) => format!("{n} slots showed the stand-in where a draw read them"),
    }
}

fn report() {
    let c = &COUNTS;
    let each = |a: &[AtomicU64; SITES]| a.each_ref().map(|n| n.load(Relaxed));
    let read = c.neutral_read.load(Relaxed) + c.neutral_marked.load(Relaxed);
    let unchecked = c.neutral_unknown.load(Relaxed);
    let minutes = START.get().map_or(0.0, |s| s.elapsed().as_secs_f64() / 60.0).max(1.0 / 60.0);
    let made = c.tiny_made.load(Relaxed);
    tracing::info!(
        "textures meanwhile (LEILA_NO_NEUTRAL={}), since the start: {}; texture slots (a texture the title fills, sampled) written {} ({:?} by site: later, at once, shown after, new later, table), ready at once {}, (a) made after their upload in the reading draw's list {}, (b) tiny copies of the right texture {} ({:?}; {} made, {} found made, {} of them checked this frame already; {} of all-zero memory), (c) kept what they showed {} ({:?}), (z) zero copies {} ({:?}; the right one unreadable: {:?}), null {}; neutral shown {} ({:?}; of title slots, what they showed: {:?} nothing, the neutral texture already, a texture not of a record, another dimension or a buffer, another texture), neutral shown and read by a draw {} (declared by its table) + {} (marked by a shader since, at most; {} not marked, {} the marks could not say); looks again at a slot whose stand-in stood {} (not counted above; {} tiny copies made again); neutral as their texture was let go {} (not read); not textures to sample, their own: written {:?} (-, the title's null views, ray-tracing structures without a host structure, multisampled, targets), shown null {}, a zero copy {}, neutral {}; why the host made no view: {:?} (null, structure, placed texture not made, host refused or put off, view the host does not allow); no tiny copy: {:?} (not a texture, dimension, layout, XOR, format, slices, too big, unmapped, zeros, not made, no view D3D12 takes); stand-in views refused (checked before writing: format, dimension, cube, slices) {}; cost: tiny copies made {:.0} a minute, (a) {:.1} ms, (b) {:.1} ms, the longest (b) {} us",
        mode(),
        verdict(read, unchecked),
        sum(&c.written),
        each(&c.written),
        sum(&c.ready),
        c.upload.load(Relaxed),
        sum(&c.tiny),
        each(&c.tiny),
        made,
        c.tiny_cached.load(Relaxed),
        c.tiny_fresh.load(Relaxed),
        c.tiny_zeros.load(Relaxed),
        sum(&c.kept),
        each(&c.kept),
        sum(&c.zero),
        each(&c.zero),
        c.zero_why.each_ref().map(|n| n.load(Relaxed)),
        c.null.load(Relaxed),
        sum(&c.neutral),
        each(&c.neutral),
        SHOWED.each_ref().map(|n| n.load(Relaxed)),
        c.neutral_read.load(Relaxed),
        c.neutral_marked.load(Relaxed),
        c.neutral_unmarked.load(Relaxed),
        unchecked,
        c.again.load(Relaxed),
        c.again_tiny.load(Relaxed),
        LET_GO.load(Relaxed),
        c.other.each_ref().map(|n| n.load(Relaxed)),
        c.other_null.load(Relaxed),
        c.other_zero.load(Relaxed),
        c.other_neutral.load(Relaxed),
        c.unmade.each_ref().map(|n| n.load(Relaxed)),
        c.no_tiny.each_ref().map(|n| n.load(Relaxed)),
        REFUSED_VIEWS.load(Relaxed),
        made as f64 / minutes,
        c.upload_ns.load(Relaxed) as f64 / 1e6,
        c.tiny_ns.load(Relaxed) as f64 / 1e6,
        c.tiny_most_ns.load(Relaxed) / 1000,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoTiny {
    NotTexture,
    Dimension,
    Layout,
    Xor,
    Format,
    Slices,
    TooBig,
    Unmapped,
    #[allow(dead_code)]
    Zeros,
    NotMade,
    View,
}

const NO_TINY: usize = 11;

pub(crate) const TINY_TEXELS: u32 = 16;
pub(crate) const MOST_SLICES: u32 = 256;
const MOST_READ: u64 = 1 << 20;
const MOST_GATHER: u64 = 4 << 20;

#[cfg(test)]
pub(crate) fn tiny_level(width: u32, height: u32, mips: u32) -> u32 {
    tiny_level_of(width, height, 1, mips)
}

pub(crate) fn tiny_level_of(width: u32, height: u32, depth: u32, mips: u32) -> u32 {
    let last = mips.max(1) - 1;
    let fits = |l: u32| [width, height, depth].iter().all(|&s| (s >> l).max(1) <= TINY_TEXELS);
    (0..=last).find(|&l| fits(l)).unwrap_or(last)
}

const TEXTURE1D: u32 = 2;
const TEXTURE1D_ARRAY: u32 = 3;
const TEXTURE2D: u32 = 4;
const TEXTURE2D_ARRAY: u32 = 5;
const TEXTURE3D: u32 = 8;
const TEXTURECUBE: u32 = 9;
const TEXTURECUBE_ARRAY: u32 = 10;

pub(crate) fn tiny_slices(dimension: u32, first: u32, count: u32, slices: u32) -> Result<(u32, u32), NoTiny> {
    let (first, count) = match dimension {
        TEXTURE2D => (0, 1),
        TEXTURE2D_ARRAY => (first, count.min(slices.saturating_sub(first))),
        TEXTURECUBE => (0, 6),
        TEXTURECUBE_ARRAY => (first, count.saturating_mul(6).min(slices.saturating_sub(first))),
        _ => return Err(NoTiny::Dimension),
    };
    if count == 0 || first + count > slices {
        return Err(NoTiny::Slices);
    }
    if count > MOST_SLICES || (dimension == TEXTURECUBE_ARRAY && !count.is_multiple_of(6)) {
        return Err(NoTiny::Slices);
    }
    Ok((first, count))
}

pub(crate) fn gather(
    layout: &leila_formats::texture::Layout,
    level: u32,
    first: u32,
    count: u32,
    mut read: impl FnMut(u64, &mut [u8]) -> bool,
) -> Result<Vec<u8>, NoTiny> {
    let m = *layout.mips.get(level as usize).ok_or(NoTiny::Layout)?;
    let eb = layout.desc.element_bytes as usize;
    let elements = m.width as usize * m.height as usize;
    let plane = elements * eb;
    let mut out = vec![0u8; plane * count as usize];
    let mut offsets = Vec::with_capacity(elements);
    let mut span = Vec::new();
    let mut total = 0u64;
    for s in 0..count {
        offsets.clear();
        for y in 0..m.height {
            for x in 0..m.width {
                let at = layout.offset(level, x, y, first + s).map_err(|e| match e {
                    leila_formats::texture::Error::Unsupported => NoTiny::Xor,
                    _ => NoTiny::Layout,
                })?;
                offsets.push(at);
            }
        }
        let lo = offsets.iter().copied().min().ok_or(NoTiny::Layout)?;
        let hi = offsets.iter().copied().max().ok_or(NoTiny::Layout)? + eb as u64;
        total += hi - lo;
        if hi - lo > MOST_READ || total > MOST_GATHER {
            return Err(NoTiny::TooBig);
        }
        span.clear();
        span.resize((hi - lo) as usize, 0);
        if !read(lo, &mut span) {
            return Err(NoTiny::Unmapped);
        }
        let out = &mut out[s as usize * plane..(s as usize + 1) * plane];
        for (i, &at) in offsets.iter().enumerate() {
            let at = (at - lo) as usize;
            out[i * eb..(i + 1) * eb].copy_from_slice(&span[at..at + eb]);
        }
    }
    Ok(out)
}

fn view_words(view: &View) -> Result<(crate::object::This, [u32; 10]), NoTiny> {
    match view {
        View::Shader(r, Some(words)) if *r != 0 => Ok((*r as crate::object::This, *words)),
        View::Shader(r, None) if *r != 0 => {
            let this = *r as crate::object::This;
            Ok((this, crate::resource::own_view_words(this).ok_or(NoTiny::NotTexture)?))
        }
        View::Placed(false, resource, desc) if resource[0] != 1 => {
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let this = crate::resource::texture_at(address, resource).ok_or(NoTiny::NotTexture)?;
            Ok((this, desc[..10].try_into().map_err(|_| NoTiny::NotTexture)?))
        }
        _ => Err(NoTiny::NotTexture),
    }
}

type Key = (u64, [u32; 4], u32, u32, u32);
static CACHE: Mutex<Option<std::collections::HashMap<Key, (ID3D12Resource, u64, u64)>>> = Mutex::new(None);
static CACHE_ORDER: Mutex<std::collections::VecDeque<Key>> = Mutex::new(std::collections::VecDeque::new());
const CACHE_MOST: usize = 512;

pub(crate) fn tiny_view(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<ID3D12Resource, NoTiny> {
    let began = std::time::Instant::now();
    let made = make_tiny(view, at);
    let ns = began.elapsed().as_nanos() as u64;
    COUNTS.tiny_ns.fetch_add(ns, Relaxed);
    COUNTS.tiny_most_ns.fetch_max(ns, Relaxed);
    if let Err(why) = made {
        COUNTS.no_tiny[why as usize].fetch_add(1, Relaxed);
    }
    made
}

fn make_tiny(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Result<ID3D12Resource, NoTiny> {
    use leila_formats::texture::Dimension;
    let (this, words) = view_words(view)?;
    let dimension = words[1];
    let volume = dimension == TEXTURE3D;
    if !volume && !matches!(dimension, TEXTURE2D | TEXTURE2D_ARRAY | TEXTURECUBE | TEXTURECUBE_ARRAY) {
        return Err(NoTiny::Dimension);
    }
    let (layout, memory, _) = crate::resource::title_texture(this).ok_or(NoTiny::Layout)?;
    let want = if volume { Dimension::Tex3d } else { Dimension::Tex2d };
    if layout.desc.samples != 1 || layout.desc.dimension != want {
        return Err(NoTiny::Layout);
    }
    let xor = layout.desc.swizzle.xor();
    if !layout.addressable() {
        return Err(if xor { NoTiny::Xor } else { NoTiny::Layout });
    }
    let format = crate::resource::pc_format(words[0]);
    let element = (u64::from(layout.desc.element_bytes), u64::from(layout.desc.block));
    if format == 0 || format > 99 || crate::resource::element(format) != Some(element) {
        return Err(NoTiny::Format);
    }
    if !stand_in_format_ok(format) {
        return Err(NoTiny::Format);
    }
    let depth = if volume { layout.desc.depth } else { 1 };
    let level = tiny_level_of(layout.desc.width, layout.desc.height, depth, layout.desc.mips);
    let m = *layout.mips.get(level as usize).ok_or(NoTiny::Layout)?;
    let (first, count) = if volume { (0, m.depth) } else { tiny_slices(dimension, words[6], words[7], layout.slices)? };
    let key: Key = (memory as u64, [layout.desc.width, layout.desc.height, layout.desc.mips, layout.slices], format, first, count);
    let width = m.width * layout.desc.block;
    let height = m.height * layout.desc.block;
    let host = crate::host::host().ok_or(NoTiny::NotMade)?;
    let frame = crate::frame::current();
    let fresh = {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.as_ref().and_then(|c| c.get(&key)).filter(|(_, _, f)| *f == frame).map(|(t, _, _)| t.clone())
    };
    if let Some(tiny) = fresh {
        COUNTS.tiny_cached.fetch_add(1, Relaxed);
        COUNTS.tiny_fresh.fetch_add(1, Relaxed);
        return if stand_in_view(&host.device, &tiny, dimension, format, words[2], at) { Ok(tiny) } else { Err(NoTiny::View) };
    }
    let eb = layout.desc.element_bytes as usize;
    let row = m.width as usize * eb;
    let plane = row * m.height as usize;
    let whole = if layout.slices == 1 { layout.bytes_from(level) } else { layout.size };
    let linear = if !xor && !volume && !layout.thick && whole <= MOST_READ {
        let read = whole as usize;
        if crate::texture::mapped_bytes(memory as *const u8, read) < read as u64 {
            return Err(NoTiny::Unmapped);
        }
        let mut tiled = vec![0u8; read];
        if !crate::host::read_into(memory as *const u8, &mut tiled) {
            return Err(NoTiny::Unmapped);
        }
        let mut linear = vec![0u8; plane * count as usize];
        for s in 0..count {
            let out = &mut linear[s as usize * plane..(s as usize + 1) * plane];
            layout.detile(&tiled, level, first + s, out, row, plane).map_err(|_| NoTiny::Layout)?;
        }
        linear
    } else {
        gather(&layout, level, first, count, |offset, bytes| {
            let at = (memory as *const u8).wrapping_add(offset as usize);
            crate::texture::mapped_bytes(at, bytes.len()) >= bytes.len() as u64 && crate::host::read_into(at, bytes)
        })?
    };
    if linear.iter().all(|&b| b == 0) {
        COUNTS.tiny_zeros.fetch_add(1, Relaxed);
    }
    let digest = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        linear.hash(&mut h);
        h.finish()
    };
    let cached = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.as_mut().and_then(|c| c.get_mut(&key)).filter(|(_, d, _)| *d == digest).map(|entry| {
            entry.2 = frame;
            entry.0.clone()
        })
    };
    let tiny = match cached {
        Some(t) => {
            COUNTS.tiny_cached.fetch_add(1, Relaxed);
            t
        }
        None => {
            let shape = if volume { Shape::Volume } else { Shape::Flat };
            let t = cpu_texture(&host.device, shape, width, height, count, format, &linear, row, plane).ok_or(NoTiny::NotMade)?;
            COUNTS.tiny_made.fetch_add(1, Relaxed);
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let cache = cache.get_or_insert_with(Default::default);
            if cache.insert(key, (t.clone(), digest, frame)).is_none() {
                let mut order = CACHE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                order.push_back(key);
                while order.len() > CACHE_MOST {
                    if let Some(old) = order.pop_front() {
                        cache.remove(&old);
                    }
                }
            }
            t
        }
    };
    if stand_in_view(&host.device, &tiny, dimension, format, words[2], at) { Ok(tiny) } else { Err(NoTiny::View) }
}

static ZEROS: Mutex<Option<std::collections::HashMap<(u32, u32), ID3D12Resource>>> = Mutex::new(None);

pub(crate) fn zero_shape(dimension: u32) -> Option<(Shape, u32)> {
    Some(match dimension {
        TEXTURE1D | TEXTURE1D_ARRAY => (Shape::Line, 1),
        TEXTURE2D | TEXTURE2D_ARRAY => (Shape::Flat, 1),
        TEXTURECUBE | TEXTURECUBE_ARRAY => (Shape::Flat, 6),
        TEXTURE3D => (Shape::Volume, 1),
        _ => return None,
    })
}

pub(crate) fn zero_view(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    let words = match view {
        View::Shader(_, Some(words)) => *words,
        View::Shader(r, None) if *r != 0 => crate::resource::own_view_words(*r as crate::object::This)?,
        View::Placed(false, resource, desc) if resource[0] != 1 => desc[..10].try_into().ok()?,
        _ => return None,
    };
    let dimension = words[1];
    let format = crate::resource::pc_format(words[0]);
    zero_shape(dimension)?;
    let host = crate::host::host()?;
    let made = {
        let zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
        zeros.as_ref().and_then(|z| z.get(&(format, dimension))).cloned()
    };
    let zero = match made {
        Some(z) => z,
        None => {
            let z = zero_texture(&host.device, &words)?;
            let mut zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
            zeros.get_or_insert_with(Default::default).entry((format, dimension)).or_insert(z).clone()
        }
    };
    stand_in_view(&host.device, &zero, dimension, format, words[2], at).then_some(zero)
}

pub(crate) fn zero_texture(device: &ID3D12Device, words: &[u32; 10]) -> Option<ID3D12Resource> {
    let dimension = words[1];
    let (shape, count) = zero_shape(dimension)?;
    let format = crate::resource::pc_format(words[0]);
    let (bytes, block) = crate::resource::element(format)?;
    if !stand_in_format_ok(format) {
        return None;
    }
    let side = block as u32;
    let height = if shape == Shape::Line { 1 } else { side };
    let width = if matches!(format, 68 | 69) { 2 } else { side };
    let row = bytes as usize * (width / side) as usize;
    let linear = vec![0u8; row * height.div_ceil(side) as usize * count as usize];
    let plane = row * height.div_ceil(side) as usize;
    let own = crate::resource::family(format);
    cpu_texture(device, shape, width, height, count, own, &linear, row, plane)
        .or_else(|| cpu_texture(device, shape, width, height, count, format, &linear, row, plane))
}

pub(crate) fn stand_in_format_ok(format: u32) -> bool {
    format != 0
        && format <= 115
        && crate::resource::element(format).is_some()
        && !crate::resource::DEPTH_FORMATS.iter().any(|&(typed, _)| typed == format)
        && !matches!(format, 19..=22 | 44..=47)
}

pub(crate) static REFUSED_VIEWS: AtomicU64 = AtomicU64::new(0);

fn format_support(device: &ID3D12Device, format: u32) -> u32 {
    const UNASKED: u32 = u32::MAX;
    static SUPPORT: [std::sync::atomic::AtomicU32; 192] = [const { std::sync::atomic::AtomicU32::new(UNASKED) }; 192];
    let Some(slot) = SUPPORT.get(format as usize) else { return 0 };
    let known = slot.load(Relaxed);
    if known != UNASKED {
        return known;
    }
    let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(format as i32), ..Default::default() };
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            std::ptr::from_mut(&mut data).cast(),
            std::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
        )
    };
    let support = if asked.is_ok() { data.Support1.0 as u32 } else { 0 };
    slot.store(support, Relaxed);
    support
}

pub(crate) fn mapping_ok(mapping: u32) -> bool {
    mapping >> 12 == 1 && (0..4).all(|c| (mapping >> (3 * c)) & 7 <= 5)
}

pub(crate) fn stand_in_srv(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    dimension: u32,
    format: u32,
    mapping: u32,
) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    const TEX1D: u32 = 0x10;
    const TEX2D: u32 = 0x20;
    const TEX3D: u32 = 0x40;
    const CUBE: u32 = 0x80;
    const SHADER_LOAD: u32 = 0x100;
    if !stand_in_format_ok(format) {
        return None;
    }
    let own = desc.Format.0 as u32;
    if own != format && own != crate::resource::family(format) {
        return None;
    }
    if matches!(own, 19..=22 | 44..=47) || desc.SampleDesc.Count != 1 || desc.MipLevels < 1 {
        return None;
    }
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize) };
    let (needs, wants) = match dimension {
        TEXTURE1D | TEXTURE1D_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, TEX1D),
        TEXTURE2D | TEXTURE2D_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, TEX2D),
        TEXTURE3D => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, TEX3D),
        TEXTURECUBE | TEXTURECUBE_ARRAY => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, CUBE),
        _ => return None,
    };
    if desc.Dimension != needs || slices == 0 {
        return None;
    }
    if wants == CUBE && (desc.Width != u64::from(desc.Height) || slices < 6 || !slices.is_multiple_of(6)) {
        return None;
    }
    if format_support(device, format) & (wants | SHADER_LOAD) != wants | SHADER_LOAD {
        return None;
    }
    let mapping = if mapping_ok(mapping) { mapping } else { 0 };
    Some(tiny_srv(dimension, format, mapping, slices))
}

pub(crate) fn stand_in_view(
    device: &ID3D12Device,
    texture: &ID3D12Resource,
    dimension: u32,
    format: u32,
    mapping: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let desc = unsafe { texture.GetDesc() };
    let Some(srv) = stand_in_srv(device, &desc, dimension, format, mapping) else {
        REFUSED_VIEWS.fetch_add(1, Relaxed);
        return false;
    };
    unsafe { device.CreateShaderResourceView(texture, Some(&srv), at) };
    true
}

pub(crate) fn tiny_srv(dimension: u32, format: u32, mapping: u32, count: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let (view_dimension, anonymous) = match dimension {
        TEXTURE1D => (
            D3D12_SRV_DIMENSION_TEXTURE1D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MipLevels: 1, ..Default::default() } },
        ),
        TEXTURE1D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MipLevels: 1, ArraySize: count, ..Default::default() },
            },
        ),
        TEXTURE2D => (
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        ),
        TEXTURE2D_ARRAY => (
            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: count, ..Default::default() },
            },
        ),
        TEXTURE3D => (
            D3D12_SRV_DIMENSION_TEXTURE3D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() } },
        ),
        TEXTURECUBE => (
            D3D12_SRV_DIMENSION_TEXTURECUBE,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MipLevels: 1, ..Default::default() } },
        ),
        _ => (
            D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MipLevels: 1, NumCubes: count / 6, ..Default::default() },
            },
        ),
    };
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: view_dimension,
        Shader4ComponentMapping: if mapping == 0 { D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING } else { mapping },
        Anonymous: anonymous,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Flat,
    Volume,
    Line,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cpu_texture(
    device: &ID3D12Device,
    shape: Shape,
    width: u32,
    height: u32,
    count: u32,
    format: u32,
    linear: &[u8],
    row: usize,
    plane: usize,
) -> Option<ID3D12Resource> {
    if matches!(format, 19..=22 | 44..=47) {
        return None;
    }
    let wants = match shape {
        Shape::Line => 0x10,
        Shape::Flat => 0x20,
        Shape::Volume => 0x40,
    };
    let (block_width, block_height) = match format {
        68 | 69 => (2, 1),
        f => crate::resource::element(f).map_or((1, 1), |(_, b)| (b as u32, b as u32)),
    };
    if matches!(format, 5..=8)
        || format_support(device, format) & wants == 0
        || !width.max(1).is_multiple_of(block_width)
        || (shape != Shape::Line && !height.max(1).is_multiple_of(block_height))
    {
        return None;
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        ..Default::default()
    };
    let (dimension, height) = match shape {
        Shape::Flat => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, height.max(1)),
        Shape::Volume => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, height.max(1)),
        Shape::Line => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1),
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: dimension,
        Width: u64::from(width.max(1)),
        Height: height,
        DepthOrArraySize: u16::try_from(count.max(1)).ok()?,
        MipLevels: 1,
        Format: DXGI_FORMAT(format as i32),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = placed(device, &heap, &desc);
    unsafe {
        if made.is_none() {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
                .ok()?;
        }
        let made = made?;
        let none = D3D12_RANGE { Begin: 0, End: 0 };
        let (subresources, each) = if shape == Shape::Volume { (1, plane * count as usize) } else { (count, plane) };
        for s in 0..subresources {
            let bytes = linear.get(s as usize * each..(s as usize + 1) * each)?;
            made.Map(s, Some(&none), None).ok()?;
            let written = made.WriteToSubresource(s, None, bytes.as_ptr().cast(), row as u32, plane as u32);
            made.Unmap(s, None);
            written.ok()?;
        }
        Some(made)
    }
}

const HEAP_BYTES: u64 = 4 << 20;

static HEAP: Mutex<Option<(ID3D12Heap, u64, usize)>> = Mutex::new(None);

fn placed(device: &ID3D12Device, heap: &D3D12_HEAP_PROPERTIES, desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
    let mut desc = *desc;
    desc.Alignment = u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT);
    unsafe {
        let info = device.GetResourceAllocationInfo(0, &[desc]);
        if info.Alignment != desc.Alignment || info.SizeInBytes > 64 << 10 {
            return None;
        }
        let size = info.SizeInBytes.next_multiple_of(desc.Alignment);
        let mut held = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        let on = device.as_raw() as usize;
        if held.as_ref().is_none_or(|&(_, used, of)| of != on || used + size > HEAP_BYTES) {
            let mut made: Option<ID3D12Heap> = None;
            device
                .CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: HEAP_BYTES,
                        Properties: *heap,
                        Alignment: 0,
                        Flags: D3D12_HEAP_FLAG_DENY_BUFFERS | D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES,
                    },
                    &mut made,
                )
                .ok()?;
            *held = Some((made?, 0, on));
        }
        let (h, used, _) = held.as_ref()?;
        let (h, at): (ID3D12Heap, u64) = (h.clone(), *used);
        let mut made: Option<ID3D12Resource> = None;
        device.CreatePlacedResource(&h, at, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).ok()?;
        if let Some((_, used, _)) = held.as_mut() {
            *used += size;
        }
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_one_and_two_only() {
        assert_eq!(parse_mode(None), 0);
        assert_eq!(parse_mode(Some("0")), 0);
        assert_eq!(parse_mode(Some("1")), 1);
        assert_eq!(parse_mode(Some(" 2 ")), 2);
        assert_eq!(parse_mode(Some("yes")), 0);
    }

    fn facts(ready: bool, upload: bool, before: Before) -> Facts {
        Facts { ready, upload, before }
    }

    #[test]
    fn off_nothing_changes() {
        let never = || -> bool { panic!("no tiny or zero copy while off") };
        assert_eq!(decide(0, facts(true, false, Before::Nothing), never, never), Way::Ready);
        assert_eq!(decide(0, facts(false, false, Before::Nothing), never, never), Way::Neutral);
        assert_eq!(decide(0, facts(false, false, Before::Other { kept: true }), never, never), Way::Kept);
        assert_eq!(decide(0, facts(false, false, Before::Other { kept: false }), never, never), Way::Neutral);
        assert_eq!(decide(0, facts(false, false, Before::Same), never, never), Way::Kept);
    }

    #[test]
    fn on_upload_then_tiny_then_kept() {
        for mode in [1, 2] {
            let never = || -> bool { panic!("no tiny copy needed") };
            assert_eq!(decide(mode, facts(true, true, Before::Nothing), never, never), Way::Ready);
            assert_eq!(decide(mode, facts(false, true, Before::Nothing), never, never), Way::Upload);
            assert_eq!(decide(mode, facts(false, true, Before::Other { kept: false }), never, never), Way::Upload);
            assert_eq!(decide(mode, facts(false, true, Before::Same), never, never), Way::Kept);
            assert_eq!(decide(mode, facts(false, false, Before::Nothing), || true, never), Way::Tiny);
            assert_eq!(decide(mode, facts(false, false, Before::Nothing), || false, || false), Way::Neutral);
            assert_eq!(decide(mode, facts(false, false, Before::Nothing), || false, || true), Way::Zero);
            assert_eq!(decide(mode, facts(false, false, Before::Other { kept: false }), || true, never), Way::Tiny);
            assert_eq!(decide(mode, facts(false, false, Before::Other { kept: false }), || false, never), Way::Kept);
        }
        assert_eq!(decide(1, facts(false, false, Before::Other { kept: true }), || panic!(), || panic!()), Way::Kept);
        assert_eq!(decide(2, facts(false, false, Before::Other { kept: true }), || true, || panic!()), Way::Tiny);
        assert_eq!(decide(2, facts(false, false, Before::Other { kept: true }), || false, || panic!()), Way::Kept);
    }

    #[test]
    fn neutral_only_when_nothing_else() {
        for mode in [1, 2] {
            for ready in [false, true] {
                for upload in [false, true] {
                    for before in [Before::Nothing, Before::Same, Before::Other { kept: false }, Before::Other { kept: true }] {
                        for tiny in [false, true] {
                            let way = decide(mode, facts(ready, upload, before), || tiny, || false);
                            let neutral = !ready && !upload && before == Before::Nothing && !tiny;
                            assert_eq!(way == Way::Neutral, neutral, "{mode} {ready} {upload} {before:?} {tiny}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_tiny_level_is_at_most_sixteen_a_side() {
        assert_eq!(tiny_level(1024, 1024, 11), 6);
        assert_eq!(tiny_level(1024, 512, 11), 6);
        assert_eq!(tiny_level(16, 16, 5), 0);
        assert_eq!(tiny_level(2048, 64, 12), 7);
        assert_eq!(tiny_level(1024, 1024, 3), 2);
        assert_eq!(tiny_level(1, 1, 0), 0);
    }

    #[test]
    fn tiny_slices_by_dimension() {
        assert_eq!(tiny_slices(TEXTURE2D, 3, 7, 1), Ok((0, 1)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 2, 3, 8), Ok((2, 3)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 0, u32::MAX, 4), Ok((0, 4)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 0, 64, 64), Ok((0, 64)));
        assert_eq!(tiny_slices(TEXTURE2D_ARRAY, 0, 300, 300), Err(NoTiny::Slices));
        assert_eq!(tiny_slices(TEXTURECUBE, 0, 0, 6), Ok((0, 6)));
        assert_eq!(tiny_slices(TEXTURECUBE, 0, 0, 1), Err(NoTiny::Slices));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 6, 2, 18), Ok((6, 12)));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 0, 4, 24), Ok((0, 24)));
        assert_eq!(tiny_slices(TEXTURECUBE_ARRAY, 0, 2, 9), Err(NoTiny::Slices));
        assert_eq!(tiny_slices(8, 0, 1, 1), Err(NoTiny::Dimension));
    }

    #[test]
    fn the_tiny_level_of_a_volume() {
        assert_eq!(tiny_level_of(64, 64, 64, 7), 2);
        assert_eq!(tiny_level_of(16, 16, 128, 8), 3);
        assert_eq!(tiny_level_of(16, 16, 1, 5), 0);
    }

    #[test]
    fn what_a_view_the_host_could_not_make_is() {
        assert_eq!(class_of(false, Some(TEXTURE2D), true), Class::Texture);
        assert_eq!(class_of(false, Some(TEXTURECUBE_ARRAY), true), Class::Texture);
        assert_eq!(class_of(false, Some(TEXTURE3D), true), Class::Texture);
        assert_eq!(class_of(false, None, true), Class::Texture);
        assert_eq!(class_of(true, Some(TEXTURE2D), false), Class::Null);
        assert_eq!(class_of(true, Some(TEXTURECUBE), false), Class::Null);
        assert_eq!(class_of(true, None, false), Class::Null);
        assert_eq!(class_of(true, Some(STRUCTURE), false), Class::Structure);
        assert_eq!(class_of(false, Some(STRUCTURE), false), Class::Structure);
        assert_eq!(class_of(false, Some(BUFFER), true), Class::Null);
        assert_eq!(class_of(false, Some(UNKNOWN), true), Class::Null);
        assert_eq!(class_of(false, Some(12), true), Class::Null);
        assert_eq!(class_of(false, Some(TEXTURE2DMS), false), Class::Multisampled);
        assert_eq!(class_of(false, Some(TEXTURE2DMS_ARRAY), true), Class::Multisampled);
        assert_eq!(class_of(false, Some(TEXTURE2D), false), Class::Target);
        assert_eq!(class_of(false, None, false), Class::Target);
    }

    #[test]
    fn zero_copies_by_dimension() {
        assert_eq!(zero_shape(TEXTURE1D), Some((Shape::Line, 1)));
        assert_eq!(zero_shape(TEXTURE1D_ARRAY), Some((Shape::Line, 1)));
        assert_eq!(zero_shape(TEXTURE2D), Some((Shape::Flat, 1)));
        assert_eq!(zero_shape(TEXTURE2D_ARRAY), Some((Shape::Flat, 1)));
        assert_eq!(zero_shape(TEXTURECUBE), Some((Shape::Flat, 6)));
        assert_eq!(zero_shape(TEXTURECUBE_ARRAY), Some((Shape::Flat, 6)));
        assert_eq!(zero_shape(TEXTURE3D), Some((Shape::Volume, 1)));
        for none in [UNKNOWN, BUFFER, TEXTURE2DMS, TEXTURE2DMS_ARRAY, STRUCTURE] {
            assert_eq!(zero_shape(none), None, "{none}");
        }
    }

    #[test]
    fn stand_in_mappings_and_formats() {
        assert!(mapping_ok(D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING));
        assert!(mapping_ok(0x1000 | 4 | 5 << 3));
        for bad in [0, 0x7, 0x688, 0x1fff, 0x8000_1688, u32::MAX, 0x1000 | 6] {
            assert!(!mapping_ok(bad), "{bad:#x}");
        }
        for planar in [19, 20, 21, 22, 44, 45, 46, 47] {
            assert!(!stand_in_format_ok(planar), "{planar}");
        }
        for unknown in [0, 116, 192, 500] {
            assert!(!stand_in_format_ok(unknown), "{unknown}");
        }
        assert!(stand_in_format_ok(DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32));
        assert!(stand_in_format_ok(DXGI_FORMAT_BC7_UNORM.0 as u32));
    }

    #[test]
    fn a_stand_in_is_known_again_by_what_the_slot_holds() {
        let raw = 0x1ef8_2839_a000usize;
        for way in [Way::Tiny, Way::Kept, Way::Zero, Way::Null, Way::Neutral] {
            let word = stand_word(raw, way);
            assert_eq!(stand_way(word, raw), Some(way));
            assert_eq!(stand_way(word, raw + 8), None);
        }
        assert_eq!(stand_way(stand_word(0, Way::Null), 0), Some(Way::Null));
        assert_eq!(stand_way(0, 0), None);
        assert!(again(Way::Tiny) && again(Way::Zero) && again(Way::Neutral));
        assert!(!again(Way::Kept));
    }

    #[test]
    fn the_verdict() {
        assert_eq!(verdict(0, 0), "CLEAN");
        assert!(verdict(3, 0).starts_with("3 slots showed the stand-in where a draw read them"));
        assert!(verdict(3, 9).starts_with("3 slots"));
        assert!(verdict(0, 9).starts_with("UNCHECKED: 9 title slots"));
    }

    #[test]
    fn gather_reads_what_detile_does() {
        use leila_formats::texture::{Desc, Dimension, Layout, PipeConfig, Swizzle};
        let cases = [
            (Dimension::Tex2d, 256, 128, 12, 9, 4, Swizzle::SW_64KB_S, None),
            (Dimension::Tex2d, 64, 64, 1, 7, 8, Swizzle::SW_4KB_S, None),
            (Dimension::Tex2d, 256, 256, 1, 9, 4, Swizzle::SW_64KB_D_X, Some(PipeConfig::Pipes8Packers4)),
            (Dimension::Tex2d, 256, 256, 3, 9, 4, Swizzle::SW_64KB_D_X, Some(PipeConfig::Pipes32Packers8)),
            (Dimension::Tex3d, 64, 64, 32, 7, 4, Swizzle::SW_64KB_S, None),
        ];
        for (dimension, width, height, depth, mips, bytes, swizzle, xor) in cases {
            let desc = Desc { dimension, width, height, depth, mips, element_bytes: bytes, block: 1, samples: 1, swizzle };
            let mut layout = Layout::new(&desc).unwrap();
            if let Some(config) = xor {
                layout.configure_xor(config);
            }
            assert!(layout.addressable(), "{desc:?}");
            let tiled: Vec<u8> = (0..layout.size).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
            let volume = dimension == Dimension::Tex3d;
            let level = tiny_level_of(width, height, if volume { depth } else { 1 }, mips);
            let m = layout.mips[level as usize];
            let (first, count) = if volume { (0, m.depth) } else { (depth.min(2) - 1, depth.min(2)) };
            let row = m.width as usize * bytes as usize;
            let plane = row * m.height as usize;
            let mut want = vec![0u8; plane * count as usize];
            if volume {
                layout.detile(&tiled, level, 0, &mut want, row, plane).unwrap();
            } else {
                for s in 0..count {
                    let out = &mut want[s as usize * plane..(s as usize + 1) * plane];
                    layout.detile(&tiled, level, first + s, out, row, plane).unwrap();
                }
            }
            let mut asked = 0;
            let got = gather(&layout, level, first, count, |at, out| {
                asked += out.len();
                out.copy_from_slice(&tiled[at as usize..at as usize + out.len()]);
                true
            })
            .unwrap();
            assert_eq!(got, want, "{desc:?} level {level}");
            assert!(asked as u64 <= MOST_GATHER, "{desc:?}: {asked}");
            assert_eq!(gather(&layout, level, first, count, |_, _| false), Err(NoTiny::Unmapped));
        }
    }

    #[test]
    fn a_cpu_written_texture_reads_back_its_bytes() {
        use crate::host::transition;
        let Some(host) = crate::pagebuf::test_card() else {
            return;
        };
        let device = &host.device;
        let block: Vec<u8> = (0..8u8).map(|b| b.wrapping_mul(37).wrapping_add(1)).collect();
        let rgba: Vec<u8> = (0..8 * 8 * 4 * 2).map(|i| (i * 7 + 3) as u8).collect();
        let began = std::time::Instant::now();
        let n = 200;
        for _ in 0..n {
            let t = cpu_texture(device, Shape::Flat, 4, 4, 1, DXGI_FORMAT_BC1_UNORM.0 as u32, &block, 8, 8);
            assert!(t.is_some(), "a BC1 texture in CPU-written memory");
        }
        eprintln!("a 4x4 BC1 texture in CPU-written memory, made and written: {:.1} us each", began.elapsed().as_secs_f64() * 1e6 / n as f64);
        for (width, count, format, bytes, row, plane) in [
            (4u32, 1u32, DXGI_FORMAT_BC1_UNORM, &block, 8usize, 8usize),
            (8, 2, DXGI_FORMAT_R8G8B8A8_UNORM, &rgba, 32, 256),
        ] {
            let t = cpu_texture(device, Shape::Flat, width, width, count, format.0 as u32, bytes, row, plane).expect("made");
            let back = host.read_back_buffer(64 * 1024).expect("read-back memory");
            let list = host.new_list().expect("a list");
            let rows = if format == DXGI_FORMAT_BC1_UNORM { width / 4 } else { width };
            unsafe {
                list.list.ResourceBarrier(&[transition(&t, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                for s in 0..count {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&back),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: u64::from(s) * 4096,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: width, Height: width, Depth: 1, RowPitch: 256 },
                            },
                        },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&t),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
                    };
                    list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                list.list.ResourceBarrier(&[transition(&t, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                list.list.Close().expect("close");
            }
            host.execute_sync_internal(&list);
            unsafe { device.GetDeviceRemovedReason().expect("the device is there") };
            unsafe {
                let mut mapped = std::ptr::null_mut();
                back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 64 * 1024 }), Some(&mut mapped)).expect("map");
                let got = std::slice::from_raw_parts(mapped.cast::<u8>(), 64 * 1024);
                for s in 0..count as usize {
                    for r in 0..rows as usize {
                        let want = &bytes[s * plane + r * row..s * plane + (r + 1) * row];
                        let at = s * 4096 + r * 256;
                        assert_eq!(&got[at..at + row], want, "format {} slice {s} row {r}", format.0);
                    }
                }
                back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
        }
    }

    #[test]
    fn volumes_lines_and_zero_copies_are_made() {
        let Some(host) = crate::pagebuf::test_card() else {
            return;
        };
        let device = &host.device;
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
        let volume: Vec<u8> = (0..4 * 4 * 4 * 4).map(|i| i as u8).collect();
        let t = cpu_texture(device, Shape::Volume, 4, 4, 4, rgba, &volume, 16, 64).expect("a 3D texture");
        assert_eq!(unsafe { t.GetDesc() }.Dimension, D3D12_RESOURCE_DIMENSION_TEXTURE3D);
        let line = cpu_texture(device, Shape::Line, 1, 1, 1, rgba, &[0; 4], 4, 4).expect("a 1D texture");
        assert_eq!(unsafe { line.GetDesc() }.Dimension, D3D12_RESOURCE_DIMENSION_TEXTURE1D);
        let typeless = crate::resource::family(rgba);
        let z = cpu_texture(device, Shape::Flat, 1, 1, 6, typeless, &[0; 24], 4, 4).expect("a typeless texture of six slices");
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 3,
                ..Default::default()
            })
        }
        .expect("a heap");
        unsafe {
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            device.CreateShaderResourceView(&t, Some(&tiny_srv(TEXTURE3D, rgba, 0, 4)), at);
            let at1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at.ptr + step };
            device.CreateShaderResourceView(&line, Some(&tiny_srv(TEXTURE1D, rgba, 0, 1)), at1);
            let at2 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at.ptr + 2 * step };
            device.CreateShaderResourceView(&z, Some(&tiny_srv(TEXTURECUBE, rgba, 0, 6)), at2);
            device.GetDeviceRemovedReason().expect("the device is there");
        }
    }

    fn own_device() -> Option<(ID3D12Device, Option<ID3D12InfoQueue>)> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let (adapter, name, _) = leila_shader::emit::host::hardware_adapter()?;
        if name.contains("5070") || std::env::var_os("LEILA_ADAPTER").is_none() {
            eprintln!("not run: LEILA_ADAPTER must name a card other than the RTX 5070 (it is {name})");
            return None;
        }
        static LAYER: std::sync::Once = std::sync::Once::new();
        LAYER.call_once(|| {
            if std::env::var_os("LEILA_TEST_DEBUG_LAYER").is_some_and(|v| v == "1") {
                let mut layer: Option<ID3D12Debug> = None;
                unsafe {
                    match D3D12GetDebugInterface(&mut layer) {
                        Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                        Err(e) => eprintln!("no debug layer: {e}"),
                    }
                }
            }
        });
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) }.ok()?;
        let device = device?;
        let info = device.cast::<ID3D12InfoQueue>().ok();
        if let Some(q) = &info {
            unsafe {
                let _ = q.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_ERROR, false);
                let _ = q.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_CORRUPTION, false);
                q.ClearStoredMessages();
            }
        }
        eprintln!("device on {name}; debug layer messages: {}", info.is_some());
        Some((device, info))
    }

    fn errors(info: &Option<ID3D12InfoQueue>) -> Vec<String> {
        let Some(q) = info else { return Vec::new() };
        let mut out = Vec::new();
        unsafe {
            for i in 0..q.GetNumStoredMessages() {
                let mut size = 0;
                if q.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if q.GetMessage(i, Some(m), &mut size).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                    let text = std::slice::from_raw_parts((*m).pDescription, (*m).DescriptionByteLength);
                    out.push(format!("id {}: {}", (*m).ID.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                }
            }
            q.ClearStoredMessages();
        }
        out
    }

    #[test]
    fn no_stand_in_removes_the_device() {
        let Some((device, info)) = own_device() else {
            return;
        };
        let raw = std::env::var_os("LEILA_TEST_RAW").is_some_and(|v| v == "1");
        let heap = new_heap(&device);
        let mut dev = Some((device, info, heap));
        let mut removed = Vec::new();
        let mut said = Vec::new();
        let mut cases = 0;
        let mut check = |name: String,
                         dev: &mut Option<(ID3D12Device, Option<ID3D12InfoQueue>, ID3D12DescriptorHeap)>,
                         case: &dyn Fn(&ID3D12Device, D3D12_CPU_DESCRIPTOR_HANDLE)| {
            cases += 1;
            let (device, info, heap) = dev.as_ref().expect("a device");
            let at = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
            case(device, at);
            let errors = errors(info);
            let gone = unsafe { device.GetDeviceRemovedReason() };
            if !errors.is_empty() {
                said.push(format!("{name}: {errors:?}"));
            }
            if let Err(e) = gone {
                eprintln!("REMOVED by {name}: {e} {errors:?}");
                removed.push(format!("{name}: {e}"));
                *dev = None;
                *HEAP.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let (d, i) = own_device().expect("a device again");
                let h = new_heap(&d);
                *dev = Some((d, i, h));
            }
        };
        let view = |device: &ID3D12Device, texture: &ID3D12Resource, dimension: u32, format: u32, mapping: u32, at| {
            if raw {
                let desc = unsafe { texture.GetDesc() };
                let count = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize) };
                unsafe { device.CreateShaderResourceView(texture, Some(&tiny_srv(dimension, format, mapping, count)), at) };
            } else {
                stand_in_view(device, texture, dimension, format, mapping, at);
            }
        };
        let dimensions = [TEXTURE1D, TEXTURE1D_ARRAY, TEXTURE2D, TEXTURE2D_ARRAY, TEXTURE3D, TEXTURECUBE, TEXTURECUBE_ARRAY];
        let mut made = 0;
        for title in 1..=191u32 {
            let format = crate::resource::pc_format(title);
            if crate::resource::element(format).is_none() {
                continue;
            }
            for dimension in dimensions {
                let mut words = [0u32; 10];
                (words[0], words[1]) = (title, dimension);
                let zero = std::cell::Cell::new(false);
                check(format!("zero copy format {title} (pc {format}) dimension {dimension}"), &mut dev, &|d, at| {
                    let texture = if raw { zero_texture_raw(d, &words) } else { zero_texture(d, &words) };
                    if let Some(t) = texture {
                        zero.set(true);
                        view(d, &t, dimension, format, 0, at);
                    }
                });
                made += usize::from(zero.get());
            }
        }
        eprintln!("zero copies made: {made}");
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
        for mapping in [0u32, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0x7, 0x1fff, 0x8000_1688, 0xffff_ffff, 0x0000_0688, 0x1000 | 0o7777] {
            check(format!("mapping {mapping:#x}"), &mut dev, &|d, at| {
                let mut words = [0u32; 10];
                (words[0], words[1]) = (rgba, TEXTURE2D);
                if let Some(t) = zero_texture(d, &words) {
                    view(d, &t, TEXTURE2D, rgba, mapping, at);
                }
            });
        }
        let bc1 = DXGI_FORMAT_BC1_UNORM.0 as u32;
        let bc7 = DXGI_FORMAT_BC7_UNORM_SRGB.0 as u32;
        let tiny = [
            (Shape::Flat, 1u32, 1u32, 1u32, rgba, TEXTURE2D),
            (Shape::Flat, 16, 8, 1, rgba, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, bc1, TEXTURE2D),
            (Shape::Flat, 8, 4, 1, bc7, TEXTURE2D),
            (Shape::Flat, 16, 16, 3, rgba, TEXTURE2D_ARRAY),
            (Shape::Flat, 4, 4, 5, bc1, TEXTURE2D_ARRAY),
            (Shape::Flat, 8, 8, 6, rgba, TEXTURECUBE),
            (Shape::Flat, 4, 4, 6, bc1, TEXTURECUBE),
            (Shape::Flat, 8, 8, 12, rgba, TEXTURECUBE_ARRAY),
            (Shape::Flat, 1, 1, 256, rgba, TEXTURE2D_ARRAY),
            (Shape::Volume, 4, 4, 4, rgba, TEXTURE3D),
            (Shape::Volume, 1, 1, 1, rgba, TEXTURE3D),
            (Shape::Volume, 4, 4, 2, bc1, TEXTURE3D),
            (Shape::Volume, 16, 16, 16, DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32, TEXTURE3D),
            (Shape::Flat, 2, 1, 1, DXGI_FORMAT_R8G8_B8G8_UNORM.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_R9G9B9E5_SHAREDEXP.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_B5G6R5_UNORM.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_B4G4R4A4_UNORM.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_R24_UNORM_X8_TYPELESS.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_X24_TYPELESS_G8_UINT.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS.0 as u32, TEXTURE2D),
            (Shape::Flat, 4, 4, 1, DXGI_FORMAT_X32_TYPELESS_G8X24_UINT.0 as u32, TEXTURE2D),
            (Shape::Flat, 8, 4, 6, rgba, TEXTURECUBE),
            (Shape::Flat, 8, 8, 3, rgba, TEXTURECUBE),
            (Shape::Flat, 8, 8, 8, rgba, TEXTURECUBE_ARRAY),
        ];
        for (shape, width, height, count, format, dimension) in tiny {
            check(format!("tiny copy {shape:?} {width}x{height}x{count} format {format} dimension {dimension}"), &mut dev, &|d, at| {
                let (bytes, block) = crate::resource::element(format).unwrap_or((4, 1));
                let (bytes, block) = (bytes as usize, block as u32);
                let row = width.div_ceil(block) as usize * bytes;
                let plane = row * height.div_ceil(block) as usize;
                let linear = vec![0x5a; plane * count as usize];
                if let Some(t) = cpu_texture(d, shape, width, height, count, format, &linear, row, plane) {
                    view(d, &t, dimension, format, 0, at);
                }
            });
        }
        for dimension in 0..=12u32 {
            let mut words = [7u32; 10];
            words[1] = dimension;
            check(format!("null view dimension {dimension}"), &mut dev, &|d, at| {
                let desc = super::super::host::null_like_desc(&words).unwrap_or(D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                });
                unsafe { d.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
            });
        }
        for dimension in [None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), Some(8), Some(9)] {
            check(format!("null unordered view dimension {dimension:?}"), &mut dev, &|d, at| {
                let desc = super::super::host::null_uav_desc(dimension);
                unsafe { d.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&desc), at) };
            });
        }
        eprintln!("{cases} cases; debug layer errors: {}", said.len());
        for s in said.iter().take(80) {
            eprintln!("  said: {s}");
        }
        assert!(removed.is_empty(), "{} cases removed the device: {removed:#?}", removed.len());
    }

    fn zero_texture_raw(device: &ID3D12Device, words: &[u32; 10]) -> Option<ID3D12Resource> {
        let dimension = words[1];
        let (shape, count) = zero_shape(dimension)?;
        let format = crate::resource::pc_format(words[0]);
        let (bytes, block) = crate::resource::element(format)?;
        if format == 0 || crate::resource::DEPTH_FORMATS.iter().any(|&(typed, _)| typed == format) {
            return None;
        }
        let side = block as u32;
        let height = if shape == Shape::Line { 1 } else { side };
        let row = bytes as usize;
        let linear = vec![0u8; row * count as usize];
        let own = crate::resource::family(format);
        cpu_texture(device, shape, side, height, count, own, &linear, row, row)
            .or_else(|| cpu_texture(device, shape, side, height, count, format, &linear, row, row))
    }

    fn new_heap(device: &ID3D12Device) -> ID3D12DescriptorHeap {
        unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .expect("a heap")
    }
}
