use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    BufferCopy,
    BeforeTwin,
    Window,
    WindowMapped,
    BufferCopyMapped,
    RtArena,
    AheadStore,
    TextureBlockUsed,
    TextureBlockSpare,
    TextureBlockSlack,
    TextureCommitted,
    RenderTarget,
    DepthTarget,
    UavTexture,
    TwinTexture,
    TiledTexture,
    AliasHeap,
    PagedTiles,
    PagedSpare,
    AccelStructure,
    RtScratch,
    RtLeaseSpare,
    Scratch,
    UavPool,
    Indirect,
    SwapChain,
    DescriptorHeap,
    Streamline,
    External,
    OtherMapped,
    OtherLocal,
    Shared,
}

const KINDS: usize = 32;

const NAMES: [(Kind, &str); KINDS] = [
    (Kind::BufferCopy, "buffer-copy"),
    (Kind::BeforeTwin, "before-twin"),
    (Kind::Window, "window"),
    (Kind::WindowMapped, "window-mapped"),
    (Kind::BufferCopyMapped, "copy-mapped"),
    (Kind::RtArena, "rt-arena"),
    (Kind::AheadStore, "ahead-store"),
    (Kind::TextureBlockUsed, "tex-block-used"),
    (Kind::TextureBlockSpare, "tex-block-spare"),
    (Kind::TextureBlockSlack, "tex-block-slack"),
    (Kind::TextureCommitted, "tex-committed"),
    (Kind::RenderTarget, "render-target"),
    (Kind::DepthTarget, "depth-target"),
    (Kind::UavTexture, "uav-texture"),
    (Kind::TwinTexture, "twin-texture"),
    (Kind::TiledTexture, "tiled-heaps"),
    (Kind::AliasHeap, "alias-heaps"),
    (Kind::PagedTiles, "paged-tiles"),
    (Kind::PagedSpare, "paged-heap-spare"),
    (Kind::AccelStructure, "accel"),
    (Kind::RtScratch, "rt-scratch"),
    (Kind::RtLeaseSpare, "rt-lease-spare"),
    (Kind::Scratch, "scratch"),
    (Kind::UavPool, "uav-pool"),
    (Kind::Indirect, "indirect"),
    (Kind::SwapChain, "swap-chain"),
    (Kind::DescriptorHeap, "descriptor-heap"),
    (Kind::Streamline, "streamline"),
    (Kind::External, "external"),
    (Kind::OtherMapped, "other-mapped"),
    (Kind::OtherLocal, "other-local"),
    (Kind::Shared, "shared"),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Origin {
    Upload,
    ReadBack,
    PcMapped,
    UploadBlock,
    PcBlock,
    Other,
}

const ORIGINS: usize = 6;
const ORIGIN_NAMES: [&str; ORIGINS] = ["upload", "read-back", "pc-mapped", "upload-block", "pc-block", "other"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[allow(dead_code)]
pub(crate) enum Use {
    TitleCopy = KINDS as u8,
    CardRefused,
    SecondSide,
    CopyOf,
    RtSpill,
    TitleView,
    ListScratch,
    ListUpload,
    Fetch,
    TexStaging,
    TexBack,
}

const USE_NAMES: [&str; 11] =
    ["title-copy", "card-refused", "second-side", "copy-of", "rt-spill", "title-view", "list-scratch", "list-upload", "fetch", "tex-staging", "tex-back"];
const USES: usize = KINDS + USE_NAMES.len();
const UNNAMED: u8 = Kind::Shared as u8;

fn use_name(n: usize) -> &'static str {
    match n {
        n if n == UNNAMED as usize => "unnamed",
        n if n < KINDS => NAMES[n].1,
        n => USE_NAMES.get(n - KINDS).copied().unwrap_or("?"),
    }
}

const EVERY: u64 = 600;
const LINE: usize = 400;

struct Row {
    live: AtomicU64,
    count: AtomicU64,
    made: AtomicU64,
    freed: AtomicU64,
    asked: AtomicU64,
}

struct Pair {
    live: AtomicU64,
    count: AtomicU64,
}

struct Ledger {
    rows: [Row; KINDS],
    shared: [[Pair; USES]; ORIGINS],
    reported: AtomicU64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Sample {
    pub(crate) live: u64,
    pub(crate) count: u64,
    pub(crate) made: u64,
    pub(crate) freed: u64,
}

fn take(from: &AtomicU64, n: u64) {
    let _ = from.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(n)));
}

impl Ledger {
    const fn new() -> Ledger {
        Ledger {
            rows: [const {
                Row {
                    live: AtomicU64::new(0),
                    count: AtomicU64::new(0),
                    made: AtomicU64::new(0),
                    freed: AtomicU64::new(0),
                    asked: AtomicU64::new(0),
                }
            }; KINDS],
            shared: [const { [const { Pair { live: AtomicU64::new(0), count: AtomicU64::new(0) } }; USES] }; ORIGINS],
            reported: AtomicU64::new(u64::MAX),
        }
    }

    fn add(&self, kind: Kind, bytes: u64) {
        self.add_asked(kind, bytes, bytes);
    }

    fn add_asked(&self, kind: Kind, bytes: u64, asked: u64) {
        let row = &self.rows[kind as usize];
        row.live.fetch_add(bytes, Relaxed);
        row.count.fetch_add(1, Relaxed);
        row.made.fetch_add(bytes, Relaxed);
        row.asked.fetch_add(asked, Relaxed);
    }

    fn sub(&self, kind: Kind, bytes: u64) {
        self.sub_asked(kind, bytes, bytes);
    }

