use std::sync::{Once, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F3, VK_F7, VK_F8};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetForegroundWindow, GetWindowThreadProcessId,
};

use super::font::{Canvas, Face, Rgb, border, bpp, layout_scale, s, shadow, text_px, theme, ui_scale};
use super::{Host, HostList, transition};
use crate::cardledger::Kind as CardKind;

const EVERY: Duration = Duration::from_millis(500);

const COLUMNS: u32 = 40;

const GRAPHS: usize = 4;
const HISTORY: usize = 240;
const GRAPH_NAMES: [&str; GRAPHS] = ["FPS/60", "CPU", "RAM/PC", "VRAM"];
const GRAPH_COLOURS: [Rgb; GRAPHS] = [theme::CYAN, theme::PINK, theme::AMBER, theme::MINT];

const PIECE_LEAST: u64 = 100 << 20;
const OTHER: &str = "OTH";
const DRIVER: &str = "DRV";

fn look(kind: CardKind) -> (&'static str, &'static str, Rgb) {
    use CardKind as K;
    match kind {
        K::TextureBlockUsed => ("TEX", "TEXTURES IN BLOCKS", theme::CYAN),
        K::TextureCommitted => ("TXC", "TEXTURES OF THEIR OWN", (70, 160, 255)),
        K::TiledTexture => ("TIL", "TILED TEXTURES", (140, 210, 235)),
        K::TextureBlockSpare | K::TextureBlockSlack => ("TXS", "EMPTY TEXTURE BLOCKS", (90, 140, 165)),
        K::RenderTarget => ("RT", "RENDER TARGETS", theme::PINK),
        K::DepthTarget => ("DS", "DEPTH TARGETS", (200, 120, 255)),
        K::UavTexture => ("UAV", "TEXTURES SHADERS WRITE", (255, 150, 220)),
        K::TwinTexture => ("TWN", "DEPTH COLOUR TWINS", (205, 110, 190)),
        K::AliasHeap => ("ALI", "ALIASED TARGET HEAPS", (235, 130, 180)),
        K::SwapChain => ("SWP", "SWAP CHAIN", (170, 155, 255)),
        K::Streamline => ("SL", "STREAMLINE (DLSS)", (150, 215, 60)),
        K::BufferCopy | K::BufferCopyMapped => ("BUF", "TITLE BUFFER COPIES", theme::AMBER),
        K::BeforeTwin => ("BTW", "BEFORE-WRITE HASHES", (215, 165, 110)),
        K::Window | K::WindowMapped => ("WIN", "TITLE MEMORY WINDOWS", (255, 140, 70)),
        K::PagedTiles => ("PGT", "PAGED BUFFER TILES", (245, 215, 120)),
        K::PagedSpare => ("PGS", "EMPTY PAGED TILES", (165, 145, 105)),
        K::AheadStore => ("AHD", "BUFFERS MADE AHEAD", (225, 185, 140)),
        K::AccelStructure => ("BVH", "RT ACCEL STRUCTURES", theme::MINT),
        K::RtArena => ("RTA", "RT ARENAS", (70, 205, 145)),
        K::RtScratch => ("RTS", "RT SCRATCH", (160, 240, 205)),
        K::RtLeaseSpare => ("RTL", "RT SCRATCH KEPT", (100, 155, 130)),
        K::Scratch => ("SCR", "SHADER SCRATCH", (255, 230, 100)),
        K::UavPool => ("UVP", "SHADER SCRATCH KEPT", (170, 160, 105)),
        K::Indirect => ("IND", "INDIRECT ARGUMENTS", (255, 200, 165)),
        K::DescriptorHeap => ("DSC", "DESCRIPTOR HEAPS", (200, 190, 160)),
        K::External => ("EXT", "OTHER LIBRARIES", theme::LABEL),
        K::OtherMapped | K::OtherLocal | K::Shared => (OTHER, OTHER_NAME, theme::MUTED),
    }
}

const OTHER_NAME: &str = "SMALL AND UNNAMED";
const DRIVER_NAME: &str = "DRIVER, DLSS (UNCOUNTED)";
const DRIVER_COLOUR: Rgb = (125, 118, 145);

#[derive(Clone, Debug, PartialEq)]
struct Piece {
    name: &'static str,
    full: &'static str,
    amount: u64,
    count: Option<u64>,
    color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Bytes,
    Micros,
}

fn largest_first(all: Vec<Piece>, least: u64, other: &'static str) -> Vec<Piece> {
    let (mut out, small): (Vec<Piece>, Vec<Piece>) = all.into_iter().partition(|p| p.name != OTHER && p.amount >= least);
    out.sort_by(|a, b| b.amount.cmp(&a.amount).then(a.name.cmp(b.name)));
    let amount: u64 = small.iter().map(|p| p.amount).sum();
    if amount > 0 {
        let count = small.iter().any(|p| p.count.is_some()).then(|| small.iter().filter_map(|p| p.count).sum());
        out.push(Piece { name: OTHER, full: other, amount, count, color: theme::MUTED });
    }
    out
}

fn pieces(kinds: &[(CardKind, u64, u64)], used: u64) -> Vec<Piece> {
    let mut all: Vec<Piece> = Vec::new();
    for &(kind, bytes, count) in kinds {
        let (name, full, color) = look(kind);
        match all.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                p.amount += bytes;
                p.count = p.count.map(|c| c + count);
            }
            None => all.push(Piece { name, full, amount: bytes, count: Some(count), color }),
        }
    }
    let sum: u64 = all.iter().map(|p| p.amount).sum();
    all.push(Piece { name: DRIVER, full: DRIVER_NAME, amount: used.saturating_sub(sum), count: None, color: DRIVER_COLOUR });
    largest_first(all, PIECE_LEAST, OTHER_NAME)
}

fn spans(pieces: &[Piece], whole: u64, x0: u32, x1: u32) -> Vec<(u32, u32)> {
    let across = u64::from(x1.saturating_sub(x0));
    let whole = whole.max(1);
    let mut at = x0;
    let mut out = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let wide = ((piece.amount * across + whole / 2) / whole).max(1) as u32;
        let end = (at + wide).min(x1);
        if at >= end {
            break;
        }
        out.push((at, end));
        at = end;
    }
    out
}

fn detail(piece: &Piece, unit: Unit) -> StatRow {
    let value = match (unit, piece.count) {
        (Unit::Bytes, Some(n)) => format!("{:.2} GB ({n})", piece.amount as f64 / (1u64 << 30) as f64),
        (Unit::Bytes, None) => format!("{:.2} GB", piece.amount as f64 / (1u64 << 30) as f64),
        (Unit::Micros, _) => format!("{:.1} MS", piece.amount as f64 / 1e3),
    };
    StatRow::Metric { label: piece.full.to_owned(), value, color: piece.color, bold: true, small: true }
}

const TARGET_US: u64 = 33_333;
const TIME_LEAST: u64 = 500;
const SMOOTH: f64 = 0.25;

const STAGES: [(&str, &str, Rgb, &[usize]); 10] = [
    ("STP", "LISTS' STEPS", theme::CYAN, &[2]),
    ("CPY", "COPIES IN CARD MEMORY", theme::PINK, &[4]),
    ("WW", "ASKING THE WRITE WATCH", theme::AMBER, &[0]),
    ("PLN", "PLANNING CARD STEPS", theme::MINT, &[12]),
    ("TB", "TITLE BYTES UNDER WRITES", (255, 140, 70), &[1]),
    ("SND", "SENDING THE LISTS", (170, 155, 255), &[5]),
    ("LCK", "SUBMISSION LOCK WAIT", theme::CORAL, &[11]),
    ("FLW", "WAITING FOR FLIGHTS", (200, 120, 255), &[13]),
    ("HEP", "HEAP RECORDS, SWEEP", (255, 230, 100), &[14, 15]),
    ("SNP", "SNAPSHOTS", (140, 210, 235), &[3]),
];
const AFTER: (&str, &str, Rgb) = ("AFT", "AFTER SENDING", (160, 240, 205));
const OUTSIDE: (&str, &str, Rgb) = ("OUT", "OUTSIDE SUBMISSIONS", DRIVER_COLOUR);
const TIME_OTHER: &str = "SMALL PARTS";
const TIMES: usize = STAGES.len() + 2;

fn time_samples(c: &[f64; COUNTERS], ms: f64) -> [f64; TIMES] {
    let mut out = [0.0; TIMES];
    for (out, (.., parts)) in out.iter_mut().zip(STAGES) {
        *out = parts.iter().map(|&i| c[SPLIT_AT + i]).sum::<f64>() / 1e3;
    }
    out[STAGES.len()] = c[AFTER_AT] / 1e3;
    let inside: f64 = out[..=STAGES.len()].iter().sum();
    out[STAGES.len() + 1] = (ms * 1e3 - inside).max(0.0);
    out
}

fn smoothed(smooth: Option<[f64; TIMES]>, new: [f64; TIMES]) -> [f64; TIMES] {
    match smooth {
        Some(old) => std::array::from_fn(|i| old[i] * (1.0 - SMOOTH) + new[i] * SMOOTH),
        None => new,
    }
}