    fn sub_asked(&self, kind: Kind, bytes: u64, asked: u64) {
        let row = &self.rows[kind as usize];
        take(&row.live, bytes);
        take(&row.count, 1);
        row.freed.fetch_add(bytes, Relaxed);
        take(&row.asked, asked);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn moved(&self, from: Kind, to: Kind, bytes: u64) {
        self.moved_asked(from, to, bytes, bytes);
    }

    fn moved_asked(&self, from: Kind, to: Kind, bytes: u64, asked: u64) {
        if from != to {
            self.sub_asked(from, bytes, asked);
            self.add_asked(to, bytes, asked);
        }
    }

    fn asked_by(&self, kind: Kind, plus: u64, minus: u64) {
        let row = &self.rows[kind as usize];
        row.asked.fetch_add(plus, Relaxed);
        take(&row.asked, minus);
    }

    fn askeds(&self) -> [u64; KINDS] {
        std::array::from_fn(|i| self.rows[i].asked.load(Relaxed))
    }

    fn place(&self, spare: Kind, used: Kind, bytes: u64) {
        take(&self.rows[spare as usize].live, bytes);
        let row = &self.rows[used as usize];
        row.live.fetch_add(bytes, Relaxed);
        row.count.fetch_add(1, Relaxed);
        row.made.fetch_add(bytes, Relaxed);
        row.asked.fetch_add(bytes, Relaxed);
    }

    fn unplace(&self, spare: Kind, used: Kind, bytes: u64) {
        let row = &self.rows[used as usize];
        take(&row.live, bytes);
        take(&row.count, 1);
        row.freed.fetch_add(bytes, Relaxed);
        take(&row.asked, bytes);
        self.rows[spare as usize].live.fetch_add(bytes, Relaxed);
    }

    fn set(&self, kind: Kind, bytes: u64, count: u64) {
        let row = &self.rows[kind as usize];
        let before = row.live.swap(bytes, Relaxed);
        row.asked.store(bytes, Relaxed);
        row.count.store(count, Relaxed);
        row.made.fetch_add(bytes.saturating_sub(before), Relaxed);
        row.freed.fetch_add(before.saturating_sub(bytes), Relaxed);
    }

    fn shared_add(&self, origin: Origin, usage: u8, bytes: u64) {
        let pair = &self.shared[origin as usize][usize::from(usage).min(USES - 1)];
        pair.live.fetch_add(bytes, Relaxed);
        pair.count.fetch_add(1, Relaxed);
    }

    fn shared_sub(&self, origin: Origin, usage: u8, bytes: u64) {
        let pair = &self.shared[origin as usize][usize::from(usage).min(USES - 1)];
        take(&pair.live, bytes);
        take(&pair.count, 1);
    }

    fn shared_samples(&self) -> SharedSamples {
        std::array::from_fn(|o| std::array::from_fn(|u| (self.shared[o][u].live.load(Relaxed), self.shared[o][u].count.load(Relaxed))))
    }

    fn samples(&self) -> [Sample; KINDS] {
        std::array::from_fn(|i| {
            let row = &self.rows[i];
            Sample { live: row.live.load(Relaxed), count: row.count.load(Relaxed), made: row.made.load(Relaxed), freed: row.freed.load(Relaxed) }
        })
    }
}

type SharedSamples = [[(u64, u64); USES]; ORIGINS];

static LEDGER: Ledger = Ledger::new();

const LISTED: [Kind; 9] = [
    Kind::RenderTarget,
    Kind::UavTexture,
    Kind::DepthTarget,
    Kind::TwinTexture,
    Kind::Scratch,
    Kind::SwapChain,
    Kind::AheadStore,
    Kind::Indirect,
    Kind::BeforeTwin,
];

const LISTED_MOST: usize = 25;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Shape {
    pub(crate) dimension: u32,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    pub(crate) samples: u32,
    pub(crate) flags: u32,
}

impl Shape {
    fn text(&self) -> String {
        match self.dimension {
            0 => "heap".to_owned(),
            1 => format!("buffer {}", self.width),
            d => format!(
                "{} {}x{}x{} m{} s{} f{} fl{:#x}",
                match d {
                    2 => "1d",
                    3 => "2d",
                    _ => "3d",
                },
                self.width,
                self.height,
                self.depth,
                self.mips,
                self.samples,
                self.format,
                self.flags
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    serial: u64,
    kind: Kind,
    bytes: u64,
    shape: Shape,
    made_at: &'static std::panic::Location<'static>,
    tagged_at: Option<&'static std::panic::Location<'static>>,
    made: u64,
    used: u64,
}

static OBJECTS: std::sync::Mutex<Option<std::collections::HashMap<usize, Entry>>> = std::sync::Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(1);

fn objects() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<usize, Entry>>> {
    OBJECTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn enter(key: usize, kind: Kind, bytes: u64, shape: Shape, made_at: &'static std::panic::Location<'static>, frame: u64) -> u64 {
    let serial = SERIAL.fetch_add(1, Relaxed);
    objects().get_or_insert_with(Default::default).insert(
        key,
        Entry { serial, kind, bytes, shape, made_at, tagged_at: None, made: frame, used: frame },
    );
    serial
}

fn leave(key: usize, serial: u64) {
    if let Some(map) = objects().as_mut()
        && map.get(&key).is_some_and(|e| e.serial == serial)
    {
        map.remove(&key);
    }
}

fn entry_retagged(key: usize, serial: u64, kind: Kind, at: &'static std::panic::Location<'static>, frame: u64) {
    if let Some(e) = objects().as_mut().and_then(|map| map.get_mut(&key)).filter(|e| e.serial == serial) {
        e.kind = kind;
        e.tagged_at = Some(at);
        e.used = frame;
    }
}

#[cfg(windows)]
pub(crate) fn touch(object: &impl windows::core::Interface) {
    if !on() {
        return;
    }
    let frame = crate::frame::current();
    if let Some(e) = objects().as_mut().and_then(|map| map.get_mut(&(object.as_raw() as usize))) {
        e.used = frame;
    }
}

fn top_lines(frame: u64, entries: &[Entry]) -> Vec<String> {
    let mut listed: Vec<&Entry> = entries.iter().filter(|e| LISTED.contains(&e.kind)).collect();
    if listed.is_empty() {
        return Vec::new();
    }
    listed.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.serial.cmp(&b.serial)));
    let name = |kind: Kind| NAMES[kind as usize].1;
    let short = |at: &std::panic::Location<'_>| {
        let file = at.file().rsplit(['/', '\\']).next().unwrap_or(at.file());
        format!("{file}:{}", at.line())
    };
    let mut out = Vec::new();
    let most = listed.len().min(LISTED_MOST);
    for (i, e) in listed.iter().take(most).enumerate() {
        let mut line = format!(
            "card ledger largest {}/{most}: {} {:.1} MB {}, made at {}",
            i + 1,
            name(e.kind),
            e.bytes as f64 / (1 << 20) as f64,
            e.shape.text(),
            short(e.made_at)
        );
        if let Some(at) = e.tagged_at {
            line.push_str(&format!(", taken at {}", short(at)));
        }
        line.push_str(&format!(
            ", made {} frames ago, unused for {} frames",
            frame.saturating_sub(e.made),
            frame.saturating_sub(e.used)
        ));
        line.truncate(LINE - 1);
        out.push(line);
    }
    let mut line = String::from("card ledger unused, MB of kind (count) unused 60+ / 600+ frames:");
    for kind in LISTED {
        let of: Vec<&&Entry> = listed.iter().filter(|e| e.kind == kind).collect();
        if of.is_empty() {
            continue;
        }
        let sum = |least: u64| {
            let gone: Vec<_> = of.iter().filter(|e| frame.saturating_sub(e.used) >= least).collect();
            (gone.iter().map(|e| e.bytes).sum::<u64>(), gone.len())
        };
        let (all, (b60, n60), (b600, n600)) = (of.iter().map(|e| e.bytes).sum::<u64>(), sum(60), sum(600));
        let item = format!(" {} {} ({}) {} ({}) / {} ({}),", name(kind), mb(all), of.len(), mb(b60), n60, mb(b600), n600);
        if line.len() + item.len() >= LINE {
            break;
        }
        line.push_str(&item);
    }
    line.pop();
    out.push(line);
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    Summary,
    Full,
}

fn parse_mode(val: Option<&std::ffi::OsStr>) -> Mode {
    match val {
        Some(v) if v == "0" => Mode::Off,
        Some(v) if v == "1" => Mode::Full,
        _ => Mode::Summary,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = parse_mode(std::env::var_os("LEILA_CARD_LEDGER").as_deref());
        match m {
            Mode::Off => {}
            Mode::Summary => {
                tracing::info!("card ledger: counting by kind with a 5 s summary (LEILA_CARD_LEDGER=0: off, =1: full 600-frame report)");
            }
            Mode::Full => {
                tracing::info!("card ledger: the card's memory this process allocates is counted by kind, a report every 600 frames (LEILA_CARD_LEDGER=1)");
            }
        }
        m
    })
}

pub(crate) fn on() -> bool {
    mode() == Mode::Full
}

pub(crate) fn counting() -> bool {
    mode() != Mode::Off
}

pub(crate) fn on_card() -> Option<Vec<(Kind, u64, u64)>> {
    counting().then(|| {
        NAMES
            .iter()
            .filter(|(kind, _)| *kind != Kind::Shared)
            .map(|&(kind, _)| {
                let row = &LEDGER.rows[kind as usize];
                (kind, row.live.load(Relaxed), row.count.load(Relaxed))
            })
            .collect()
    })
}

#[allow(dead_code)]
pub(crate) fn add(kind: Kind, bytes: u64) {
    if counting() {
        LEDGER.add(kind, bytes);
    }
}

#[allow(dead_code)]
pub(crate) fn sub(kind: Kind, bytes: u64) {
    if counting() {
        LEDGER.sub(kind, bytes);
    }
}

pub(crate) fn place(spare: Kind, used: Kind, bytes: u64) {
    if counting() {
        LEDGER.place(spare, used, bytes);
    }
}

pub(crate) fn unplace(spare: Kind, used: Kind, bytes: u64) {
    if counting() {
        LEDGER.unplace(spare, used, bytes);
    }
}

pub(crate) fn set(kind: Kind, bytes: u64, count: u64) {
    if counting() {
        LEDGER.set(kind, bytes, count);
    }
}

pub(crate) struct Held {
    #[cfg(test)]
    ledger: &'static Ledger,
    kind: AtomicU8,
    bytes: u64,
    asked: AtomicU64,
    origin: Origin,
    usage: AtomicU8,
}

impl Held {
    #[cfg(test)]
    fn new_in(ledger: &'static Ledger, kind: Kind, bytes: u64, origin: Origin, usage: u8) -> Held {
        Held::new_asked_on(ledger, kind, bytes, bytes, origin, usage)
    }