fn time_pieces(t: &[f64; TIMES]) -> Vec<Piece> {
    let named = STAGES.iter().map(|&(name, full, color, _)| (name, full, color)).chain([AFTER, OUTSIDE]);
    let all = named.zip(t).map(|((name, full, color), &us)| Piece { name, full, amount: us.round() as u64, count: None, color }).collect();
    largest_first(all, TIME_LEAST, TIME_OTHER)
}

const UPLOADS: usize = 4;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_PANEL"))
}

pub(super) fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(asked()))
}

fn pressed() -> bool {
    static DOWN: AtomicBool = AtomicBool::new(false);
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F3)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return false;
    }
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

fn watch_f3() {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new().name("panel keys".into()).spawn(|| loop {
            std::thread::sleep(Duration::from_millis(10));
            if pressed() {
                shown().fetch_xor(true, Ordering::Relaxed);
            }
        });
    });
}

fn flush_pressed() -> Option<u8> {
    static DOWN: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let mut asked = None;
    let keys = [
        (VK_F8, crate::resource::FLUSH_SOFT),
        (VK_F7, crate::resource::FLUSH_HARD),
    ];
    for (was, (key, kind)) in DOWN.iter().zip(keys) {
        let down = unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        if !was.swap(down, Ordering::Relaxed) && down {
            asked = Some(kind);
        }
    }
    let kind = asked?;
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    (process == std::process::id()).then_some(kind)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Stats,
    Notice(u32, u32),
}

const STATS_WIDTH: u32 = 264;
const STATS_MOST: (u32, u32, u32) = (21, 7, 7);
const BARS: u32 = 2;

fn box_size(kind: Kind, pct: u32) -> (u32, u32) {
    let lp = layout_scale(pct);
    match kind {
        Kind::Stats => {
            let m = stats_measures(pct);
            let (rows, small, dividers) = STATS_MOST;
            let graphs = m.divider + GRAPHS as u32 * (m.graph + m.graph_gap) - m.graph_gap;
            let bars = m.graph_gap + BARS * (m.graph + m.graph_gap);
            (m.width, m.top + rows * m.step + small * m.small_step + dividers * m.divider + bars + graphs + m.bottom)
        }
        Kind::Notice(columns, lines) => {
            let (_, top, _, step) = notice_measures(pct);
            (s((columns.max(20) * 9 + 28).min(560), lp), top + lines.max(1) * step + s(6, lp))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Parts {
    fps: bool,
    game: bool,
    picture: bool,
    gpu: bool,
    memory: bool,
    cpu: bool,
    specs: bool,
    cost: bool,
    graphs: bool,
}

fn parts() -> Parts {
    let on = |var: &str, default: bool| match std::env::var(var).as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => default,
    };
    Parts {
        fps: on("LEILA_PANEL_FPS", true),
        game: on("LEILA_PANEL_GAME", true),
        picture: on("LEILA_PANEL_PICTURE", true),
        gpu: on("LEILA_PANEL_GPU", true),
        memory: on("LEILA_PANEL_MEMORY", true),
        cpu: on("LEILA_PANEL_CPU", true),
        specs: on("LEILA_PANEL_SPECS", true),
        cost: on("LEILA_PANEL_COST", false),
        graphs: on("LEILA_PANEL_GRAPHS", true),
    }
}

#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 28;
const SPLIT_AT: usize = 11;
const AFTER_AT: usize = SPLIT_AT + 16;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, COPY_BACK, PREPARING};
        #[cfg(feature = "diagnostics")]
        let recording = crate::copystat::peek(crate::copystat::C::RecordNs);
        #[cfg(not(feature = "diagnostics"))]
        let recording = 0;
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        let mut all = [0; COUNTERS];
        all[..SPLIT_AT].copy_from_slice(&[
            super::worked(),
            get(&CARD_CLOCK_US[0]),
            get(&CARD_CLOCK_US[1]),
            get(&CARD_CLOCK_US[2]),
            get(&PREPARING[3]),
            get(&COPY_BACK[0]),
            get(&COPY_BACK[1]),
            get(&crate::shadow::CARD_STATS[0]),
            crate::draw::dropped_now(),
            recording,
            crate::draw::drawn(),
        ]);
        for (i, to) in all[SPLIT_AT..AFTER_AT].iter_mut().enumerate() {
            *to = super::total(&super::SPLIT[i], &super::SPLIT_TAKEN[i]);
        }
        all[AFTER_AT] = super::total(&super::AFTER_SEND, &super::AFTER_SEND_TAKEN);
        Counters(all)
    }

    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

pub(super) fn process_memory() -> (u64, u64) {
    use crate::memcalls::ps::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

pub(super) fn pc_memory() -> (u64, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullTotalPhys, m.ullAvailPageFile)
}

fn cpu_times() -> (u64, u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (z(), z(), z(), z());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    let (mut idle, mut sys_kernel, mut sys_user) = (z(), z(), z());
    unsafe { GetSystemTimes(&mut idle, &mut sys_kernel, &mut sys_user) };
    (t(kernel) + t(user), t(idle), t(sys_kernel) + t(sys_user))
}

fn cpu_percent(before: (u64, u64, u64), now: (u64, u64, u64), seconds: f64, cores: f64) -> (f64, f64) {
    let ours = now.0.saturating_sub(before.0) as f64 / 1e7;
    let game = 100.0 * ours / (seconds * cores).max(1e-9);
    let (idle, all) = (now.1.saturating_sub(before.1) as f64, now.2.saturating_sub(before.2) as f64);
    let pc = if all > 0.0 { 100.0 * (all - idle) / all } else { 0.0 };
    (game.clamp(0.0, 100.0), pc.clamp(0.0, 100.0))
}

#[derive(Clone, Copy, Default)]
struct Pc {
    cpu_game: f64,
    cpu_pc: f64,
    free: u64,
    total: u64,
    commit_left: u64,
}

#[derive(Clone, Debug, PartialEq)]
enum StatRow {
    Metric { label: String, value: String, color: Rgb, bold: bool, small: bool },
    Line(String),
    Divider,
    Bar { name: &'static str, unit: Unit, pieces: Vec<Piece>, whole: u64, mark: u64, over: bool, hover: Option<usize> },
}

fn metric(label: &str, value: String, color: Rgb) -> StatRow {
    StatRow::Metric { label: label.to_owned(), value, color, bold: false, small: false }
}

fn generated(fps: f64, reading: crate::streamline::FramegenReading) -> StatRow {
    use crate::streamline::FramegenReading;
    let (label, value, color) = match reading {
        FramegenReading::Off => ("FRAME GEN".to_owned(), "OFF".to_owned(), theme::MUTED),
        FramegenReading::Dlss(None) => ("FRAME GEN".to_owned(), "WAITING FOR PRESENT".to_owned(), theme::AMBER),
        FramegenReading::Dlss(Some(per)) => (format!("FRAME GEN {per}X"), format!("SHOWN {:.1} FPS", fps * f64::from(per)), theme::MINT),
        FramegenReading::Fsr => ("FSR 3 FRAME GEN".to_owned(), "TARGET 2X".to_owned(), theme::MINT),
    };
    StatRow::Metric { label, value, color, bold: true, small: false }
}

fn upscaler(dlss: Option<(&str, Option<char>)>) -> StatRow {
    match dlss {
        Some((mode, Some(preset))) => metric("DLSS", format!("{mode}  PRESET {preset}").to_uppercase(), theme::CYAN),
        Some((mode, None)) => metric("DLSS", mode.to_uppercase(), theme::CYAN),
        None => metric("DLSS", "OFF  THE TITLE UPSCALES".to_owned(), theme::MUTED),
    }
}

struct Numbers {
    ms: f64,
    worst: f64,
    cost: f64,
    c: [f64; COUNTERS],
    pc: Pc,
    private: u64,
    budget: u64,
    windows_budget: u64,
    used: u64,
    shared: u64,
    card: Option<Vec<(CardKind, u64, u64)>>,
    submit: Vec<Piece>,
    console: &'static str,
    build: String,
    scene: Option<[u32; 2]>,
    output: [u32; 2],
    upscaler: StatRow,
    framegen: StatRow,
    hdr: Option<u32>,
    rays: (&'static str, bool),
    specs: Vec<String>,
}

fn rows(n: &Numbers, parts: Parts) -> Vec<StatRow> {
    let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    let size = |[w, h]: [u32; 2]| format!("{w}X{h}");
    let (ms, c, pc) = (n.ms, &n.c, n.pc);
    let idle = (c[1] / 1e3).min(ms);
    let fps = 1e3 / ms.max(0.001);
    let small = |label: &str, value: String| StatRow::Metric { label: label.to_owned(), value, color: theme::MUTED, bold: false, small: true };
    let mut groups: Vec<Vec<StatRow>> = Vec::new();
    if parts.fps {
        groups.push(vec![
            StatRow::Metric { label: "FPS".to_owned(), value: format!("{fps:.1}"), color: theme::CYAN, bold: true, small: false },
            metric("FRAME", format!("{ms:.1} MS"), theme::TEXT),
            metric("LONGEST", format!("{:.0} MS", n.worst), theme::MUTED),
        ]);
    }
    if parts.game {
        groups.push(vec![metric("CONSOLE", n.console.to_owned(), theme::TEXT), metric("BUILD", n.build.to_uppercase().chars().take(28).collect(), theme::MUTED)]);
    }
    if parts.picture {
        let mut group = Vec::new();
        if let Some(scene) = n.scene {
            group.push(metric("SCENE", size(scene), theme::TEXT));
        }
        let output = match n.hdr {
            Some(nits) => format!("{}  HDR {nits} NITS", size(n.output)),
            None => size(n.output),
        };
        group.push(metric("OUTPUT", output, theme::TEXT));
        group.push(n.upscaler.clone());
        group.push(n.framegen.clone());
        let (rays, on) = n.rays;
        group.push(StatRow::Metric { label: "RAY TRACING".to_owned(), value: rays.to_owned(), color: if on { theme::PINK } else { theme::MUTED }, bold: on, small: false });
        groups.push(group);
    }
    if parts.gpu {
        let dropped = if c[8] >= 1.0 { theme::CORAL } else { theme::MINT };
        groups.push(vec![
            metric("GPU BUSY", format!("{:.1} MS", ms - idle), theme::TEXT),
            metric("WAITS FOR GPU", format!("{:.1} MS", c[3] / 1e3), theme::TEXT),
            metric("DRAWS", format!("{:.0}", c[10]), theme::TEXT),
            metric("DROPPED", format!("{:.0}", c[8]), dropped),
        ]);
    }
    if parts.memory {
        let vram = if n.budget > 0 && n.used as f64 > n.budget as f64 * 0.85 { theme::CORAL } else { theme::TEXT };
        let label = if n.budget < n.windows_budget { "VRAM LIMIT" } else { "VRAM" };
        groups.push(vec![
            metric("GAME RAM", format!("{:.1} GB", gb(n.private)), theme::TEXT),
            metric(label, format!("{:.1}/{:.1} GB", gb(n.used), gb(n.budget)), vram),
            metric("SHARED", format!("{:.1} GB", gb(n.shared)), theme::MUTED),
        ]);
    }
    if parts.cpu {
        let free = if pc.free < (3u64 << 30) { theme::AMBER } else { theme::TEXT };
        groups.push(vec![
            metric("CPU GAME", format!("{:.0}%", pc.cpu_game), theme::TEXT),
            metric("CPU PC", format!("{:.0}%", pc.cpu_pc), theme::TEXT),
            metric("FREE RAM", format!("{:.1}/{:.0} GB", gb(pc.free), gb(pc.total)), free),
            small("RAM + PAGE FILE LEFT", format!("{:.1} GB", gb(pc.commit_left))),
            {
                let making = crate::pipeline::making();
                if making > 0 {
                    metric("SHADERS", format!("{making} COMPILING"), theme::AMBER)
                } else {
                    metric("SHADERS", "READY".to_owned(), theme::MUTED)
                }
            },
        ]);
    }
    if parts.specs && !n.specs.is_empty() {
        groups.push(n.specs.iter().map(|line| StatRow::Line(line.chars().take(COLUMNS as usize).collect())).collect());
    }
    if parts.cost {
        groups.push(vec![small("THIS PANEL", format!("{:.0} US A FRAME", n.cost))]);
    }
    let mut out = Vec::new();
    for group in groups {
        if !out.is_empty() {
            out.push(StatRow::Divider);
        }
        out.extend(group);
    }
    out
}

fn below(n: &Numbers, parts: Parts) -> Vec<StatRow> {
    let mut out = Vec::new();
    if !parts.graphs {
        return out;
    }
    if !n.submit.is_empty() {
        out.push(StatRow::Bar { name: "SUBMIT", unit: Unit::Micros, pieces: n.submit.clone(), whole: TARGET_US * 3 / 2, mark: TARGET_US, over: true, hover: None });
    }
    if let Some(kinds) = &n.card {
        let pieces = pieces(kinds, n.used);
        let whole = pieces.iter().map(|p| p.amount).sum::<u64>().max(n.budget).max(n.used);
        out.push(StatRow::Bar { name: "VRAM", unit: Unit::Bytes, pieces, whole, mark: n.budget, over: false, hover: None });
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn numbers(c: [f64; COUNTERS], ms: f64, worst: f64, cost: f64, pc: Pc, output: (u32, u32), host: &Host, parts: Parts) -> Numbers {
    let (_, private) = process_memory();
    let ([budget, used, _, shared], windows_budget) = host.video_memory_with_windows_budget().unwrap_or_default();
    let console = match crate::console::current() {
        crate::console::Console::SeriesS => "SERIES S",
        crate::console::Console::SeriesX => "SERIES X",
    };
    let dlss = crate::streamline::upscaled_lately();
    let rays = if crate::hwrt::active() {
        ("HARDWARE (DXR)", true)
    } else if std::env::var_os("LEILA_BVH_BUILDER").is_some_and(|v| v == "1") {
        ("SOFTWARE", true)
    } else {
        ("OFF", false)
    };
    Numbers {
        ms,
        worst,
        cost,
        c,
        pc,
        private,
        budget,
        windows_budget,
        used,
        shared,
        card: crate::cardledger::on_card(),
        submit: Vec::new(),
        console,
        build: env!("LEILA_BUILD").to_owned(),
        scene: dlss.map(|(_, scene, ..)| scene),
        output: dlss.map_or([output.0, output.1], |(_, _, out, _)| out),
        upscaler: upscaler(dlss.map(|(mode, _, _, preset)| (mode, preset))),
        framegen: generated(1e3 / ms.max(0.001), crate::streamline::framegen_reading()),
        hdr: crate::host::hdr_display_info().filter(|_| super::hdr_active()).map(|[_, max, _]| max.round() as u32),
        rays,
        specs: if parts.specs { super::specs::lines(host, COLUMNS as usize) } else { Vec::new() },
    }
}

#[derive(Clone, Copy)]
struct StatsMeasures {
    width: u32,
    pad: u32,
    top: u32,
    bottom: u32,
    face: u32,
    step: u32,
    small_face: u32,
    small_step: u32,
    divider: u32,
    divider_at: u32,
    graph: u32,
    graph_gap: u32,
}

fn stats_measures(pct: u32) -> StatsMeasures {
    let lp = layout_scale(pct);
    StatsMeasures {
        width: s(STATS_WIDTH, lp),
        pad: s(10, lp),
        top: bar(pct) + s(7, lp),
        bottom: s(7, lp),
        face: text_px(12, pct),
        step: s(15, lp),
        small_face: text_px(10, pct),
        small_step: s(13, lp),
        divider: s(7, lp),
        divider_at: s(2, lp),
        graph: s(14, lp),
        graph_gap: s(4, lp),
    }
}

#[derive(Debug, PartialEq)]
struct StatsPlaces {
    rows: Vec<u32>,
    graphs: Vec<u32>,
    below: Vec<u32>,
    height: u32,
}

const OVER_BG: Rgb = (64, 22, 40);

fn row_step(m: &StatsMeasures, row: &StatRow) -> u32 {
    match row {
        StatRow::Metric { small: false, .. } => m.step,
        StatRow::Metric { small: true, .. } | StatRow::Line(_) => m.small_step,
        StatRow::Divider => m.divider,
        StatRow::Bar { .. } => m.graph + m.graph_gap,
    }
}

fn stats_places(rows: &[StatRow], graphs: bool, below: &[StatRow], pct: u32) -> StatsPlaces {
    let m = stats_measures(pct);
    let mut y = m.top;
    let mut tops = Vec::with_capacity(rows.len());
    for row in rows {
        tops.push(y);
        y += row_step(&m, row);
    }
    if (graphs || !below.is_empty()) && !rows.is_empty() {
        y += m.divider;
    }
    let mut graph_tops = Vec::new();
    if graphs {
        for _ in 0..GRAPHS {
            graph_tops.push(y);
            y += m.graph + m.graph_gap;
        }
        y -= m.graph_gap;
        if !below.is_empty() {
            y += m.graph_gap;
        }
    }
    let mut below_tops = Vec::with_capacity(below.len());
    for row in below {
        below_tops.push(y);
        y += row_step(&m, row);
    }
    StatsPlaces { rows: tops, graphs: graph_tops, below: below_tops, height: y + m.bottom }
}

fn draw_row(c: &mut Canvas, row: &StatRow, y: u32, w: u32, pct: u32) {
    let m = stats_measures(pct);
    let line = border(pct);
    let shade = shadow(pct);
    let (left, right) = (m.pad as i32, (w - m.pad) as i32);
    match row {
        StatRow::Metric { label, value, color, bold, small } => {
            let px = if *small { m.small_face } else { m.face };
            let name = if *small { theme::MUTED } else { theme::LABEL };
            c.text(left, y as i32, label, Face::mono(px, false), name, shade);
            let room = right - left - c.text_width(label, Face::mono(px, false)) - c.text_width(" ", Face::mono(px, false));
            let value = c.fitted(value, Face::mono(px, *bold), room);
            c.text_right(right, y as i32, value, Face::mono(px, *bold), *color, shade);
        }
        StatRow::Line(text) => {
            let face = Face::mono(m.small_face, false);
            let text = c.fitted(text, face, right - left);
            c.text(left, y as i32, text, face, theme::MUTED, shade);
        }
        StatRow::Divider => c.fill_rect(m.pad, y + m.divider_at, w - m.pad, y + m.divider_at + line, theme::DIVIDER),
        StatRow::Bar { name, pieces, whole, mark, over, hover, .. } => {
            let (x0, x1) = (m.pad, w - m.pad);
            let whole = (*whole).max(1);
            let at_mark = x0 + (mark.min(&whole) * u64::from(x1 - x0) / whole) as u32;
            c.fill_rect(x0, y, x1, y + m.graph, theme::GRAPH_BG);
            if *over {
                c.fill_rect(at_mark, y, x1, y + m.graph, OVER_BG);
            }
            let face = Face::mono(text_px(9, pct), true);
            for (i, (piece, &(at, end))) in pieces.iter().zip(&spans(pieces, whole, x0, x1)).enumerate() {
                let right = if end - at > 2 { end - line.max(1) } else { end };
                c.fill_rect(at, y, right, y + m.graph, piece.color);
                if c.text_width(piece.name, face) + 2 <= (right - at) as i32 {
                    c.text(at as i32 + 2, y as i32, piece.name, face, theme::BG, 0);
                }
                if *hover == Some(i) {
                    c.fill_rect(at, y + m.graph - 2 * line, right, y + m.graph, theme::TEXT);
                }
            }
            if *mark > 0 && (*over || *mark < whole) {
                c.fill_rect(at_mark, y, (at_mark + line).min(x1), y + m.graph, theme::TEXT);
            }
            let cut = pieces.iter().map(|p| p.amount).sum::<u64>() > whole;
            let patch = c.text_width(name, face).max(0) as u32 + 2 * line + 2;
            c.fill_rect(x1.saturating_sub(patch).max(x0), y, x1, y + (face.px + 2 * line).min(m.graph), theme::GRAPH_BG);
            c.text_right(x1 as i32 - 2, y as i32, name, face, if cut { theme::CORAL } else { theme::TEXT }, 0);
        }
    }
}

fn render_stats(rows: &[StatRow], graphs: Option<&[Vec<f32>]>, below: &[StatRow], pct: u32) -> Option<(Canvas, u32)> {
    let (w, most) = box_size(Kind::Stats, pct);
    let mut c = Canvas::new(w, most)?;
    let m = stats_measures(pct);
    let places = stats_places(rows, graphs.is_some(), below, pct);
    let height = places.height.min(most);
    let line = border(pct);

    c.leila_frame(w, height, pct);

    for (row, &y) in rows.iter().zip(&places.rows) {
        draw_row(&mut c, row, y, w, pct);
    }
    if let (Some(&first), false) = (places.graphs.first().or(places.below.first()), rows.is_empty()) {
        let at = first - m.divider + m.divider_at;
        c.fill_rect(m.pad, at, w - m.pad, at + line, theme::DIVIDER);
    }
    if let Some(history) = graphs {
        let (x0, x1) = (m.pad, w - m.pad);
        let across = x1 - x0;
        for (i, &top) in places.graphs.iter().enumerate() {
            c.fill_rect(x0, top, x1, top + m.graph, theme::GRAPH_BG);
            let samples = history.get(i).map_or(&[][..], Vec::as_slice);
            for dx in 0..across {
                let back = ((across - 1 - dx) as usize * HISTORY) / across as usize;
                let Some(&value) = samples.len().checked_sub(1 + back).and_then(|k| samples.get(k)) else { continue };
                let high = (value.clamp(0.0, 1.0) * m.graph as f32).round() as u32;
                c.fill_rect(x0 + dx, top + m.graph - high, x0 + dx + 1, top + m.graph, GRAPH_COLOURS[i]);
            }
            let face = Face::mono(text_px(9, pct), true);
            let patch = c.text_width(GRAPH_NAMES[i], face).max(0) as u32 + 2 * line + 2;
            c.fill_rect(x0, top, (x0 + patch).min(x1), top + (face.px + 2 * line).min(m.graph), theme::GRAPH_BG);
            c.text(x0 as i32 + 2, top as i32, GRAPH_NAMES[i], face, theme::TEXT, 0);
        }
    }
    for (row, &y) in below.iter().zip(&places.below) {
        draw_row(&mut c, row, y, w, pct);
    }
    Some((c, height))
}

fn bar_hover(rows: &[StatRow], graphs: bool, below: &[StatRow], pct: u32, mouse: (u32, u32)) -> Option<(usize, usize)> {
    let m = stats_measures(pct);
    let places = stats_places(rows, graphs, below, pct);
    let bars = below.iter().zip(&places.below).filter_map(|(row, &top)| match row {
        StatRow::Bar { pieces, whole, .. } => Some((pieces, *whole, top)),
        _ => None,
    });
    bars.enumerate().find_map(|(i, (pieces, whole, top))| {
        if !(top..top + m.graph).contains(&mouse.1) {
            return None;
        }
        let part = spans(pieces, whole, m.pad, m.width - m.pad).iter().position(|&(at, end)| (at..end).contains(&mouse.0))?;
        Some((i, part))
    })
}

fn cursor_shown() -> bool {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut info) != 0 && info.flags & CURSOR_SHOWING != 0 }
}

fn hovered(below: &[StatRow], hover: Option<(usize, usize)>) -> Vec<StatRow> {
    let mut out = Vec::with_capacity(below.len() + 1);
    let mut bars = 0;
    for row in below {
        let mut row = row.clone();
        let mut told = None;
        if let StatRow::Bar { pieces, unit, hover: mark, .. } = &mut row {
            if let Some((bar, part)) = hover
                && bar == bars
                && let Some(piece) = pieces.get(part)
            {
                *mark = Some(part);
                told = Some(detail(piece, *unit));
            }
            bars += 1;
        }
        out.push(row);
        out.extend(told);
    }
    out
}

fn bar(pct: u32) -> u32 {
    s(3, layout_scale(pct))
}

fn notice_measures(pct: u32) -> (u32, u32, u32, u32) {
    let lp = layout_scale(pct);
    (s(14, lp), bar(pct) + s(9, lp), text_px(13, pct), s(18, lp))
}

fn render_notice(lines: &[String], kind: Kind, pct: u32) -> Option<Canvas> {
    let (w, h) = box_size(kind, pct);
    let columns = match kind {
        Kind::Notice(columns, _) => columns as usize,
        _ => NOTICE_COLUMNS as usize,
    };
    let mut c = Canvas::new(w, h)?;
    let (left, top, px, step) = notice_measures(pct);
    c.leila_frame(w, h, pct);
    for (i, line) in lines.iter().enumerate() {
        let text: String = line.chars().take(columns).collect();
        let face = Face::mono(px, i == 0);
        let text = c.fitted(&text, face, (w - 2 * left) as i32);
        let color = if i == 0 { theme::CYAN } else { theme::TEXT };
        c.text(left as i32, (top + i as u32 * step) as i32, text, face, color, shadow(pct));
    }
    Some(c)
}

struct Buffers {
    blend: bool,
    format: DXGI_FORMAT,
    pct: u32,
    width: u32,
    height: u32,
    drawn: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
}

unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, kind: Kind, format: DXGI_FORMAT, pct: u32) -> Option<Buffers> {
        Self::new_for(host, kind, format, pct, false)
    }