    #[cfg(test)]
    fn new_asked_in(ledger: &'static Ledger, kind: Kind, bytes: u64, asked: u64, origin: Origin, usage: u8) -> Held {
        Held::new_asked_on(ledger, kind, bytes, asked, origin, usage)
    }

    fn new_asked_on(ledger: &'static Ledger, kind: Kind, bytes: u64, asked: u64, origin: Origin, usage: u8) -> Held {
        let asked = asked.min(bytes);
        ledger.add_asked(kind, bytes, asked);
        if kind == Kind::Shared {
            ledger.shared_add(origin, usage, bytes);
        }
        Held {
            #[cfg(test)]
            ledger,
            kind: AtomicU8::new(kind as u8),
            bytes,
            asked: AtomicU64::new(asked),
            origin,
            usage: AtomicU8::new(usage),
        }
    }

    fn ledger(&self) -> &'static Ledger {
        #[cfg(test)]
        {
            self.ledger
        }
        #[cfg(not(test))]
        {
            &LEDGER
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn set_asked(&self, asked: u64) {
        let asked = asked.min(self.bytes);
        let before = self.asked.swap(asked, Relaxed);
        self.ledger().asked_by(self.kind(), asked, before);
    }

    fn set_use(&self, usage: u8) {
        if self.kind() != Kind::Shared {
            return;
        }
        let before = self.usage.swap(usage, Relaxed);
        if before != usage {
            self.ledger().shared_sub(self.origin, before, self.bytes);
            self.ledger().shared_add(self.origin, usage, self.bytes);
        }
    }

    fn kind(&self) -> Kind {
        NAMES[usize::from(self.kind.load(Relaxed)).min(KINDS - 1)].0
    }

    fn retag(&self, to: Kind) {
        let from = NAMES[usize::from(self.kind.swap(to as u8, Relaxed)).min(KINDS - 1)].0;
        self.ledger().moved_asked(from, to, self.bytes, self.asked.load(Relaxed));
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let kind = self.kind();
        self.ledger().sub_asked(kind, self.bytes, self.asked.load(Relaxed));
        if kind == Kind::Shared {
            self.ledger().shared_sub(self.origin, self.usage.load(Relaxed), self.bytes);
        }
    }
}

#[cfg(windows)]
mod object {
    use super::{Held, Kind, Origin, UNNAMED, Use};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::{GUID, HRESULT, IUnknown, Interface};

    const KEY: GUID = GUID::from_u128(0x8a3e51c7_2d94_4f0b_b6a1_3c5d9e7f1042);

    #[repr(C)]
    struct Notice {
        methods: &'static [*const (); 3],
        references: AtomicU32,
        held: Held,
        key: usize,
        serial: u64,
    }

    struct Methods([*const (); 3]);
    unsafe impl Sync for Methods {}
    static NOTICE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            if out.is_null() {
                return HRESULT(0x8000_4003_u32 as i32);
            }
            if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
                add_ref(this);
                *out = this;
                return HRESULT(0);
            }
            *out = std::ptr::null_mut();
        }
        HRESULT(0x8000_4002_u32 as i32)
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe { (*this.cast::<Notice>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        unsafe {
            let left = (*this.cast::<Notice>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
            if left == 0 {
                let notice = Box::from_raw(this.cast::<Notice>());
                if notice.serial != 0 {
                    super::leave(notice.key, notice.serial);
                }
                drop(notice);
            }
            left
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hang(
        object: &ID3D12Object,
        kind: Kind,
        (bytes, asked): (u64, u64),
        origin: Origin,
        usage: u8,
        key: usize,
        shape: super::Shape,
        at: &'static std::panic::Location<'static>,
    ) {
        hang_on(&super::LEDGER, object, kind, (bytes, asked), origin, usage, key, shape, at);
    }

    #[allow(clippy::too_many_arguments)]
    fn hang_on(
        ledger: &'static super::Ledger,
        object: &ID3D12Object,
        kind: Kind,
        (bytes, asked): (u64, u64),
        origin: Origin,
        usage: u8,
        key: usize,
        shape: super::Shape,
        at: &'static std::panic::Location<'static>,
    ) {
        let serial = if super::on() {
            super::enter(key, kind, bytes, shape, at, crate::frame::current())
        } else {
            0
        };
        let notice = Box::into_raw(Box::new(Notice {
            methods: &NOTICE.0,
            references: AtomicU32::new(1),
            held: Held::new_asked_on(ledger, kind, bytes, asked, origin, usage),
            key,
            serial,
        }));
        unsafe {
            let notice = IUnknown::from_raw(notice.cast());
            let _ = object.SetPrivateDataInterface(&KEY, &notice);
        }
    }

    fn mapped(kind: Kind) -> bool {
        matches!(kind, Kind::WindowMapped | Kind::BufferCopyMapped | Kind::OtherMapped)
    }

    pub(super) fn kind_in(heap: &D3D12_HEAP_PROPERTIES, kind: Kind) -> Kind {
        match heap.Type {
            D3D12_HEAP_TYPE_UPLOAD | D3D12_HEAP_TYPE_READBACK => Kind::Shared,
            D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L0 => Kind::Shared,
            D3D12_HEAP_TYPE_GPU_UPLOAD if !mapped(kind) => Kind::OtherMapped,
            _ => kind,
        }
    }

    pub(super) fn origin_of(heap: &D3D12_HEAP_PROPERTIES, block: bool) -> Origin {
        let l0 = heap.Type == D3D12_HEAP_TYPE_CUSTOM && heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L0;
        match heap.Type {
            D3D12_HEAP_TYPE_UPLOAD if block => Origin::UploadBlock,
            D3D12_HEAP_TYPE_UPLOAD => Origin::Upload,
            D3D12_HEAP_TYPE_READBACK => Origin::ReadBack,
            _ if l0 && block => Origin::PcBlock,
            _ if l0 => Origin::PcMapped,
            _ => Origin::Other,
        }
    }

    pub(super) fn first_use(counted: Kind, said: Kind) -> u8 {
        if counted == Kind::Shared && said != Kind::Shared { said as u8 } else { UNNAMED }
    }

    #[track_caller]
    pub(crate) fn made(device: &ID3D12Device, resource: &ID3D12Resource, kind: Kind) {
        if !super::counting() {
            return;
        }
        let at = std::panic::Location::caller();
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        let (heap, bytes, asked, shape) = unsafe {
            if resource.GetHeapProperties(Some(&mut heap), None).is_err() {
                return;
            }
            let desc = resource.GetDesc();
            let info = device.GetResourceAllocationInfo(0, &[desc]);
            let buffer = desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER;
            let width = if buffer { desc.Width } else { 0 };
            let bytes = if info.SizeInBytes == u64::MAX { width } else { info.SizeInBytes };
            (heap, bytes, if buffer { width } else { bytes }, shape_of(&desc))
        };
        let Ok(object) = resource.cast::<ID3D12Object>() else { return };
        let counted = kind_in(&heap, kind);
        hang(
            &object,
            counted,
            (bytes, asked),
            origin_of(&heap, false),
            first_use(counted, kind),
            resource.as_raw() as usize,
            shape,
            at,
        );
    }

    #[track_caller]
    pub(crate) fn heap(heap: &ID3D12Heap, kind: Kind) {
        if !super::counting() {
            return;
        }
        let at = std::panic::Location::caller();
        let desc = unsafe { heap.GetDesc() };
        let Ok(object) = heap.cast::<ID3D12Object>() else { return };
        let counted = kind_in(&desc.Properties, kind);
        hang(
            &object,
            counted,
            (desc.SizeInBytes, desc.SizeInBytes),
            origin_of(&desc.Properties, true),
            first_use(counted, kind),
            heap.as_raw() as usize,
            super::Shape::default(),
            at,
        );
    }

    #[track_caller]
    pub(crate) fn descriptors(heap: &ID3D12DescriptorHeap) {
        if !super::counting() {
            return;
        }
        count_descriptors(&super::LEDGER, heap, std::panic::Location::caller());
    }

    #[cfg(test)]
    #[track_caller]
    pub(super) fn descriptors_in(ledger: &'static super::Ledger, heap: &ID3D12DescriptorHeap) {
        count_descriptors(ledger, heap, std::panic::Location::caller());
    }

    fn count_descriptors(ledger: &'static super::Ledger, heap: &ID3D12DescriptorHeap, at: &'static std::panic::Location<'static>) {
        let desc = unsafe { heap.GetDesc() };
        if desc.Flags.0 & D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE.0 == 0 {
            return;
        }
        let mut device: Option<ID3D12Device> = None;
        if unsafe { heap.GetDevice(&mut device) }.is_err() {
            return;
        }
        let Some(device) = device else { return };
        let step = unsafe { device.GetDescriptorHandleIncrementSize(desc.Type) };
        let bytes = u64::from(desc.NumDescriptors) * u64::from(step);
        if bytes > 0
            && let Ok(object) = heap.cast::<ID3D12Object>()
        {
            hang_on(
                ledger,
                &object,
                Kind::DescriptorHeap,
                (bytes, bytes),
                Origin::Other,
                UNNAMED,
                heap.as_raw() as usize,
                super::Shape::default(),
                at,
            );
        }
    }

    #[track_caller]
    pub(crate) fn retag(object: &impl Interface, kind: Kind) {
        if !super::counting() {
            return;
        }
        let at = std::panic::Location::caller();
        with_held(object, |notice| {
            let held = &notice.held;
            let now = held.kind();
            if now == Kind::Shared {
                held.set_use(kind as u8);
            } else if mapped(now) == mapped(kind) {
                held.retag(kind);
                if notice.serial != 0 {
                    super::entry_retagged(notice.key, notice.serial, kind, at, crate::frame::current());
                }
            }
        });
    }

    pub(crate) fn asked(object: &impl Interface, bytes: u64) {
        if !super::counting() {
            return;
        }
        with_held(object, |notice| notice.held.set_asked(bytes));
    }

    pub(crate) fn shared_use(object: &impl Interface, usage: Use) {
        if !super::counting() {
            return;
        }
        with_held(object, |notice| notice.held.set_use(usage as u8));
    }

    fn with_held(object: &impl Interface, f: impl FnOnce(&Notice)) {
        let Ok(object) = object.cast::<ID3D12Object>() else { return };
        let mut size = std::mem::size_of::<*mut c_void>() as u32;
        let mut unknown: *mut c_void = std::ptr::null_mut();
        unsafe {
            if object.GetPrivateData(&KEY, &mut size, Some((&raw mut unknown).cast())).is_err() || unknown.is_null() {
                return;
            }
            f(&*unknown.cast::<Notice>());
            release(unknown);
        }
    }

    #[track_caller]
    pub(crate) fn swap_chain(device: &ID3D12Device, width: u32, height: u32, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT, buffers: u32) {
        if !super::counting() {
            return;
        }
        let at = std::panic::Location::caller();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let info = unsafe { device.GetResourceAllocationInfo(0, &[desc]) };
        if info.SizeInBytes != u64::MAX {
            super::set(Kind::SwapChain, info.SizeInBytes * u64::from(buffers), u64::from(buffers));
            if super::on() {
                let mut shape = shape_of(&desc);
                shape.depth = buffers;
                super::enter(SWAP_CHAIN_KEY, Kind::SwapChain, info.SizeInBytes * u64::from(buffers), shape, at, crate::frame::current());
            }
        }
    }

    const SWAP_CHAIN_KEY: usize = 1;

    fn shape_of(desc: &D3D12_RESOURCE_DESC) -> super::Shape {
        super::Shape {
            dimension: desc.Dimension.0 as u32,
            width: desc.Width,
            height: desc.Height,
            depth: u32::from(desc.DepthOrArraySize),
            mips: u32::from(desc.MipLevels),
            format: desc.Format.0 as u32,
            samples: desc.SampleDesc.Count,
            flags: desc.Flags.0 as u32,
        }
    }
}

#[cfg(windows)]
pub(crate) use object::{asked, descriptors, heap, made, retag, shared_use, swap_chain};

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn asked_by(kind: Kind, plus: u64, minus: u64) {
    if counting() {
        LEDGER.asked_by(kind, plus, minus);
    }
}

pub(crate) fn due(frame: u64) -> bool {
    if !on() {
        return false;
    }
    let last = LEDGER.reported.load(Relaxed);
    last == u64::MAX || frame >= last.saturating_add(EVERY)
}

pub(crate) fn report(frame: u64, memory: Option<[u64; 4]>) {
    if !on() {
        return;
    }
    let last = LEDGER.reported.load(Relaxed);
    if last == u64::MAX {
        let _ = LEDGER.reported.compare_exchange(u64::MAX, frame, Relaxed, Relaxed);
        return;
    }
    if frame < last.saturating_add(EVERY) || LEDGER.reported.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let mut samples = LEDGER.samples();
    #[cfg(windows)]
    split_spare(&mut samples, crate::pool::empty_texture_blocks());
    for line in lines(frame, &samples, &LEDGER.shared_samples(), memory) {
        tracing::info!("{line}");
    }
    tracing::info!("{}", waste_line(&samples, &LEDGER.askeds()));
    #[cfg(windows)]
    for line in crate::pack::lines() {
        tracing::info!("{line}");
    }
    #[cfg(windows)]
    tracing::info!("{}", crate::pool::ledger_line());
    #[cfg(windows)]
    log_pool_and_window_lines(crate::pool::texture_census());
    let entries: Vec<Entry> = objects().as_ref().map(|map| map.values().copied().collect()).unwrap_or_default();
    for line in top_lines(frame, &entries) {
        tracing::info!("{line}");
    }
    #[cfg(windows)]
    for line in crate::resource::card_ledger_targets(frame) {
        tracing::info!("{line}");
    }
}

#[cfg(windows)]
pub(crate) fn summary_line() {
    if !counting() {
        return;
    }
    let Some(memory) = crate::host::host().and_then(|h| h.video_memory()) else { return };
    let mut samples = LEDGER.samples();
    let tex = crate::pool::texture_census();
    if let Some(tc) = tex {
        split_spare(&mut samples, [tc.fill[0], tc.fill_free[0]]);
    }
    for line in lines(crate::frame::current(), &samples, &LEDGER.shared_samples(), Some(memory)) {
        tracing::info!("{line}");
    }
    log_pool_and_window_lines(tex);
}

#[cfg(windows)]
fn log_pool_and_window_lines(tex: Option<crate::pool::BlockCensus>) {
    tracing::info!(
        "{}",
        tex.map_or_else(|| "card ledger texture blocks: busy".to_owned(), |c| pool_fill_line("texture", c))
    );
    if let Some(pc) = crate::pool::parked_texture_census()
        && pc.blocks > 0
    {
        tracing::info!("{}", pool_fill_line("parked texture", pc));
    }
    tracing::info!(
        "{}",
        crate::pool::shared_census()
            .map_or_else(|| "card ledger shared buffer blocks: busy".to_owned(), |c| pool_fill_line("shared buffer", c))
    );
    tracing::info!("{}", windows_line(crate::shadow::window_reach(), crate::shadow::taken_over_held()));
}

#[cfg(windows)]
fn pool_fill_line(name: &str, c: crate::pool::BlockCensus) -> String {
    let held = c.bytes.saturating_sub(c.free).saturating_sub(c.resting);
    let join = |v: [u64; 6]| v.map(|n| n.to_string()).join("/");
    let mut line = format!(
        "card ledger {name} blocks: {} holding {} MB ({} live, {} free, {} resting); fill {} (MB free {})",
        c.blocks,
        mb(c.bytes),
        mb(held),
        mb(c.free),
        mb(c.resting),
        join(c.fill),
        join(c.fill_free.map(mb)),
    );
    line.truncate(LINE - 1);
    line
}

#[cfg(windows)]
fn windows_line(w: crate::shadow::WindowSpan, taken_over: (u64, u64)) -> String {
    let share = |part: u64, of: u64| part.saturating_mul(100).checked_div(of).unwrap_or(0);
    let [n, bytes, span] = w.sized;
    let [un, ubytes, to_end, between] = w.unsized_asked;
    let mut line = format!(
        "card ledger windows: sized {n} ({} MB, {}% in span); unsized {un} ({} MB, {}% to end, {}% between); never {} ({} MB); \
         taken over {} ({} MB)",
        mb(bytes),
        share(span, bytes),
        mb(ubytes),
        share(to_end, ubytes),
        share(between, ubytes),
        w.never[0],
        mb(w.never[1]),
        taken_over.0,
        mb(taken_over.1),
    );
    line.truncate(LINE - 1);
    line
}

fn split_spare(samples: &mut [Sample; KINDS], empty: [u64; 2]) {
    let spare = samples[Kind::TextureBlockSpare as usize];
    let kept = empty[1].min(spare.live);
    samples[Kind::TextureBlockSlack as usize] =
        Sample { live: spare.live - kept, count: spare.count.saturating_sub(empty[0]), made: 0, freed: 0 };
    samples[Kind::TextureBlockSpare as usize] = Sample { live: kept, count: empty[0].min(spare.count), ..spare };
}

const WASTE: [(Kind, bool); 9] = [
    (Kind::BeforeTwin, true),
    (Kind::BufferCopy, true),
    (Kind::Indirect, true),
    (Kind::Scratch, true),
    (Kind::UavPool, false),
    (Kind::AheadStore, false),
    (Kind::TwinTexture, true),
    (Kind::SwapChain, true),
    (Kind::RtScratch, true),
];

fn mb1(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1u64 << 20) as f64)
}

fn waste_line(samples: &[Sample; KINDS], asked: &[u64; KINDS]) -> String {
    let mut line = String::from("card ledger waste, MB asked / taken on the card (count):");
    let (mut all_asked, mut all_taken) = (0u64, 0u64);
    for (kind, counts) in WASTE {
        let s = samples[kind as usize];
        if s.live == 0 && s.count == 0 {
            continue;
        }
        let a = if counts { asked[kind as usize].min(s.live) } else { 0 };
        all_asked += a;
        all_taken += s.live;
        line.push_str(&format!(" {} {}/{} ({}),", NAMES[kind as usize].1, mb1(a), mb1(s.live), s.count));
    }
    let used = samples[Kind::TextureBlockUsed as usize].live;
    let blocks = used + samples[Kind::TextureBlockSpare as usize].live + samples[Kind::TextureBlockSlack as usize].live;
    if blocks > 0 {
        all_asked += used;
        all_taken += blocks;
        line.push_str(&format!(" tex-blocks {}/{},", mb1(used), mb1(blocks)));
    }
    line.pop();
    line.push_str(&format!("; past what was asked: {} MB", mb(all_taken.saturating_sub(all_asked))));
    line.truncate(LINE - 1);
    line
}

fn local(samples: &[Sample; KINDS]) -> u64 {
    NAMES.iter().filter(|(kind, _)| *kind != Kind::Shared).map(|(kind, _)| samples[*kind as usize].live).sum()
}

fn mb(bytes: u64) -> u64 {
    bytes.saturating_add(1 << 19) >> 20
}

fn lines(frame: u64, samples: &[Sample; KINDS], shared_by: &SharedSamples, memory: Option<[u64; 4]>) -> Vec<String> {
    let sum = local(samples);
    let shared = samples[Kind::Shared as usize];
    let (made, freed) = samples.iter().fold((0, 0), |(m, f), s| (m + s.made, f + s.freed));
    let dxgi = match memory {
        Some([budget, used, _, shared_used]) => {
            let unaccounted = i128::from(used) - i128::from(sum);
            let sign = if unaccounted < 0 { "-" } else { "" };
            format!(
                "DXGI local used {} of budget {} MB, unaccounted = used - sum = {sign}{} MB; shared: ours {} MB ({}), DXGI used {} MB",
                mb(used),
                mb(budget),
                mb(unaccounted.unsigned_abs() as u64),
                mb(shared.live),
                shared.count,
                mb(shared_used)
            )
        }
        None => format!("DXGI gave no figures; shared: ours {} MB ({})", mb(shared.live), shared.count),
    };
    let mut out = vec![format!(
        "card ledger, frame {frame}: sum {} MB on the card; {dxgi}; made {} MB, freed {} MB since the start",
        mb(sum),
        mb(made),
        mb(freed)
    )];
    let kinds: Vec<(String, u64, u64)> = NAMES
        .iter()
        .filter(|(kind, _)| *kind != Kind::Shared)
        .map(|&(kind, name)| (name.to_string(), samples[kind as usize].live, samples[kind as usize].count))
        .filter(|&(_, live, count)| live > 0 || count > 0)
        .collect();
    pack(&mut out, ["card ledger kinds, MB (count):", "card ledger kinds, the rest:"], kinds);
    let mut shared = Vec::new();
    for (o, uses) in shared_by.iter().enumerate() {
        for (u, &(live, count)) in uses.iter().enumerate() {
            if live > 0 || count > 0 {
                shared.push((format!("{}/{}", ORIGIN_NAMES[o], use_name(u)), live, count));
            }
        }
    }
    pack(&mut out, ["card ledger shared by origin/use, MB (count):", "card ledger shared, the rest:"], shared);
    out
}

fn pack(out: &mut Vec<String>, heads: [&str; 2], mut items: Vec<(String, u64, u64)>) {
    items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    const TAIL: usize = 40;
    let mut at = 0;
    for head in heads {
        if at == items.len() {
            break;
        }
        let mut line = String::from(head);
        while let Some((name, live, count)) = items.get(at) {
            let item = format!(" {name} {} ({count}),", mb(*live));
            if line.len() + item.len() + TAIL >= LINE {
                break;
            }
            line.push_str(&item);
            at += 1;
        }
        line.pop();
        out.push(line);
    }
    if at < items.len() {
        let rest: u64 = items[at..].iter().map(|&(_, live, _)| live).sum();
        let line = out.last_mut().expect("a line of items");
        line.push_str(&format!(", and {} more with {} MB", items.len() - at, mb(rest)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn the_waste_line_tells_asked_against_taken() {
        let l = Ledger::new();
        for _ in 0..3 {
            l.add_asked(Kind::BeforeTwin, 65536, 48);
        }
        l.add_asked(Kind::BeforeTwin, 4 * MIB, 0);
        l.asked_by(Kind::BeforeTwin, 96, 0);
        l.add_asked(Kind::UavPool, MIB, MIB);
        l.add(Kind::TextureBlockUsed, 48 * MIB);
        l.add(Kind::TextureBlockSpare, 16 * MIB);
        let s = l.samples();
        let line = waste_line(&s, &l.askeds());
        assert!(line.starts_with("card ledger waste, MB asked / taken on the card (count):"), "{line}");
        assert!(line.contains(" before-twin 0.0/4.2 (4)"), "{line}");
        assert!(line.contains(" uav-pool 0.0/1.0 (1)"), "{line}");
        assert!(line.contains(" tex-blocks 48.0/64.0"), "{line}");
        assert!(line.ends_with("; past what was asked: 21 MB"), "{line}");
        assert!(line.len() < LINE);
        l.asked_by(Kind::BeforeTwin, 0, 96);
        assert_eq!(l.askeds()[Kind::BeforeTwin as usize], 3 * 48);
    }

    #[test]
    fn asked_bytes_move_with_the_kind_and_leave_with_the_holder() {
        static L: Ledger = Ledger::new();
        let held = Held::new_asked_in(&L, Kind::AheadStore, 65536, 65536, Origin::Other, UNNAMED);
        let before = L.askeds();
        held.retag(Kind::BufferCopy);
        held.set_asked(1000);
        let after = L.askeds();
        assert_eq!(before[Kind::AheadStore as usize] - after[Kind::AheadStore as usize], 65536);
        assert_eq!(after[Kind::BufferCopy as usize] - before[Kind::BufferCopy as usize], 1000);
        drop(held);
        assert_eq!(L.askeds()[Kind::BufferCopy as usize], before[Kind::BufferCopy as usize]);
        let held = Held::new_asked_in(&L, Kind::PagedSpare, 10, 99, Origin::Other, UNNAMED);
        assert_eq!(held.asked.load(Relaxed), 10);
    }

    #[test]
    fn names_are_in_the_order_of_the_kinds() {
        for (i, (kind, name)) in NAMES.iter().enumerate() {
            assert_eq!(*kind as usize, i, "{name}");
        }
    }

    #[test]
    fn bytes_made_and_freed_add_up() {
        let l = Ledger::new();
        l.add(Kind::BufferCopy, 3 * MIB);
        l.add(Kind::BufferCopy, 5 * MIB);
        l.sub(Kind::BufferCopy, 3 * MIB);
        assert_eq!(l.samples()[Kind::BufferCopy as usize], Sample { live: 5 * MIB, count: 1, made: 8 * MIB, freed: 3 * MIB });
        l.sub(Kind::Window, MIB);
        assert_eq!(l.samples()[Kind::Window as usize], Sample { live: 0, count: 0, made: 0, freed: MIB });
    }

    #[test]
    fn a_resource_that_changes_hands_is_counted_once() {
        let l = Ledger::new();
        l.add(Kind::AheadStore, 65536);
        l.moved(Kind::AheadStore, Kind::BufferCopy, 65536);
        l.moved(Kind::BufferCopy, Kind::BufferCopy, 65536);
        let s = l.samples();
        assert_eq!((s[Kind::AheadStore as usize].live, s[Kind::AheadStore as usize].count), (0, 0));
        assert_eq!(s[Kind::BufferCopy as usize], Sample { live: 65536, count: 1, made: 65536, freed: 0 });
        assert_eq!(local(&s), 65536);
    }

    #[test]
    fn pieces_move_between_spare_and_used_and_the_block_stays_whole() {
        let l = Ledger::new();
        let (spare, used) = (Kind::TextureBlockSpare, Kind::TextureBlockUsed);
        l.add(spare, 64 * MIB);
        l.place(spare, used, 4 * MIB);
        l.place(spare, used, 8 * MIB);
        let s = l.samples();
        assert_eq!((s[spare as usize].live, s[spare as usize].count), (52 * MIB, 1));
        assert_eq!((s[used as usize].live, s[used as usize].count), (12 * MIB, 2));
        assert_eq!(local(&s), 64 * MIB);
        l.unplace(spare, used, 4 * MIB);
        l.unplace(spare, used, 8 * MIB);
        l.sub(spare, 64 * MIB);
        let s = l.samples();
        assert_eq!(local(&s), 0);
        assert_eq!(s[used as usize], Sample { live: 0, count: 0, made: 12 * MIB, freed: 12 * MIB });
    }

    #[test]
    fn the_report_tells_empty_blocks_from_slack() {
        let l = Ledger::new();
        let (spare, used) = (Kind::TextureBlockSpare, Kind::TextureBlockUsed);
        for _ in 0..3 {
            l.add(spare, 64 * MIB);
        }
        l.place(spare, used, 40 * MIB);
        let mut s = l.samples();
        split_spare(&mut s, [2, 128 * MIB]);
        assert_eq!((s[spare as usize].live, s[spare as usize].count), (128 * MIB, 2));
        assert_eq!((s[Kind::TextureBlockSlack as usize].live, s[Kind::TextureBlockSlack as usize].count), (24 * MIB, 1));
        assert_eq!(local(&s), 192 * MIB);
        let mut s = l.samples();
        split_spare(&mut s, [9, 900 * MIB]);
        assert_eq!(local(&s), 192 * MIB);
        assert_eq!(s[Kind::TextureBlockSlack as usize].live, 0);
    }

    #[test]
    fn a_kind_told_whole_replaces_what_it_was() {
        let l = Ledger::new();
        l.set(Kind::SwapChain, 90 * MIB, 3);
        l.set(Kind::SwapChain, 40 * MIB, 3);
        assert_eq!(l.samples()[Kind::SwapChain as usize], Sample { live: 40 * MIB, count: 3, made: 90 * MIB, freed: 50 * MIB });
    }

    #[test]
    fn held_bytes_leave_with_their_holder_under_the_kind_they_have_then() {
        static L: Ledger = Ledger::new();
        let before = L.samples();
        let held = Held::new_in(&L, Kind::External, 7 * MIB, Origin::Other, UNNAMED);
        held.retag(Kind::Indirect);
        let now = L.samples();
        assert_eq!(now[Kind::External as usize].live, before[Kind::External as usize].live);
        assert_eq!(now[Kind::Indirect as usize].live, before[Kind::Indirect as usize].live + 7 * MIB);
        drop(held);
        let now = L.samples();
        assert_eq!(now[Kind::Indirect as usize].live, before[Kind::Indirect as usize].live);
        assert_eq!(now[Kind::Indirect as usize].count, before[Kind::Indirect as usize].count);
    }

    #[cfg(windows)]
    #[test]
    fn the_heap_type_decides_between_card_and_shared() {
        use windows::Win32::Graphics::Direct3D12::*;
        let of = |kind: D3D12_HEAP_TYPE| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_DEFAULT), Kind::BufferCopy), Kind::BufferCopy);
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_UPLOAD), Kind::BufferCopy), Kind::Shared);
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_READBACK), Kind::OtherLocal), Kind::Shared);
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_GPU_UPLOAD), Kind::OtherLocal), Kind::OtherMapped);
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_GPU_UPLOAD), Kind::WindowMapped), Kind::WindowMapped);
        assert_eq!(object::kind_in(&of(D3D12_HEAP_TYPE_GPU_UPLOAD), Kind::BufferCopyMapped), Kind::BufferCopyMapped);
        let l0 = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        assert_eq!(object::kind_in(&l0, Kind::RtArena), Kind::Shared);
    }

    #[test]
    fn the_lines_give_the_sum_dxgi_and_the_difference() {
        let l = Ledger::new();
        l.add(Kind::TextureBlockUsed, 3000 * MIB);
        l.add(Kind::BufferCopy, 1000 * MIB);
        l.add(Kind::BufferCopy, 24 * MIB);
        l.add(Kind::AccelStructure, 400 * MIB);
        l.add(Kind::Shared, 2000 * MIB);
        let out = lines(1200, &l.samples(), &l.shared_samples(), Some([11_200 * MIB, 12_800 * MIB, 16_000 * MIB, 2_500 * MIB]));
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0],
            "card ledger, frame 1200: sum 4424 MB on the card; DXGI local used 12800 of budget 11200 MB, unaccounted = used - sum = 8376 MB; \
             shared: ours 2000 MB (1), DXGI used 2500 MB; made 6424 MB, freed 0 MB since the start"
        );
        assert_eq!(out[1], "card ledger kinds, MB (count): tex-block-used 3000 (1), buffer-copy 1024 (2), accel 400 (1)");
        let out = lines(1800, &l.samples(), &l.shared_samples(), Some([11_200 * MIB, 4_000 * MIB, 0, 0]));
        assert!(out[0].contains("unaccounted = used - sum = -424 MB"), "{}", out[0]);
        let out = lines(1800, &l.samples(), &l.shared_samples(), None);
        assert!(out[0].contains("DXGI gave no figures"), "{}", out[0]);
    }

    #[test]
    fn every_line_is_under_400_characters_with_every_kind_at_its_widest() {
        let l = Ledger::new();
        for (i, (kind, _)) in NAMES.iter().enumerate() {
            for _ in 0..3 {
                l.add(*kind, (90_000 + i as u64) * MIB);
            }
            l.set(*kind, (90_000 + i as u64) * MIB, 1_234_567);
        }
        let big = 99_999 * MIB;
        let out = lines(u64::from(u32::MAX), &l.samples(), &l.shared_samples(), Some([big, big, big, big]));
        assert!((2..=3).contains(&out.len()), "{out:?}");
        for line in &out {
            assert!(line.len() < LINE, "{} characters: {line}", line.len());
        }
        let last = out.last().unwrap();
        assert!(last.contains(" more with "), "{last}");
        let named = out[1..].iter().map(|line| line.matches(" (1234567)").count()).sum::<usize>();
        let more: usize = last.rsplit(", and ").next().unwrap().split(' ').next().unwrap().parse().unwrap();
        assert_eq!(named + more, KINDS - 1);
    }

    #[track_caller]
    fn entry(serial: u64, kind: Kind, bytes: u64, made: u64, used: u64) -> Entry {
        Entry {
            serial,
            kind,
            bytes,
            shape: Shape { dimension: 3, width: 2560, height: 1440, depth: 1, mips: 1, format: 10, samples: 1, flags: 1 },
            made_at: std::panic::Location::caller(),
            tagged_at: None,
            made,
            used,
        }
    }

    #[test]
    fn the_largest_listed_objects_come_first_with_their_age() {
        let entries = vec![
            entry(1, Kind::RenderTarget, 30 * MIB, 100, 1100),
            entry(2, Kind::TextureBlockUsed, 900 * MIB, 0, 0),
            entry(3, Kind::Scratch, 4 * MIB, 500, 500),
            entry(4, Kind::DepthTarget, 60 * MIB, 0, 1199),
        ];
        let out = top_lines(1200, &entries);
        assert_eq!(out.len(), 4, "{out:?}");
        assert!(out[0].starts_with("card ledger largest 1/3: depth-target 60.0 MB 2d 2560x1440x1 m1 s1 f10 fl0x1, made at cardledger.rs:"), "{}", out[0]);
        assert!(out[0].ends_with(", made 1200 frames ago, unused for 1 frames"), "{}", out[0]);
        assert!(out[1].contains("render-target 30.0 MB") && out[1].ends_with("unused for 100 frames"), "{}", out[1]);
        assert!(out[2].contains("scratch 4.0 MB") && out[2].ends_with("unused for 700 frames"), "{}", out[2]);
        assert_eq!(
            out[3],
            "card ledger unused, MB of kind (count) unused 60+ / 600+ frames: render-target 30 (1) 30 (1) / 0 (0), \
             depth-target 60 (1) 0 (0) / 0 (0), scratch 4 (1) 4 (1) / 4 (1)"
        );
        assert!(top_lines(1200, &[entry(5, Kind::TextureBlockUsed, MIB, 0, 0)]).is_empty());
    }

    #[test]
    fn at_most_25_largest_and_every_line_under_400_characters() {
        let mut entries = Vec::new();
        for i in 0..200u64 {
            let kind = LISTED[(i % LISTED.len() as u64) as usize];
            let mut e = entry(i + 1, kind, (i + 1) * 99_999 * MIB, 0, 0);
            e.shape = Shape {
                dimension: 4,
                width: u64::MAX,
                height: u32::MAX,
                depth: u32::MAX,
                mips: u32::MAX,
                format: u32::MAX,
                samples: u32::MAX,
                flags: u32::MAX,
            };
            e.tagged_at = Some(std::panic::Location::caller());
            entries.push(e);
        }
        let out = top_lines(u64::MAX, &entries);
        assert_eq!(out.len(), LISTED_MOST + 1);
        assert!(out[0].contains(" 1/25: "), "{}", out[0]);
        for line in &out {
            assert!(line.len() < LINE, "{} characters: {line}", line.len());
        }
    }

    #[test]
    fn a_newer_notice_of_one_object_keeps_its_entry() {
        let key = 0x10;
        let at = std::panic::Location::caller();
        let old = enter(key, Kind::RenderTarget, MIB, Shape::default(), at, 1);
        let new = enter(key, Kind::RenderTarget, 2 * MIB, Shape::default(), at, 2);
        leave(key, old);
        let bytes = |k| objects().as_ref().and_then(|m| m.get(&k).map(|e| e.bytes));
        assert_eq!(bytes(key), Some(2 * MIB));
        entry_retagged(key, old, Kind::Scratch, at, 3);
        assert_eq!(objects().as_ref().unwrap()[&key].kind, Kind::RenderTarget);
        entry_retagged(key, new, Kind::Scratch, at, 3);
        assert_eq!(objects().as_ref().unwrap()[&key].kind, Kind::Scratch);
        assert_eq!(objects().as_ref().unwrap()[&key].used, 3);
        leave(key, new);
        assert_eq!(bytes(key), None);
    }

    #[test]
    fn uses_are_numbered_after_the_kinds_in_the_order_of_their_names() {
        assert_eq!(Use::TitleCopy as usize, KINDS);
        assert_eq!(Use::TexBack as usize, USES - 1);
        assert_eq!(use_name(Use::CardRefused as usize), "card-refused");
        assert_eq!(use_name(Use::TexBack as usize), "tex-back");
        assert_eq!(use_name(UNNAMED as usize), "unnamed");
        assert_eq!(use_name(Kind::BufferCopy as usize), "buffer-copy");
    }

    #[test]
    fn shared_bytes_are_split_by_origin_and_use_and_move_with_the_use() {
        let l = Ledger::new();
        l.add(Kind::Shared, 8 * MIB);
        l.shared_add(Origin::PcMapped, UNNAMED, 8 * MIB);
        l.add(Kind::Shared, 2 * MIB);
        l.shared_add(Origin::Upload, Use::ListUpload as u8, 2 * MIB);
        l.shared_sub(Origin::PcMapped, UNNAMED, 8 * MIB);
        l.shared_add(Origin::PcMapped, Kind::BufferCopy as u8, 8 * MIB);
        let by = l.shared_samples();
        assert_eq!(by[Origin::PcMapped as usize][UNNAMED as usize], (0, 0));
        assert_eq!(by[Origin::PcMapped as usize][Kind::BufferCopy as usize], (8 * MIB, 1));
        assert_eq!(by[Origin::Upload as usize][Use::ListUpload as usize], (2 * MIB, 1));
        let sum: u64 = by.iter().flatten().map(|&(live, _)| live).sum();
        assert_eq!(sum, l.samples()[Kind::Shared as usize].live);
        let out = lines(600, &l.samples(), &by, None);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[1], "card ledger shared by origin/use, MB (count): pc-mapped/buffer-copy 8 (1), upload/list-upload 2 (1)");
    }

    #[test]
    fn a_held_shared_resource_leaves_under_the_use_it_has_then() {
        static L: Ledger = Ledger::new();
        let before = L.shared_samples();
        let held = Held::new_in(&L, Kind::Shared, 3 * MIB, Origin::Other, UNNAMED);
        held.set_use(Use::RtSpill as u8);
        let now = L.shared_samples();
        assert_eq!(now[Origin::Other as usize][Use::RtSpill as usize].0, before[Origin::Other as usize][Use::RtSpill as usize].0 + 3 * MIB);
        drop(held);
        assert_eq!(L.shared_samples()[Origin::Other as usize][Use::RtSpill as usize], before[Origin::Other as usize][Use::RtSpill as usize]);
        let card = Held::new_in(&L, Kind::Window, MIB, Origin::Other, UNNAMED);
        card.set_use(Use::Fetch as u8);
        assert_eq!(L.shared_samples()[Origin::Other as usize][Use::Fetch as usize], before[Origin::Other as usize][Use::Fetch as usize]);
    }

    #[test]
    fn shared_lines_stay_under_400_characters_with_every_origin_and_use() {
        let l = Ledger::new();
        for o in [Origin::Upload, Origin::ReadBack, Origin::PcMapped, Origin::UploadBlock, Origin::PcBlock, Origin::Other] {
            for u in 0..USES {
                l.shared_add(o, u as u8, 99_999 * MIB);
            }
        }
        let out = lines(600, &l.samples(), &l.shared_samples(), None);
        assert_eq!(out.len(), 3, "{out:?}");
        for line in &out {
            assert!(line.len() < LINE, "{} characters: {line}", line.len());
        }
        assert!(out[2].contains(" more with "), "{}", out[2]);
    }

    #[cfg(windows)]
    #[test]
    fn the_heap_type_says_where_shared_memory_was_made() {
        use windows::Win32::Graphics::Direct3D12::*;
        let of = |kind: D3D12_HEAP_TYPE| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        assert_eq!(object::origin_of(&of(D3D12_HEAP_TYPE_UPLOAD), false), Origin::Upload);
        assert_eq!(object::origin_of(&of(D3D12_HEAP_TYPE_UPLOAD), true), Origin::UploadBlock);
        assert_eq!(object::origin_of(&of(D3D12_HEAP_TYPE_READBACK), false), Origin::ReadBack);
        let l0 = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_CUSTOM, MemoryPoolPreference: D3D12_MEMORY_POOL_L0, ..Default::default() };
        assert_eq!(object::origin_of(&l0, false), Origin::PcMapped);
        assert_eq!(object::origin_of(&l0, true), Origin::PcBlock);
        assert_eq!(object::first_use(Kind::Shared, Kind::OtherLocal), Kind::OtherLocal as u8);
        assert_eq!(object::first_use(Kind::Shared, Kind::Shared), UNNAMED);
        assert_eq!(object::first_use(Kind::BufferCopy, Kind::BufferCopy), UNNAMED);
    }

    #[test]
    fn nothing_counted_is_one_line() {
        let out = lines(600, &Ledger::new().samples(), &Ledger::new().shared_samples(), None);
        assert_eq!(out, ["card ledger, frame 600: sum 0 MB on the card; DXGI gave no figures; shared: ours 0 MB (0); made 0 MB, freed 0 MB since the start"]);
    }

    #[test]
    fn mode_parses_env_values() {
        use std::ffi::OsStr;
        assert_eq!(parse_mode(None), Mode::Summary);
        assert_eq!(parse_mode(Some(OsStr::new("0"))), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("1"))), Mode::Full);
        assert_eq!(parse_mode(Some(OsStr::new("summary"))), Mode::Summary);
        assert_eq!(parse_mode(Some(OsStr::new(""))), Mode::Summary);
    }

    #[cfg(windows)]
    #[test]
    fn pool_fill_line_formats_buckets_and_stays_under_line() {
        let c = crate::pool::BlockCensus {
            blocks: 64,
            bytes: 4096 * MIB,
            free: 812 * MIB,
            resting: 16 * MIB,
            fill: [1, 3, 9, 21, 25, 5],
            fill_free: [64 * MIB, 150 * MIB, 300 * MIB, 250 * MIB, 48 * MIB, 0],
        };
        let line = pool_fill_line("texture", c);
        assert_eq!(
            line,
            "card ledger texture blocks: 64 holding 4096 MB (3268 live, 812 free, 16 resting); fill 1/3/9/21/25/5 (MB free 64/150/300/250/48/0)"
        );
        assert!(line.len() < LINE);

        let extreme = crate::pool::BlockCensus {
            blocks: u64::MAX,
            bytes: u64::MAX,
            free: u64::MAX / 2,
            resting: u64::MAX / 4,
            fill: [u64::MAX; 6],
            fill_free: [u64::MAX; 6],
        };
        assert!(pool_fill_line("shared buffer", extreme).len() < LINE);
    }

    #[cfg(windows)]
    #[test]
    fn windows_line_formats_spans_and_stays_under_line() {
        let w = crate::shadow::WindowSpan {
            sized: [10, 100 * MIB, 75 * MIB],
            unsized_asked: [5, 200 * MIB, 150 * MIB, 20 * MIB],
            never: [2, 12 * MIB],
        };
        let line = windows_line(w, (3, 18 * MIB));
        assert_eq!(
            line,
            "card ledger windows: sized 10 (100 MB, 75% in span); unsized 5 (200 MB, 75% to end, 10% between); never 2 (12 MB); taken over 3 (18 MB)"
        );
        assert!(line.len() < LINE);

        let extreme = crate::shadow::WindowSpan {
            sized: [u64::MAX; 3],
            unsized_asked: [u64::MAX; 4],
            never: [u64::MAX; 2],
        };
        assert!(windows_line(extreme, (u64::MAX, u64::MAX)).len() < LINE);
    }

    #[cfg(windows)]
    #[test]
    fn a_shader_visible_descriptor_heap_is_counted_until_it_goes() {
        use windows::Win32::Graphics::Direct3D12::*;
        static L: Ledger = Ledger::new();
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        let make = |flags| -> ID3D12DescriptorHeap {
            unsafe {
                device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 64,
                        Flags: flags,
                        NodeMask: 0,
                    })
                    .expect("descriptor heap")
            }
        };
        let visible = make(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE);
        let cpu_only = make(D3D12_DESCRIPTOR_HEAP_FLAG_NONE);
        let step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let expected = 64 * u64::from(step);
        assert!(expected > 0);
        object::descriptors_in(&L, &cpu_only);
        assert_eq!(L.samples()[Kind::DescriptorHeap as usize].live, 0);
        object::descriptors_in(&L, &visible);
        let s = L.samples()[Kind::DescriptorHeap as usize];
        assert_eq!((s.live, s.count), (expected, 1));
        drop(visible);
        let s = L.samples()[Kind::DescriptorHeap as usize];
        assert_eq!((s.live, s.count), (0, 0));
    }
}