    fn new_for(host: &Host, kind: Kind, format: DXGI_FORMAT, pct: u32, blend: bool) -> Option<Buffers> {
        let (width, height) = box_size(kind, pct);
        let bytes_each = if blend { 4 } else { bpp(format)? };
        let pitch = (width * bytes_each).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        let card = card?;
        crate::cardledger::made(&host.device, &card, crate::cardledger::Kind::OtherLocal);
        Some(Buffers { blend, format, pct, width, height, drawn: height, pitch, uploads, card, turn: 0, fresh: false })
    }

    fn write(&mut self, canvas: &Canvas, drawn: u32) {
        if (canvas.width, canvas.height) != (self.width, self.height) {
            return;
        }
        let picture = if self.blend { canvas.pack_see(self.pitch as usize, theme::BG) } else { canvas.pack(self.format, self.pitch as usize) };
        let Some(picture) = picture else { return };
        self.drawn = drawn.min(self.height);
        self.turn = (self.turn + 1) % UPLOADS;
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }

    fn copy(&mut self, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, at: (u32, u32), (width, height): (u32, u32)) {
        let (w, h) = (self.width, self.drawn);
        if at.0 >= width || at.1 >= height {
            return;
        }
        unsafe {
            if std::mem::take(&mut self.fresh) {
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                crate::barstat::rb(list, &[transition(&self.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: self.width,
                            Height: self.height,
                            Depth: 1,
                            RowPitch: self.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w.min(width - at.0), bottom: h.min(height - at.1), back: 1 };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

fn corner(pct: u32, (w, h): (u32, u32), (width, height): (u32, u32), right: bool) -> (u32, u32) {
    let margin = s(10, layout_scale(pct));
    (super::menu::hud_x(right, w, width, margin), margin.min(height.saturating_sub(h)))
}

pub(super) struct Panel {
    since: Instant,
    frames: u32,
    last: Instant,
    worst: f64,
    cost: Duration,
    before: Counters,
    rows: Vec<StatRow>,
    graphs: bool,
    below: Vec<StatRow>,
    made: bool,
    changed: bool,
    buffers: Option<Buffers>,
    failed: bool,
    failed_at: Option<(DXGI_FORMAT, u32)>,
    output: (u32, u32),
    history: Vec<Vec<f32>>,
    hover: Option<(usize, usize)>,
    shown_below: Vec<StatRow>,
    times: Option<[f64; TIMES]>,
    cpu: Option<((u64, u64, u64), Instant)>,
}

impl Panel {
    pub(super) fn new() -> Panel {
        watch_f3();
        let now = Instant::now();
        Panel {
            since: now,
            frames: 0,
            last: now,
            worst: 0.0,
            cost: Duration::ZERO,
            before: Counters::default(),
            rows: Vec::new(),
            graphs: false,
            below: Vec::new(),
            made: false,
            changed: false,
            buffers: None,
            failed: false,
            failed_at: None,
            output: (0, 0),
            history: vec![Vec::new(); GRAPHS],
            hover: None,
            shown_below: Vec::new(),
            times: None,
            cpu: None,
        }
    }

    fn sample(&mut self, fps: f64, host: &Host) -> Pc {
        let now = (cpu_times(), Instant::now());
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let (cpu_game, cpu_pc) = match self.cpu.replace(now) {
            Some((before, at)) => cpu_percent(before, now.0, (now.1 - at).as_secs_f64(), cores),
            None => (0.0, 0.0),
        };
        let (free, total, commit_left) = pc_memory();
        let (_, private) = process_memory();
        let [budget, used, ..] = host.video_memory().unwrap_or_default();
        let ratio = |a: u64, b: u64| if b == 0 { 0.0 } else { a as f32 / b as f32 };
        let samples = [(fps / 60.0) as f32, (cpu_game / 100.0) as f32, ratio(private, total), ratio(used, budget)];
        for (graph, sample) in self.history.iter_mut().zip(samples) {
            if graph.len() == HISTORY {
                graph.remove(0);
            }
            graph.push(sample);
        }
        Pc { cpu_game, cpu_pc, free, total, commit_left }
    }

    pub(super) fn frame(&mut self, line: bool) {
        if let Some(kind) = flush_pressed() {
            crate::resource::ask_flush(kind);
        }
        if !shown().load(Ordering::Relaxed) {
            self.frames = 0;
            return;
        }
        let now = Instant::now();
        if self.frames == 0 {
            (self.since, self.last, self.worst, self.before) = (now, now, 0.0, Counters::now());
            self.times = None;
        }
        self.frames += 1;
        self.worst = self.worst.max((now - self.last).as_secs_f64() * 1e3);
        self.last = now;
        let elapsed = now - self.since;
        if elapsed < EVERY && !(line && elapsed * 2 >= EVERY) {
            return;
        }
        let Some(host) = super::host() else { return };
        let frames = f64::from(self.frames);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;
        let cost = self.cost.as_secs_f64() * 1e6 / frames;
        let ms = elapsed.as_secs_f64() * 1e3 / frames;
        let pc = self.sample(1e3 / ms.max(0.001), host);
        let parts = parts();
        let mut numbers = numbers(c, ms, self.worst, cost, pc, self.output, host, parts);
        let times = smoothed(self.times, time_samples(&c, ms));
        self.times = Some(times);
        numbers.submit = time_pieces(&times);
        self.rows = rows(&numbers, parts);
        self.below = below(&numbers, parts);
        self.shown_below = hovered(&self.below, self.hover);
        self.graphs = parts.graphs;
        self.made = true;
        self.changed = true;
        (self.since, self.frames, self.worst) = (now, 0, 0.0);
        self.cost = now.elapsed();
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        let pct = ui_scale(height);
        if self.failed && self.failed_at == Some((format, pct)) {
            return;
        }
        if !shown().load(Ordering::Relaxed) || !self.made || (self.rows.is_empty() && !self.graphs && self.below.is_empty()) {
            return;
        }
        let began = Instant::now();
        self.output = (width, height);
        #[cfg(any(feature = "diagnostics", feature = "record"))]
        let _ours = crate::replay::record::unrecorded();
        let solid = super::overlay::solid().filter(|_| super::overlay::takes(format));
        let blend = solid.is_some();
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.pct, b.blend) != (format, pct, blend)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new_for(host, Kind::Stats, format, pct, blend);
            self.failed = self.buffers.is_none();
            self.failed_at = self.failed.then_some((format, pct));
            self.changed = true;
        }
        let Some(buffers) = &mut self.buffers else { return };
        let right = super::menu::hud_right().load(Ordering::Relaxed);
        if self.below.iter().any(|r| matches!(r, StatRow::Bar { .. })) {
            let at = corner(pct, (buffers.width, buffers.drawn), (width, height), right);
            let hover = cursor_shown()
                .then(|| super::menu::cursor_on((width, height)))
                .flatten()
                .and_then(|(x, y)| Some((x.checked_sub(at.0)?, y.checked_sub(at.1)?)))
                .filter(|&(x, y)| x < buffers.width && y < buffers.drawn)
                .and_then(|mouse| bar_hover(&self.rows, self.graphs, &self.shown_below, pct, mouse));
            if hover != self.hover {
                self.hover = hover;
                self.shown_below = hovered(&self.below, hover);
                self.changed = true;
            }
        }
        if std::mem::take(&mut self.changed)
            && let Some((canvas, drawn)) = render_stats(&self.rows, self.graphs.then_some(&self.history[..]), &self.shown_below, pct)
        {
            buffers.write(&canvas, drawn);
        }
        let size = (buffers.width, buffers.drawn);
        let at = corner(pct, size, (width, height), right);
        match solid {
            Some(solid) => {
                unsafe {
                    if std::mem::take(&mut buffers.fresh) {
                        list.list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                        crate::barstat::rb(&list.list, &[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
                    }
                }
                if !super::overlay::draw(host, list, back, format, (width, height), &buffers.card, buffers.pitch, at, size, solid) {
                    unsafe { std::env::remove_var("LEILA_PANEL_SEE") };
                    self.changed = true;
                }
            }
            None => buffers.copy(&list.list, back, at, (width, height)),
        }
        self.cost += began.elapsed();
    }
}

const NOTICE_FOR: Duration = Duration::from_secs(30);
const NOTICE_COLUMNS: u32 = 52;

pub(super) struct Notice {
    lines: Vec<String>,
    kind: Kind,
    since: Option<Instant>,
    buffers: Option<Buffers>,
    written: bool,
    done: bool,
}

impl Notice {
    pub(super) fn new() -> Notice {
        let lines: Vec<String> = super::menu::warmup_seconds()
            .map(super::menu::warmup_notice)
            .unwrap_or_default()
            .into_iter()
            .map(|l| l.to_ascii_uppercase())
            .collect();
        let columns = lines.iter().map(|l| l.chars().count() as u32).max().unwrap_or(0).min(NOTICE_COLUMNS);
        let kind = Kind::Notice(columns, lines.len() as u32);
        Notice { done: lines.is_empty(), lines, kind, since: None, buffers: None, written: false }
    }

    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        if self.done {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() > NOTICE_FOR {
            std::mem::forget(self.buffers.take());
            self.done = true;
            return;
        }
        #[cfg(any(feature = "diagnostics", feature = "record"))]
        let _ours = crate::replay::record::unrecorded();
        let pct = ui_scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.pct) != (format, pct)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, self.kind, format, pct);
            self.written = false;
            if self.buffers.is_none() {
                self.done = true;
                return;
            }
        }
        let Some(buffers) = &mut self.buffers else { return };
        if !std::mem::replace(&mut self.written, true)
            && let Some(canvas) = render_notice(&self.lines, self.kind, pct)
        {
            buffers.write(&canvas, canvas.height);
        }
        let at = (width.saturating_sub(buffers.width) / 2, s(18, layout_scale(pct)));
        buffers.copy(&list.list, back, at, (width, height));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCALES: [u32; 6] = [50, 95, 100, 117, 156, 275];

    #[test]
    fn a_re_shown_panel_starts_its_window_over() {
        let was = shown().load(Ordering::Relaxed);
        shown().store(true, Ordering::Relaxed);
        let mut p = Panel::new();
        p.frame(false);
        shown().store(false, Ordering::Relaxed);
        p.frame(false);
        p.last -= Duration::from_millis(800);
        p.since -= Duration::from_millis(800);
        shown().store(true, Ordering::Relaxed);
        p.frame(false);
        assert_eq!(p.worst, 0.0, "the hidden gap became a frame time");
        assert_eq!(p.frames, 1);
        shown().store(was, Ordering::Relaxed);
    }

    #[test]
    fn characters_are_drawn_and_line_up() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./-%:()+,").collect();
        let mut c = Canvas::new(64, 64).expect("a canvas");
        for pct in SCALES {
            let face = Face::mono(stats_measures(pct).face, false);
            let wide = c.text_width("0", face);
            assert!(wide > 0);
            for &ch in &used {
                let text = (ch as char).to_string();
                assert_eq!(c.text_width(&text, face), wide, "{text} at {pct}%");
                c.clear(theme::BG);
                c.text(8, 8, &text, face, theme::TEXT, 0);
                assert!((0..64).any(|x| (0..64).any(|y| c.pixel(x, y) != theme::BG)), "{text} is not drawn at {pct}%");
            }
        }
    }

    fn label_and_value(row: &StatRow) -> (&str, &str) {
        match row {
            StatRow::Metric { label, value, .. } => (label, value),
            other => panic!("not a metric: {other:?}"),
        }
    }

    #[test]
    fn generated_frames_are_told() {
        use crate::streamline::FramegenReading::*;
        let told = |fps: f64, reading| {
            let row = generated(fps, reading);
            let (label, value) = label_and_value(&row);
            format!("{label}: {value}")
        };
        assert_eq!(told(27.5, Off), "FRAME GEN: OFF");
        assert_eq!(told(27.5, Dlss(None)), "FRAME GEN: WAITING FOR PRESENT");
        assert_eq!(told(27.5, Dlss(Some(0))), "FRAME GEN 0X: SHOWN 0.0 FPS");
        assert_eq!(told(27.5, Dlss(Some(1))), "FRAME GEN 1X: SHOWN 27.5 FPS");
        assert_eq!(told(27.5, Dlss(Some(2))), "FRAME GEN 2X: SHOWN 55.0 FPS");
        assert_eq!(told(27.5, Fsr), "FSR 3 FRAME GEN: TARGET 2X");
        rows_fit(&[generated(999.9, Dlss(Some(6))), generated(27.5, Dlss(None)), generated(27.5, Fsr)]);
    }

    #[test]
    fn the_upscaler_is_told() {
        assert_eq!(label_and_value(&upscaler(Some(("quality", Some('K'))))), ("DLSS", "QUALITY  PRESET K"));
        assert_eq!(label_and_value(&upscaler(Some(("ultra performance", None)))), ("DLSS", "ULTRA PERFORMANCE"));
        assert_eq!(label_and_value(&upscaler(None)), ("DLSS", "OFF  THE TITLE UPSCALES"));
        rows_fit(&[upscaler(Some(("ultra performance", Some('M')))), upscaler(None)]);
    }

    fn rows_fit(rows: &[StatRow]) {
        let mut c = Canvas::new(8, 8).expect("a canvas");
        for pct in SCALES {
            let m = stats_measures(pct);
            let room = (m.width - 2 * m.pad) as i32;
            for row in rows {
                match row {
                    StatRow::Metric { label, value, bold, small, .. } => {
                        let px = if *small { m.small_face } else { m.face };
                        let gap = c.text_width(" ", Face::mono(px, false));
                        let wide = c.text_width(label, Face::mono(px, false)) + gap + c.text_width(value, Face::mono(px, *bold));
                        assert!(wide <= room, "{label} {value}: {wide} of {room} pixels at {pct}%");
                    }
                    StatRow::Line(text) => {
                        let wide = c.text_width(text, Face::mono(m.small_face, false));
                        assert!(wide <= room, "{text}: {wide} of {room} pixels at {pct}%");
                    }
                    StatRow::Divider | StatRow::Bar { .. } => {}
                }
            }
        }
    }

    fn fullest() -> Numbers {
        let mut c = [0.0; COUNTERS];
        (c[1], c[3], c[8], c[10]) = (1.0e6, 9_999_900.0, 99_999.0, 999_999.0);
        Numbers {
            ms: 9999.9,
            worst: 99_999.0,
            cost: 99_999.0,
            c,
            pc: Pc { cpu_game: 100.0, cpu_pc: 100.0, free: 127 << 30, total: 128 << 30, commit_left: 199 << 30 },
            private: 99 << 30,
            budget: 48 << 30,
            windows_budget: 48 << 30,
            used: 47 << 30,
            shared: 99 << 30,
            card: Some(vec![
                (CardKind::TextureBlockUsed, 12 << 30, 99_999),
                (CardKind::RenderTarget, 9 << 30, 99_999),
                (CardKind::BufferCopy, 8 << 30, 99_999),
                (CardKind::AccelStructure, 6 << 30, 99_999),
                (CardKind::DepthTarget, 3 << 30, 99_999),
                (CardKind::UavTexture, 2 << 30, 99_999),
                (CardKind::Scratch, 1 << 30, 99_999),
                (CardKind::SwapChain, 1 << 30, 99_999),
                (CardKind::Window, 1 << 30, 99_999),
                (CardKind::TextureBlockSpare, 1 << 30, 99_999),
                (CardKind::Indirect, 50 << 20, 99_999),
            ]),
            submit: time_pieces(&std::array::from_fn(|i| 9_000.0 * (i + 1) as f64)),
            console: "SERIES X",
            build: "v2026.11.30.01-123-and-more-than-fits".to_owned(),
            scene: Some([3840, 2160]),
            output: [7680, 4320],
            upscaler: upscaler(Some(("ultra performance", Some('M')))),
            framegen: generated(999.9, crate::streamline::FramegenReading::Dlss(Some(6))),
            hdr: Some(400),
            rays: ("HARDWARE (DXR)", true),
            specs: vec!["W".repeat(COLUMNS as usize + 5); 4],
        }
    }

    const ALL: Parts = Parts { fps: true, game: true, picture: true, gpu: true, memory: true, cpu: true, specs: true, cost: true, graphs: true };
    const NONE: Parts = Parts { fps: false, game: false, picture: false, gpu: false, memory: false, cpu: false, specs: false, cost: false, graphs: false };

    #[test]
    fn the_parts_shown_make_the_rows() {
        let n = fullest();
        let labels = |parts: Parts| -> Vec<String> {
            rows(&n, parts)
                .iter()
                .map(|r| match r {
                    StatRow::Metric { label, .. } => label.clone(),
                    StatRow::Line(text) => format!("LINE {}", text.len()),
                    StatRow::Divider => "-".to_owned(),
                    StatRow::Bar { .. } => "BAR".to_owned(),
                })
                .collect()
        };
        assert!(labels(NONE).is_empty());
        assert_eq!(labels(Parts { fps: true, ..NONE }), ["FPS", "FRAME", "LONGEST"]);
        assert_eq!(labels(Parts { game: true, ..NONE }), ["CONSOLE", "BUILD"]);
        assert_eq!(labels(Parts { picture: true, ..NONE }), ["SCENE", "OUTPUT", "DLSS", "FRAME GEN 6X", "RAY TRACING"]);
        assert_eq!(labels(Parts { gpu: true, ..NONE }), ["GPU BUSY", "WAITS FOR GPU", "DRAWS", "DROPPED"]);
        assert_eq!(labels(Parts { memory: true, ..NONE }), ["GAME RAM", "VRAM", "SHARED"]);
        let names = |rows: &[StatRow]| rows.iter().map(|r| match r {
            StatRow::Bar { name, .. } => *name,
            _ => "?",
        }).collect::<Vec<_>>();
        assert_eq!(names(&below(&n, Parts { graphs: true, ..NONE })), ["SUBMIT", "VRAM"]);
        assert_eq!(names(&below(&Numbers { submit: Vec::new(), ..fullest() }, ALL)), ["VRAM"]);
        assert!(below(&n, Parts { graphs: false, ..ALL }).is_empty());
        assert_eq!(names(&below(&Numbers { card: None, ..fullest() }, ALL)), ["SUBMIT"]);
        assert_eq!(labels(Parts { cpu: true, ..NONE }), ["CPU GAME", "CPU PC", "FREE RAM", "RAM + PAGE FILE LEFT", "SHADERS"]);
        assert_eq!(labels(Parts { specs: true, ..NONE }), ["LINE 40"; 4]);
        assert_eq!(labels(Parts { cost: true, ..NONE }), ["THIS PANEL"]);
        assert_eq!(labels(Parts { fps: true, cost: true, ..NONE }), ["FPS", "FRAME", "LONGEST", "-", "THIS PANEL"]);
        let all = labels(ALL);
        assert_eq!(all.iter().filter(|l| *l == "-").count(), 7);
        assert!(all.first().is_some_and(|l| l != "-") && all.last().is_some_and(|l| l != "-"));
        let plain = rows(&Numbers { scene: None, output: [1920, 1080], hdr: None, ..fullest() }, Parts { picture: true, ..NONE });
        assert_eq!(label_and_value(&plain[0]), ("OUTPUT", "1920X1080"));
        let hdr = rows(&Numbers { scene: None, output: [1920, 1080], ..fullest() }, Parts { picture: true, ..NONE });
        assert_eq!(label_and_value(&hdr[0]), ("OUTPUT", "1920X1080  HDR 400 NITS"));
        let colour = |rows: &[StatRow], name: &str| rows.iter().find_map(|r| matches!(r, StatRow::Metric { label, .. } if label == name).then(|| match r {
            StatRow::Metric { color, .. } => *color,
            _ => unreachable!(),
        }));
        let full = rows(&n, ALL);
        assert_eq!(colour(&full, "DROPPED"), Some(theme::CORAL));
        assert_eq!(colour(&full, "VRAM"), Some(theme::CORAL));
        let limited = rows(&Numbers { budget: 32 << 30, ..fullest() }, Parts { memory: true, ..NONE });
        assert_eq!(label_and_value(&limited[1]), ("VRAM LIMIT", "47.0/32.0 GB"));
        assert_eq!(colour(&limited, "VRAM LIMIT"), Some(theme::CORAL));
        let calm = rows(&Numbers { c: [0.0; COUNTERS], used: 4 << 30, pc: Pc { free: 1 << 30, ..n.pc }, ..fullest() }, ALL);
        assert_eq!(colour(&calm, "DROPPED"), Some(theme::MINT));
        assert_eq!(colour(&calm, "VRAM"), Some(theme::TEXT));
        assert_eq!(colour(&calm, "FREE RAM"), Some(theme::AMBER));
    }

    #[test]
    fn the_vram_bar_goes_largest_first() {
        let names = |p: &[Piece]| p.iter().map(|p| (p.name, p.amount >> 20, p.count)).collect::<Vec<_>>();
        let kinds = [
            (CardKind::RenderTarget, 1 << 30, 30),
            (CardKind::TextureBlockUsed, 3 << 30, 900),
            (CardKind::BufferCopy, 300 << 20, 40),
            (CardKind::BufferCopyMapped, 200 << 20, 2),
            (CardKind::Indirect, 60 << 20, 5),
            (CardKind::OtherLocal, 150 << 20, 7),
            (CardKind::Scratch, 0, 0),
        ];
        let used = (5 << 30) + (10 << 20);
        let p = pieces(&kinds, used);
        assert_eq!(
            names(&p),
            [("TEX", 3072, Some(900)), ("RT", 1024, Some(30)), ("BUF", 500, Some(42)), (DRIVER, 324, None), (OTHER, 210, Some(12))]
        );
        assert_eq!(p.iter().map(|p| p.amount).sum::<u64>(), used);
        assert!(pieces(&kinds, 1 << 30).iter().all(|p| p.name != DRIVER));
        assert_eq!(label_and_value(&detail(&p[1], Unit::Bytes)), ("RENDER TARGETS", "1.00 GB (30)"));
        assert_eq!(label_and_value(&detail(&p[3], Unit::Bytes)), (DRIVER_NAME, "0.32 GB"));
    }

    #[test]
    fn the_time_bars_go_largest_first() {
        let mut c = [0.0; COUNTERS];
        c[SPLIT_AT + 2] = 20e6;
        c[SPLIT_AT + 4] = 6e6;
        c[SPLIT_AT + 14] = 1e6;
        c[SPLIT_AT + 15] = 2e6;
        c[SPLIT_AT + 3] = 0.2e6;
        c[AFTER_AT] = 0.1e6;
        let t = time_samples(&c, 40.0);
        let told = |p: &[Piece]| p.iter().map(|p| (p.name, p.amount)).collect::<Vec<_>>();
        assert_eq!(told(&time_pieces(&t)), [("STP", 20_000), ("OUT", 10_700), ("CPY", 6_000), ("HEP", 3_000), (OTHER, 300)]);
        assert_eq!(time_samples(&c, 20.0)[STAGES.len() + 1], 0.0);
        let calm = [1_000.0; TIMES];
        assert_eq!(smoothed(None, calm), calm);
        assert_eq!(smoothed(Some(calm), [5_000.0; TIMES])[0], 2_000.0);
        assert_eq!(label_and_value(&detail(&time_pieces(&t)[0], Unit::Micros)), ("LISTS' STEPS", "20.0 MS"));
    }

    #[test]
    fn a_long_frame_runs_past_the_mark() {
        let bar = |pieces| StatRow::Bar { name: "SUBMIT", unit: Unit::Micros, pieces, whole: TARGET_US * 3 / 2, mark: TARGET_US, over: true, hover: None };
        let part = |us| vec![Piece { name: "STP", full: "LISTS' STEPS", amount: us, count: None, color: theme::CYAN }];
        for pct in SCALES {
            let m = stats_measures(pct);
            let (x0, x1) = (m.pad, m.width - m.pad);
            let mark = x0 + (TARGET_US * u64::from(x1 - x0) / (TARGET_US * 3 / 2)) as u32;
            let draw = |row: &StatRow| {
                let (canvas, _) = render_stats(&[], None, std::slice::from_ref(row), pct).expect("a picture");
                let top = stats_places(&[], false, std::slice::from_ref(row), pct).below[0];
                (canvas, top + m.graph - 1)
            };
            let (short, y) = draw(&bar(part(20_000)));
            assert_eq!(short.pixel(x0 + 1, y), theme::CYAN);
            assert_eq!(short.pixel(mark + 3, y), OVER_BG);
            assert_eq!(short.pixel(mark, y), theme::TEXT);
            let (long, y) = draw(&bar(part(45_000)));
            assert_eq!(long.pixel(mark + 3, y), theme::CYAN, "past the mark at {pct}%");
            let (cut, _) = draw(&bar(part(99_000)));
            let top = y + 1 - m.graph;
            assert!((x1 - m.pad.min(30)..x1).any(|x| (top..top + m.graph / 2).any(|y| cut.pixel(x, y) == theme::CORAL)), "no warning at {pct}%");
        }
    }

    #[test]
    fn every_part_told_fits() {
        let kinds: Vec<(CardKind, u64, u64)> = NAMES_FOR_TEST.iter().map(|&k| (k, 99 << 30, 99_999)).collect();
        let mut told: Vec<StatRow> = pieces(&kinds, 0).iter().map(|p| detail(p, Unit::Bytes)).collect();
        told.push(detail(&Piece { name: DRIVER, full: DRIVER_NAME, amount: 99 << 30, count: None, color: DRIVER_COLOUR }, Unit::Bytes));
        let times = time_pieces(&[99_999_999.0; TIMES]);
        told.extend(times.iter().map(|p| detail(p, Unit::Micros)));
        told.push(detail(&Piece { name: OTHER, full: TIME_OTHER, amount: 99_999_999, count: None, color: theme::MUTED }, Unit::Micros));
        rows_fit(&told);
    }

    const NAMES_FOR_TEST: [CardKind; 31] = {
        use CardKind as K;
        [
            K::BufferCopy, K::BeforeTwin, K::Window, K::WindowMapped, K::BufferCopyMapped, K::RtArena, K::AheadStore,
            K::TextureBlockUsed, K::TextureBlockSpare, K::TextureBlockSlack, K::TextureCommitted, K::RenderTarget,
            K::DepthTarget, K::UavTexture, K::TwinTexture, K::TiledTexture, K::AliasHeap, K::PagedTiles, K::PagedSpare,
            K::AccelStructure, K::RtScratch, K::RtLeaseSpare, K::Scratch, K::UavPool, K::Indirect, K::SwapChain,
            K::DescriptorHeap, K::Streamline, K::External, K::OtherMapped, K::OtherLocal,
        ]
    };

    #[test]
    fn the_mouse_on_the_bar_tells_its_part() {
        let rows = rows(&fullest(), ALL);
        let below = below(&fullest(), ALL);
        for pct in SCALES {
            let m = stats_measures(pct);
            let places = stats_places(&rows, true, &below, pct);
            let at = |mouse| bar_hover(&rows, true, &below, pct, mouse);
            for (bar, (row, &top)) in below.iter().zip(&places.below).enumerate() {
                let StatRow::Bar { pieces, whole, .. } = row else { panic!("no bar") };
                let spans = spans(pieces, *whole, m.pad, m.width - m.pad);
                for (i, &(x0, x1)) in spans.iter().enumerate() {
                    assert_eq!(at(((x0 + x1) / 2, top + m.graph / 2)), Some((bar, i)), "bar {bar} part {i} at {pct}%");
                }
                assert_eq!(at((spans[0].0, top + m.graph)), None);
                assert_eq!(at((spans[0].0, top - 1)), None);
                assert_eq!(at((m.width - m.pad, top)), None);
            }
        }
        let shown = hovered(&below, Some((1, 1)));
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[0], below[0]);
        let StatRow::Bar { pieces, hover: Some(1), .. } = &shown[1] else { panic!("not marked") };
        assert_eq!(shown[2], detail(&pieces[1], Unit::Bytes));
        assert_eq!(hovered(&below, None), below);
        assert_eq!(hovered(&below, Some((1, 99))), below);
        assert_eq!(hovered(&below, Some((9, 0))), below);
        let shown = hovered(&below, Some((0, 0)));
        for pct in SCALES {
            let m = stats_measures(pct);
            let places = stats_places(&rows, true, &shown, pct);
            let top = places.below[2];
            assert_eq!(bar_hover(&rows, true, &shown, pct, (m.pad + 1, top + m.graph / 2)), Some((1, 0)), "at {pct}%");
        }
    }

    #[test]
    fn the_fullest_panel_fits_its_box() {
        let full = rows(&fullest(), ALL);
        rows_fit(&full);
        let below = hovered(&below(&fullest(), ALL), Some((0, 0)));
        for pct in SCALES {
            let (w, most) = box_size(Kind::Stats, pct);
            let places = stats_places(&full, true, &below, pct);
            assert_eq!(places.rows.len(), full.len());
            assert_eq!(places.graphs.len(), GRAPHS);
            assert_eq!(places.below.len(), BARS as usize + 1);
            assert!(places.rows.windows(2).all(|p| p[0] < p[1]), "rows out of order at {pct}%");
            assert!(places.rows.last() < places.graphs.first());
            assert!(places.graphs.last() < places.below.first());
            assert!(places.height <= most, "{} of {most} pixels at {pct}%", places.height);
            assert_eq!(w, stats_measures(pct).width);
            let few = stats_places(&rows(&fullest(), Parts { fps: true, ..NONE }), false, &[], pct);
            assert!(few.height < places.height && few.graphs.is_empty());
            let only = stats_places(&[], true, &[], pct);
            assert_eq!(only.graphs.len(), GRAPHS);
            assert!(only.height < places.height);
        }
    }

    #[test]
    fn a_box_is_painted() {
        let full = rows(&fullest(), ALL);
        let history = vec![vec![0.5; HISTORY]; GRAPHS];
        for pct in SCALES {
            let (canvas, drawn) = render_stats(&full, Some(&history), &[], pct).expect("a picture");
            let (w, most) = box_size(Kind::Stats, pct);
            assert_eq!((canvas.width, canvas.height), (w, most));
            assert_eq!(drawn, stats_places(&full, true, &[], pct).height);
            assert_eq!(canvas.pixel(0, 0), theme::PINK);
            assert_eq!(canvas.pixel(0, drawn - 1), theme::CYAN);
            assert_eq!(canvas.pixel(w - 1, 0), theme::BORDER);
            assert_eq!(canvas.pixel(w - 1, drawn / 2), theme::BORDER);
            assert_eq!(canvas.pixel(w / 2, drawn - 1), theme::BORDER);
            let m = stats_measures(pct);
            let top = stats_places(&full, true, &[], pct).rows[0];
            let lit = |x0: u32, x1: u32| (x0..x1).any(|x| (top..top + m.step).any(|y| canvas.pixel(x, y) != theme::BG));
            assert!(lit(m.pad, w / 3), "no name at {pct}%");
            assert!(lit(w * 2 / 3, w - m.pad), "no number at {pct}%");
            assert!((m.pad..w - m.pad).all(|x| canvas.pixel(x, drawn - 1 - border(pct)) == theme::BG));
            for format in [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT] {
                let pitch = (w * bpp(format).unwrap()).next_multiple_of(256) as usize;
                assert_eq!(canvas.pack(format, pitch).expect("packed").len(), pitch * most as usize);
            }
            let pitch = (w * 4).next_multiple_of(256) as usize;
            assert_eq!(canvas.pack_see(pitch, theme::BG).expect("packed").len(), pitch * most as usize);
        }
    }

    #[test]
    fn graphs_are_bars_of_their_samples() {
        for pct in SCALES {
            let graphs = vec![vec![0.0, 1.0], vec![0.5], Vec::new(), vec![1.0; HISTORY]];
            let (canvas, drawn) = render_stats(&[], Some(&graphs), &[], pct).expect("a picture");
            let places = stats_places(&[], true, &[], pct);
            let m = stats_measures(pct);
            let (left, right) = (m.pad, m.width - m.pad - 1);
            let (first, second, third, fourth) = (places.graphs[0], places.graphs[1], places.graphs[2], places.graphs[3]);
            assert_eq!(canvas.pixel(right, first), GRAPH_COLOURS[0]);
            assert_eq!(canvas.pixel(right, first + m.graph - 1), GRAPH_COLOURS[0]);
            assert_eq!(canvas.pixel(right - (m.width - 2 * m.pad) / 6, first + m.graph - 1), theme::GRAPH_BG);
            assert_eq!(canvas.pixel(right, second), theme::GRAPH_BG);
            assert_eq!(canvas.pixel(right, second + m.graph - 1), GRAPH_COLOURS[1]);
            assert_eq!(canvas.pixel(right, first + m.graph), theme::BG);
            assert_eq!(canvas.pixel(right, third + m.graph - 1), theme::GRAPH_BG);
            let name = Canvas::new(8, 8).unwrap().text_width(GRAPH_NAMES[3], Face::mono(text_px(9, pct), true)) as u32;
            let patch = name + 2 * border(pct) + 2;
            assert_eq!(canvas.pixel(left, fourth), theme::GRAPH_BG);
            assert_eq!(canvas.pixel(left + patch, fourth), GRAPH_COLOURS[3]);
            assert_eq!(canvas.pixel(left + patch, fourth + m.graph - 1), GRAPH_COLOURS[3]);
            assert_eq!(canvas.pixel(left - 1, fourth + m.graph - 1), theme::BG);
            assert!(fourth + m.graph < drawn);
        }
    }

    #[test]
    fn cpu_use_is_told_in_percent() {
        let (game, pc) = cpu_percent((0, 0, 0), (20_000_000, 10_000_000, 40_000_000), 1.0, 4.0);
        assert!((game - 50.0).abs() < 1e-6);
        assert!((pc - 75.0).abs() < 1e-6);
        assert_eq!(cpu_percent((5, 5, 5), (5, 5, 5), 1.0, 4.0), (0.0, 0.0));
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }

    #[test]
    fn the_notice_fits_its_box() {
        let lines: Vec<String> = super::super::menu::warmup_notice(120).into_iter().chain(["W".repeat(80), "SHORT".to_owned()]).collect();
        let columns = lines.iter().map(|l| l.len() as u32).max().unwrap().min(NOTICE_COLUMNS);
        assert_eq!(columns, NOTICE_COLUMNS);
        for kind in [Kind::Notice(columns, lines.len() as u32), Kind::Notice(5, 1)] {
            let Kind::Notice(columns, count) = kind else { unreachable!() };
            for pct in SCALES {
                let (w, h) = box_size(kind, pct);
                let (left, top, px, step) = notice_measures(pct);
                let canvas = render_notice(&lines[..count as usize], kind, pct).expect("a picture");
                assert_eq!((canvas.width, canvas.height), (w, h));
                let mut measure = Canvas::new(8, 8).unwrap();
                let wide = measure.text_width(&"W".repeat(columns as usize), Face::mono(px, true)) as u32;
                assert!(left + wide + left <= w, "{columns} columns: {wide} of {w} pixels at {pct}%");
                assert!(top + count * step <= h - border(pct), "{count} lines at {pct}%");
                assert!((top..h - border(pct)).all(|y| canvas.pixel(w - 1 - border(pct), y) == theme::BG), "{columns} columns at {pct}%");
            }
        }
    }

    #[test]
    #[ignore = "writes pictures; run with LEILA_PANEL_SHOT"]
    fn panel_pictures() {
        let Some(dir) = std::env::var_os("LEILA_PANEL_SHOT") else { return };
        let dir = std::path::Path::new(&dir);
        let height = std::env::var("LEILA_PANEL_SHOT_HEIGHT").ok().and_then(|v| v.parse().ok()).unwrap_or(1080);
        let pct = ui_scale(height);
        let shot = |name: &str, canvas: &Canvas, h: u32| {
            let (w, pitch) = (canvas.width as usize, canvas.width as usize * 4);
            let picture = canvas.pack(DXGI_FORMAT_R8G8B8A8_UNORM, pitch).expect("packed");
            let mut ppm = format!("P6
{w} {h}
255
").into_bytes();
            for y in 0..h as usize {
                for x in 0..w {
                    ppm.extend_from_slice(&picture[y * pitch + x * 4..y * pitch + x * 4 + 3]);
                }
            }
            std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
        };
        let history: Vec<Vec<f32>> = (0..GRAPHS).map(|g| (0..HISTORY).map(|i| 0.5 + 0.4 * ((i + g * 40) as f32 / 17.0).sin()).collect()).collect();
        let (canvas, drawn) = render_stats(&rows(&fullest(), ALL), Some(&history), &[], pct).expect("a picture");
        shot("panel-fullest", &canvas, drawn);
        let mut c = [0.0; COUNTERS];
        (c[1], c[3], c[10]) = (4000.0, 1200.0, 3120.0);
        let usual = Numbers {
            ms: 36.4,
            worst: 52.0,
            c,
            pc: Pc { cpu_game: 31.0, cpu_pc: 44.0, free: 14 << 30, total: 32 << 30, commit_left: 21 << 30 },
            private: 11 << 30,
            budget: 11 << 30,
            windows_budget: 11 << 30,
            used: 6 << 30,
            shared: 1 << 30,
            build: "v2026.11.30.01-4".to_owned(),
            scene: Some([1707, 960]),
            output: [2560, 1440],
            upscaler: upscaler(Some(("quality", Some('K')))),
            framegen: generated(27.5, crate::streamline::FramegenReading::Dlss(Some(2))),
            hdr: None,
            rays: ("OFF", false),
            specs: ["CPU AMD RYZEN 7 7800X3D 8-CORE", "CPU 4.85 GHZ  16 THREADS", "RAM 32 GB  6000 MT/S  2 STICKS", "GPU GEFORCE RTX 5070  12 GB"].map(str::to_owned).to_vec(),
            ..fullest()
        };
        let (canvas, drawn) = render_stats(&rows(&usual, Parts { cost: false, ..ALL }), Some(&history), &[], pct).expect("a picture");
        shot("panel-usual", &canvas, drawn);
        let lines: Vec<String> = super::super::menu::warmup_notice(120);
        let kind = Kind::Notice(lines.iter().map(|l| l.len() as u32).max().unwrap().min(NOTICE_COLUMNS), lines.len() as u32);
        let canvas = render_notice(&lines, kind, pct).expect("a picture");
        shot("notice", &canvas, canvas.height);
    }

    #[test]
    fn a_corner_box_stays_in_the_picture() {
        assert_eq!(corner(100, (264, 400), (1920, 1080), false), (10, 10));
        assert_eq!(corner(275, (726, 1100), (3840, 2160), false), (28, 28));
        assert_eq!(corner(100, (264, 400), (268, 300), false), (4, 0));
        assert_eq!(corner(100, (264, 400), (1920, 1080), true), (1920 - 264 - 10, 10));
        assert_eq!(corner(275, (726, 1100), (3840, 2160), true), (3840 - 726 - 28, 28));
        assert_eq!(corner(100, (264, 400), (268, 300), true), (0, 0));
        assert_eq!(corner(100, (264, 400), (200, 300), true), (0, 0));
    }
}
