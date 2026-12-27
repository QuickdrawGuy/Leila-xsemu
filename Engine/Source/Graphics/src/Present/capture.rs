use std::path::PathBuf;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(crate) fn folder() -> Option<&'static PathBuf> {
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| std::env::var_os("LEILA_CAPTURE").map(PathBuf::from))
        .as_ref()
}

static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

fn on_demand(frame: u64) -> bool {
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let frames = *FRAMES.get_or_init(|| {
        std::env::var("LEILA_CAPTURE_FRAMES").ok().and_then(|n| n.parse().ok()).filter(|&n| n != 0).unwrap_or(1)
    });
    let now = NOW.load(std::sync::atomic::Ordering::Relaxed);
    now != u64::MAX && frame >= now && frame - now < frames
}

pub fn key() {
    if folder().is_none() {
        tracing::warn!("capture key: no capture folder (LEILA_CAPTURE; CAPTURE=1 at the launch); nothing captured");
        return;
    }
    let frame = crate::queue::presented() + 3;
    NOW.store(frame, std::sync::atomic::Ordering::Relaxed);
    tracing::debug!(frame, "capture key: this frame is captured with its targets");
}

#[cfg(feature = "diagnostics")]
fn recorded(window: u64) -> Option<u64> {
    if listed(window) {
        Some(window)
    } else {
        (NOW.load(std::sync::atomic::Ordering::Relaxed) == window + 1).then_some(window + 1)
    }
}

pub(crate) fn listed(n: u64) -> bool {
    static LIST: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let named = LIST
        .get_or_init(|| {
            let list = std::env::var("LEILA_CAPTURE_FRAMES").unwrap_or_default();
            list.split(',')
                .filter_map(|f| f.trim().parse().ok())
                .collect()
        })
        .contains(&n);
    static CHECKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    use std::sync::atomic::Ordering::Relaxed;
    if CHECKED.swap(n, Relaxed) != n
        && let Some(f) = folder()
        && std::fs::remove_file(f.join("now")).is_ok()
    {
        NOW.store(n + 2, Relaxed);
    }
    let on_demand = on_demand(n);
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let after = n.wrapping_sub(first);
    named || on_demand || first != u64::MAX && [2, 6, 30, 80].contains(&after)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn op(list: usize, what: impl FnOnce() -> String) {
    use std::io::Write;
    let folder = folder();
    if folder.is_none() && !world_on() {
        return;
    }
    let window = crate::queue::presented() + 1;
    let Some(frame) = recorded(window) else {
        if world_on() && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX {
            static IN_FRAME: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));
            {
                let mut in_frame = IN_FRAME.lock().unwrap_or_else(|e| e.into_inner());
                if in_frame.0 != window {
                    *in_frame = (window, 0);
                }
                in_frame.1 += 1;
                if in_frame.1 > 300 {
                    return;
                }
            }
            let what = what();
            let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
            if ring.len() >= RING_LINES {
                ring.pop_front();
            }
            ring.push_back(format!("frame {window} list {list:#x} {what}"));
        }
        return;
    };
    let Some(folder) = folder else {
        return;
    };
    static FILES: std::sync::Mutex<Vec<(u64, u64, std::fs::File)>> = std::sync::Mutex::new(Vec::new());
    const OPEN: usize = 3;
    let what = what();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let at = match files.iter().position(|f| f.0 == frame) {
        Some(at) => at,
        None if files.iter().any(|f| f.0 > frame) => return,
        None => {
            let Ok(made) = std::fs::File::create(folder.join(format!("frame-{frame}-ops.txt"))) else {
                return;
            };
            if files.len() == OPEN {
                files.remove(0);
            }
            files.push((frame, 0, made));
            files.len() - 1
        }
    };
    let (_, n, f) = &mut files[at];
    *n += 1;
    let _ = writeln!(f, "{n} list {list:#x} {what}");
    LAST_OP.with(|l| l.set(*n));
}

#[cfg(feature = "diagnostics")]
thread_local! {
    static LAST_OP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "diagnostics")]
pub(crate) fn last_op() -> u64 {
    LAST_OP.with(std::cell::Cell::get)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn keep_last_op<R>(f: impl FnOnce() -> R) -> R {
    let last = last_op();
    let r = f();
    LAST_OP.with(|l| l.set(last));
    r
}

#[cfg(feature = "diagnostics")]
static RING: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(feature = "diagnostics")]
const RING_LINES: usize = 6000;

fn world_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_CAPTURE_WORLD"))
}

static WORLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

pub(crate) fn frame_drew(frame: u64, drawn: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    if world_on()
        && drawn.saturating_sub(before) >= 500
        && WORLD.compare_exchange(u64::MAX, frame, Relaxed, Relaxed).is_ok()
    {
        tracing::debug!(frame, "capture: the first frame of 500 draws or more; frames {} and {} are captured", frame + 2, frame + 6);
        #[cfg(feature = "diagnostics")]
        if let Some(folder) = folder() {
            let lines: Vec<String> = std::mem::take(&mut *RING.lock().unwrap_or_else(|e| e.into_inner())).into();
            let _ = std::fs::write(folder.join("before-world-ops.txt"), lines.join("
"));
        }
    }
}

pub(crate) fn wanted(n: u64) -> bool {
    let before_world = world_on() && n.is_multiple_of(16) && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX;
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let n = std::env::var("LEILA_CAPTURE_WORLD_EVERY").ok().and_then(|v| v.trim().parse().ok());
        n.filter(|&n| n != 0).unwrap_or(8)
    });
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let in_world = world_on() && first != u64::MAX && n > first && (n - first).is_multiple_of(every);
    folder().is_some() && (n.is_power_of_two() || listed(n) || before_world || in_world)
}

pub(crate) fn save(n: u64, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    save_as(&format!("frame-{n}"), width, height, pitch, bgra, rows);
}

fn save_as(name: &str, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    let Some(folder) = folder() else { return };
    let (raw, w, h) = half_rows(width, height, pitch, bgra, rows);
    let path = folder.join(format!("{name}.png"));
    let write = move || {
        match std::fs::write(&path, png_rgb(w, h, &raw, 3)) {
            Ok(()) => tracing::trace!(path = %path.display(), "capture: picture saved"),
            Err(e) => tracing::warn!(error = %e, path = %path.display(), "capture: picture not saved"),
        }
    };
    if let Err(e) = std::thread::Builder::new().name("capture".into()).spawn(write) {
        tracing::warn!(error = %e, "capture: picture not saved; no thread for it");
    }
}

pub(crate) fn png_rgb(w: u32, h: u32, raw: &[u8], level: i32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(h.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(level));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn half_rows(width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((width / 2).max(1), (height / 2).max(1));
    let (width, height) = (width as usize, height as usize);
    let stride = w as usize * 3 + 1;
    let mut raw = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        let row = &rows[(2 * y).min(height - 1) * pitch..];
        let out = &mut raw[y * stride + 1..(y + 1) * stride];
        for (x, dst) in out.chunks_exact_mut(3).enumerate() {
            let p = &row[(2 * x).min(width - 1) * 4..][..3];
            if bgra {
                dst[0] = p[2];
                dst[1] = p[1];
                dst[2] = p[0];
            } else {
                dst.copy_from_slice(p);
            }
        }
    }
    (raw, w, h)
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize];
    }
    !crc
}

pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    read_back_of(device, list, texture, 0)
}

fn read_back_of(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(
            &desc,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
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
    let mut buffer: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

pub(crate) fn save_read_back(
    frame: u64,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let bgra = match f.Format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => false,
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => true,
        other => {
            tracing::warn!(format = other.0, "capture: picture not saved; not 8-bit colour");
            return;
        }
    };
    let mut data = std::ptr::null_mut();
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let len = f.RowPitch as usize * f.Height as usize;
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), len);
        save(frame, f.Width, f.Height, f.RowPitch as usize, bgra, rows);
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
static TARGETS: std::sync::Mutex<Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
fn dumped(window: u64) -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    recorded(window).is_some_and(|frame| {
        folder().is_some()
            && (on_demand(frame) || *ALL.get_or_init(|| leila_core::switch::on("LEILA_DUMP_TARGETS")))
    })
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_target(resource: crate::object::This) {
    if resource.is_null() || !dumped(crate::queue::presented() + 1) {
        return;
    }
    let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if !targets.iter().any(|&(r, _)| r == resource as usize)
        && let Some(copy) = crate::resource::host_copy(resource)
    {
        targets.push((resource as usize, copy));
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn dump_targets(frame: u64) {
    let targets = std::mem::take(&mut *TARGETS.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(host) = crate::host::host() else { return };
    for (i, (resource, copy)) in targets.iter().enumerate() {
        let texture = &copy.texture;
        let d = unsafe { texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            continue;
        }
        dump_one(host, copy, frame, i, *resource as crate::object::This, &d);
    }
    #[cfg(feature = "diagnostics")]
    dump_cells(frame);
    #[cfg(feature = "diagnostics")]
    dump_bytes(frame);
}

#[cfg(feature = "diagnostics")]
pub(crate) struct BytesWanted {
    pub(crate) hash: String,
    pub(crate) follows: Vec<Follow>,
}

#[cfg(feature = "diagnostics")]
pub(crate) struct Follow {
    pub(crate) target: String,
    pub(crate) source: String,
    pub(crate) word: u64,
    pub(crate) shift: u32,
    pub(crate) mask: u64,
    pub(crate) scale: u64,
    pub(crate) len: u64,
    pub(crate) count: u64,
    pub(crate) stride: u64,
    pub(crate) pick: Option<Pick>,
}

#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_ELEMENTS: u64 = 1 << 16;

#[cfg(feature = "diagnostics")]
pub(crate) struct Pick {
    pub(crate) user: u32,
    pub(crate) slot_mask: u64,
    pub(crate) shift: u32,
    pub(crate) element_mask: u64,
}

#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_MOST: u64 = 1 << 20;

#[cfg(feature = "diagnostics")]
fn bytes_switch() -> &'static [BytesWanted] {
    static WANTED: std::sync::OnceLock<Vec<BytesWanted>> = std::sync::OnceLock::new();
    WANTED.get_or_init(|| {
        let text = std::env::var("LEILA_DUMP_DRAW_BYTES").unwrap_or_default();
        let view = |v: &str| {
            let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
            v.strip_prefix("root").is_some_and(number)
                || v.strip_prefix('u').is_some_and(number)
                || v.strip_prefix('s').and_then(|r| r.split_once('+')).is_some_and(|(a, b)| number(a) && number(b))
        };
        let follow = |f: &str| -> Option<Follow> {
            let (f, count, stride) = match f.split_once('^') {
                Some((f, repeat)) => {
                    let (count, stride) = repeat.split_once('/')?;
                    let count = count.parse::<u64>().ok().filter(|&c| c != 0)?.min(FOLLOW_ELEMENTS);
                    (f, count, stride.parse::<u64>().ok()?)
                }
                None => (f, 1, 0),
            };
            let (f, len) = match f.split_once('#') {
                Some((f, len)) => (f, len.parse::<u64>().ok().filter(|&l| l != 0)?.min(FOLLOW_MOST)),
                None => (f, 64),
            };
            let (target, rest) = f.split_once('@')?;
            if target == "heap" {
                let (rest, scale) = rest.split_once('*').unwrap_or((rest, "1"));
                let (user, rest) = rest.strip_prefix('u')?.split_once('&')?;
                let (slot_mask, rest) = rest.split_once(">>")?;
                let (shift, element_mask) = rest.split_once('&')?;
                if count != 1 {
                    return None;
                }
                return Some(Follow {
                    target: target.to_owned(),
                    source: format!("u{user}"),
                    word: 0,
                    shift: 0,
                    mask: u64::from(u32::MAX),
                    scale: scale.parse().ok()?,
                    len,
                    count,
                    stride,
                    pick: Some(Pick {
                        user: user.parse().ok()?,
                        slot_mask: slot_mask.parse().ok()?,
                        shift: shift.parse().ok().filter(|&s| s < 32)?,
                        element_mask: element_mask.parse().ok()?,
                    }),
                });
            }
            let (source, rest) = rest.rsplit_once('.')?;
            let (rest, scale) = rest.split_once('*').unwrap_or((rest, "1"));
            let (rest, mask) = match rest.split_once('&') {
                Some((rest, mask)) => (rest, mask.parse().ok()?),
                None => (rest, u64::from(u32::MAX)),
            };
            let (word, shift) = match rest.split_once(">>") {
                Some((word, shift)) => (word, shift.parse().ok().filter(|&s| s < 32)?),
                None => (rest, 0),
            };
            let follow = Follow {
                target: target.to_owned(),
                source: source.to_owned(),
                word: word.parse().ok()?,
                shift,
                mask,
                scale: scale.parse().ok()?,
                len,
                count,
                stride,
                pick: None,
            };
            ((target == "slot" || view(target)) && view(source)).then_some(follow)
        };
        let mut out = Vec::new();
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let mut parts = entry.split(':');
            let hash = parts.next().unwrap_or_default().to_ascii_lowercase();
            let mut follows = Vec::new();
            for f in parts {
                match follow(f) {
                    Some(f) => follows.push(f),
                    None => tracing::warn!(
                        entry,
                        follow = f,
                        "LEILA_DUMP_DRAW_BYTES: a follow is \
                         <view or slot>@<view>.<word>[>><shift>][&<mask>][*<scale>][#<bytes>][^<count>/<stride>], \
                         views s<slot>+<dword>, root<slot> or u<index>, or \
                         heap@u<index>&<slot mask>>><shift>&<element mask>[*<scale>][#<bytes>] (numbers decimal); \
                         this one is left out"
                    ),
                }
            }
            out.push(BytesWanted { hash, follows });
        }
        if !out.is_empty() {
            tracing::debug!(
                programs = out.len(),
                "LEILA_DUMP_DRAW_BYTES: in dumped frames, the draws of these programs get the first bytes of each \
                 buffer they read, host copy and title memory, in frame-<n>-bytes.txt"
            );
        }
        out
    })
}

#[cfg(feature = "diagnostics")]
pub(crate) fn bytes_wanted() -> Option<&'static [BytesWanted]> {
    let wanted = bytes_switch();
    (!wanted.is_empty() && dumped(crate::queue::presented() + 1)).then_some(wanted)
}

#[cfg(feature = "diagnostics")]
pub(crate) const BYTES_SLOT: u64 = 2048;
#[cfg(feature = "diagnostics")]
const BYTES_SLOTS: u64 = 1 << 12;

#[cfg(feature = "diagnostics")]
pub(crate) struct ByteView {
    pub(crate) label: String,
    pub(crate) address: u64,
    pub(crate) len: u64,
    pub(crate) note: String,
    pub(crate) host: Result<(ID3D12Resource, u64, String, u64), String>,
}

#[cfg(feature = "diagnostics")]
struct ByteRead {
    label: String,
    address: u64,
    len: u64,
    note: String,
    title: Option<Vec<u8>>,
    host: Result<(u64, u64, String), String>,
}

#[cfg(feature = "diagnostics")]
struct Bytes {
    buffer: ID3D12Resource,
    next: u64,
    draws: Vec<(u64, u64, String, Vec<String>, Vec<ByteRead>)>,
    full: u64,
}

#[cfg(feature = "diagnostics")]
static BYTE_READS: std::sync::Mutex<Option<Bytes>> = std::sync::Mutex::new(None);

#[cfg(feature = "diagnostics")]
pub(crate) fn draw_bytes(
    list: &crate::host::HostList,
    op: u64,
    stage: String,
    notes: Vec<String>,
    views: Vec<ByteView>,
) {
    let window = crate::queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    let mut guard = BYTE_READS.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: BYTES_SLOT * BYTES_SLOTS,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        let Some(host) = crate::host::host() else { return };
        let made = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        let Some(buffer) = buffer.filter(|_| made.is_ok()) else {
            tracing::warn!("LEILA_DUMP_DRAW_BYTES: the readback buffer could not be made");
            return;
        };
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        *guard = Some(Bytes { buffer, next: 0, draws: Vec::new(), full: 0 });
    }
    let Some(bytes) = guard.as_mut() else { return };
    let mut barrier = false;
    let mut reads = Vec::with_capacity(views.len());
    for v in views {
        let len = v.len.min(BYTES_SLOT);
        let mut title = vec![0u8; len as usize];
        let title = (v.address != 0 && crate::host::read_title(v.address as *const u8, &mut title)).then_some(title);
        let host = v.host.and_then(|(buffer, offset, what, held)| {
            let width = unsafe { buffer.GetDesc() }.Width;
            let n = len.min(width.saturating_sub(offset)).min(held);
            if n == 0 {
                return Err(format!("{what}: offset {offset:#x} past its end ({width:#x}), or nothing held there"));
            }
            if bytes.next >= BYTES_SLOTS {
                bytes.full += 1;
                return Err(format!("{what}: no room left in the readback buffer"));
            }
            let slot = bytes.next;
            bytes.next += 1;
            if !barrier {
                crate::barriers::wait(list, crate::barriers::Wait::Dump);
                barrier = true;
            }
            unsafe { list.list.CopyBufferRegion(&bytes.buffer, slot * BYTES_SLOT, &buffer, offset, n) };
            Ok((slot, n, format!("{what}+{offset:#x}")))
        });
        reads.push(ByteRead { label: v.label, address: v.address, len, note: v.note, title, host });
    }
    bytes.draws.push((frame, op, stage, notes, reads));
}

#[cfg(feature = "diagnostics")]
fn dump_bytes(frame: u64) {
    use std::fmt::Write as _;
    use std::io::Write as _;
    let mut guard = BYTE_READS.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(bytes), Some(folder)) = (guard.as_mut(), folder()) else { return };
    let (mut mine, later): (Vec<_>, Vec<_>) = bytes.draws.drain(..).partition(|d| d.0 <= frame);
    bytes.draws = later;
    let full = std::mem::take(&mut bytes.full);
    let used = bytes.next;
    if bytes.draws.is_empty() {
        bytes.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    mine.sort_by_key(|d| d.1);
    let mut data = std::ptr::null_mut();
    let host: &[u8] = unsafe {
        if bytes.buffer.Map(0, None, Some(&mut data)).is_err() {
            tracing::warn!(frame, "LEILA_DUMP_DRAW_BYTES: the readback buffer could not be mapped");
            return;
        }
        std::slice::from_raw_parts(data.cast::<u8>(), (BYTES_SLOT * used) as usize)
    };
    let words = |b: &[u8]| {
        let mut s = String::new();
        for w in b.chunks(4) {
            match <[u8; 4]>::try_from(w) {
                Ok(w) => {
                    let _ = write!(s, " {:08x}", u32::from_le_bytes(w));
                }
                Err(_) => {
                    s.push(' ');
                    for byte in w {
                        let _ = write!(s, "{byte:02x}");
                    }
                }
            }
        }
        s
    };
    let (mut views, mut unread, mut untitled, mut differ) = (0u64, 0u64, 0u64, 0u64);
    let mut text = String::new();
    for (_, op, stage, notes, reads) in &mine {
        let _ = writeln!(text, "op {op} stage {stage}");
        for n in notes {
            let _ = writeln!(text, "  {n}");
        }
        for r in reads {
            views += 1;
            let ours = r.host.as_ref().ok().map(|&(slot, n, _)| {
                let at = (slot * BYTES_SLOT) as usize;
                &host[at..at + n as usize]
            });
            let _ = write!(text, "  {} {:#x} {} bytes", r.label, r.address, r.len);
            if !r.note.is_empty() {
                let _ = write!(text, " ({})", r.note);
            }
            match (&r.title, ours, &r.host) {
                (Some(title), Some(ours), Ok((_, _, what))) => {
                    let common = title.len().min(ours.len());
                    let different = (0..common).filter(|&i| title[i] != ours[i]).count();
                    if different == 0 {
                        let cut = if ours.len() < title.len() { " (host cut at the end of what it holds)" } else { "" };
                        let _ = writeln!(text, " host {what}: same{cut}\n    both {}", words(title));
                    } else {
                        differ += 1;
                        let _ = writeln!(
                            text,
                            " host {what}: DIFFERS ({different} of {common} bytes)\n    title{}\n    host {}",
                            words(title),
                            words(ours)
                        );
                    }
                }
                (title, ours, host) => {
                    let host_what = match host {
                        Ok((_, _, what)) => format!("host {what}"),
                        Err(why) => {
                            unread += 1;
                            format!("host not read: {why}")
                        }
                    };
                    if title.is_none() {
                        untitled += 1;
                    }
                    let _ = writeln!(text, " {host_what}; title {}", if title.is_some() { "read" } else { "unreadable" });
                    if let Some(title) = title {
                        let _ = writeln!(text, "    title{}", words(title));
                    }
                    if let Some(ours) = ours {
                        let _ = writeln!(text, "    host {}", words(ours));
                    }
                }
            }
        }
    }
    unsafe { bytes.buffer.Unmap(0, None) };
    let draws = mine.len();
    tracing::debug!(
        frame,
        draws,
        views,
        host_not_read = unread,
        title_unreadable = untitled,
        differ,
        no_room = full,
        "draw bytes (LEILA_DUMP_DRAW_BYTES): draws and views recorded, views whose host bytes could not be read, \
         whose title bytes could not, and whose two copies differ"
    );
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-bytes.txt"))) else { return };
    let _ = writeln!(
        file,
        "draw bytes (LEILA_DUMP_DRAW_BYTES): per draw (its line in frame-{frame}-ops.txt), the first bytes of each \
         buffer its program reads: title memory when the draw was recorded, the host copy read back on the draw's \
         list before it; words are 32-bit little-endian. The host copy is the one the layer's lookup gives now: a \
         host slot made earlier from another copy, or left null, is not seen here. A `slot@` line says what the host's \
         view heap slot at an index the title's words give holds when the draw is recorded (NULL: no resource, reads \
         zeros); slots waiting for a texture's host copy are made later, at submission\n{draws} draws, {views} views, {unread} host not read, \
         {untitled} title unreadable, {differ} differ, {full} not read for want of room"
    );
    let _ = file.write_all(text.as_bytes());
}

#[cfg(feature = "diagnostics")]
const CELLS: (u32, u32) = (8, 6);
#[cfg(feature = "diagnostics")]
const CELL_SLOTS: u64 = 1 << 20;

#[cfg(feature = "diagnostics")]
struct Cells {
    buffer: ID3D12Resource,
    next: u64,
    draws: Vec<(u64, u64, usize, u64, u64)>,
    full: u64,
}

#[cfg(feature = "diagnostics")]
static CELL_READS: std::sync::Mutex<Option<Cells>> = std::sync::Mutex::new(None);

#[cfg(feature = "diagnostics")]
pub(crate) fn probe_cells(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource) -> Option<u64> {
    if !dumped(crate::queue::presented() + 1) {
        return None;
    }
    let d = unsafe { texture.GetDesc() };
    if !matches!(d.Format.0, 27..=29 | 87 | 90 | 91)
        || d.SampleDesc.Count != 1
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.Width < 64
        || d.Height < 64
    {
        return None;
    }
    let n = u64::from(CELLS.0 * CELLS.1);
    let (buffer, base) = {
        let mut cells = CELL_READS.lock().unwrap_or_else(|e| e.into_inner());
        if cells.is_none() {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: SLOT * CELL_SLOTS,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let mut buffer: Option<ID3D12Resource> = None;
            unsafe {
                crate::host::host()?
                    .device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut buffer,
                    )
                    .ok()?;
            }
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, buffer.as_ref()?);
            *cells = Some(Cells { buffer: buffer?, next: 0, draws: Vec::new(), full: 0 });
        }
        let cells = cells.as_mut()?;
        if cells.next + n > CELL_SLOTS {
            cells.full += 1;
            return None;
        }
        cells.next += n;
        (cells.buffer.clone(), cells.next - n)
    };
    const RENDER_TARGET: u32 = 0x4;
    let [read, back] = crate::barriers::read_first(texture, RENDER_TARGET, false)?;
    unsafe {
        crate::barriers::record_textures(list, &[read]);
        for i in 0..CELLS.0 * CELLS.1 {
            let (x, y) = (
                (2 * (i % CELLS.0) + 1) * d.Width as u32 / (2 * CELLS.0),
                (2 * (i / CELLS.0) + 1) * d.Height / (2 * CELLS.1),
            );
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * (base + u64::from(i)),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let pixel = D3D12_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
        }
        crate::barriers::record_textures(list, &[back]);
    }
    Some(base)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn cells_of_draw(op: u64, target: usize, before: u64, after: u64) {
    let window = crate::queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    if let Some(cells) = CELL_READS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        cells.draws.push((frame, op, target, before, after));
    }
}

#[cfg(feature = "diagnostics")]
fn dump_cells(frame: u64) {
    use std::io::Write;
    let mut guard = CELL_READS.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(cells), Some(folder)) = (guard.as_mut(), folder()) else { return };
    let (mine, later): (Vec<_>, Vec<_>) = cells.draws.drain(..).partition(|d| d.0 <= frame);
    cells.draws = later;
    let full = std::mem::take(&mut cells.full);
    let used = cells.next;
    if cells.draws.is_empty() {
        cells.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-cells.txt"))) else { return };
    let mut data = std::ptr::null_mut();
    unsafe {
        if cells.buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), (SLOT * used) as usize);
        let at = |slot: u64| {
            let o = (SLOT * slot) as usize;
            u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        let _ = writeln!(
            file,
            "grid {}x{} of each draw's first target; {} draws read, {} not for want of slots",
            CELLS.0,
            CELLS.1,
            mine.len(),
            full
        );
        for &(_, op, target, before, after) in &mine {
            let changed: Vec<String> = (0..u64::from(CELLS.0 * CELLS.1))
                .filter(|&i| at(before + i) != at(after + i))
                .map(|i| format!("{i}:{:08x}>{:08x}", at(before + i), at(after + i)))
                .collect();
            if !changed.is_empty() {
                let _ = writeln!(file, "{op} {target:#x} {}", changed.join(" "));
            }
        }
        cells.buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn dump_one(
    host: &crate::host::Host,
    copy: &crate::resource::HostTexture,
    frame: u64,
    i: usize,
    resource: crate::object::This,
    d: &D3D12_RESOURCE_DESC,
) {
    let Ok(list) = host.new_list() else { return };
    let texture = &copy.texture;
    let (there, back) = crate::barriers::bracket(copy, crate::barriers::ACCESS_COPY_SOURCE);
    let read = {
        crate::barriers::record_textures(&list.list, &there);
        let read = read_back(&host.device, &list.list, texture);
        let stencil = (matches!(d.Format.0, 19..=22 | 44..=47)
            && d.MipLevels == 1
            && d.DepthOrArraySize == 1)
            .then(|| read_back_of(&host.device, &list.list, texture, 1))
            .flatten();
        crate::barriers::record_textures(&list.list, &back);
        (read, stencil)
    };
    let (read, stencil) = read;
    list.close();
    host.execute(&[&list]);
    if let Some((buffer, footprint)) = stencil {
        stencil_values(&buffer, &footprint, frame, resource);
    }
    let Some((buffer, footprint)) = read else { return };
    let f = footprint.Footprint;
    let mut data = std::ptr::null_mut();
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let pitch = f.RowPitch as usize;
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * f.Height as usize);
        if matches!(d.Format.0, 44..=47) {
            let mut depths = std::collections::HashMap::<u32, u32>::new();
            let mut tops = std::collections::HashMap::<u32, u32>::new();
            for y in 0..f.Height as usize {
                for x in 0..f.Width as usize {
                    let at = y * pitch + x * 4;
                    let w = u32::from_le_bytes(rows[at..at + 4].try_into().unwrap_or([0; 4]));
                    *depths.entry(w & 0xff_ffff).or_default() += 1;
                    *tops.entry(w >> 24).or_default() += 1;
                }
            }
            let most = |m: std::collections::HashMap<u32, u32>| {
                let mut v: Vec<(u32, u32)> = m.into_iter().collect();
                v.sort_by_key(|e| std::cmp::Reverse(e.1));
                (v.len(), v.into_iter().take(12).collect::<Vec<_>>())
            };
            tracing::debug!(?resource, depths = ?most(depths), top_bytes = ?most(tops), "capture: a 24-bit depth plane's values (value, texels)");
        }
        if let Some(rgba) = to_rgba(f.Format.0 as u32, f.Width as usize, f.Height as usize, pitch, rows) {
            let name = format!(
                "frame-{frame}-{i:02}-{resource:?}-{}x{}-f{}",
                d.Width, d.Height, d.Format.0
            );
            save_as(&name, f.Width, f.Height, f.Width as usize * 4, false, &rgba);
        } else {
            tracing::debug!(format = f.Format.0, ?resource, "capture: a target not dumped, for its format");
        }
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn stencil_values(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    frame: u64,
    resource: crate::object::This,
) {
    let f = footprint.Footprint;
    let (w, h, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let mut data = std::ptr::null_mut();
    unsafe {
        if h == 0 || w == 0 || buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * (h - 1) + w);
        let mut values = [0u32; 256];
        let mut bits = [0u32; 8];
        let mut inside = [u32::MAX, u32::MAX, 0, 0];
        for y in 0..h {
            for (x, &v) in rows[y * pitch..y * pitch + w].iter().enumerate() {
                values[usize::from(v)] += 1;
                for (bit, count) in bits.iter_mut().enumerate() {
                    *count += u32::from(v >> bit & 1);
                }
                if v & 8 != 0 {
                    inside = [
                        inside[0].min(x as u32),
                        inside[1].min(y as u32),
                        inside[2].max(x as u32),
                        inside[3].max(y as u32),
                    ];
                }
            }
        }
        let mut most: Vec<(usize, u32)> = values
            .iter()
            .copied()
            .enumerate()
            .filter(|v| v.1 != 0)
            .collect();
        most.sort_by_key(|v| std::cmp::Reverse(v.1));
        most.truncate(16);
        tracing::debug!(
            frame,
            ?resource,
            width = w,
            height = h,
            values = ?most,
            texels_with_bit = ?bits,
            bit3_box = ?inside,
            "capture: a stencil plane's values (value, texels)"
        );
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    let v = match exp {
        0 => man * 2f32.powi(-24),
        31 if man == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}

#[cfg(feature = "diagnostics")]
fn small_float(bits: u32, man: u32) -> f32 {
    let (exp, m) = ((bits >> man) & 0x1f, (bits & ((1 << man) - 1)) as f32);
    match exp {
        0 => m / (1 << man) as f32 * 2f32.powi(-14),
        31 if m == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + m / (1 << man) as f32) * 2f32.powi(e as i32 - 15),
    }
}

#[cfg(feature = "diagnostics")]
fn to_rgba(format: u32, w: usize, h: usize, pitch: usize, rows: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h * 4);
    let px = |x: usize, y: usize, n: usize| &rows[y * pitch + x * n..][..n];
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap_or([0; 4]));
    type Decode = Box<dyn Fn(&[u8]) -> [f32; 3]>;
    let (n, decode): (usize, Decode) = match format {
        27..=32 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[0], p[1], p[2], 255]);
                }
            }
            return Some(out);
        }
        87 | 88 | 90..=93 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[2], p[1], p[0], 255]);
                }
            }
            return Some(out);
        }
        85 | 86 | 115 => {
            let (rb_bits, green_bits) = match format {
                85 => (5, 6),
                86 => (5, 5),
                _ => (4, 4),
            };
            let unorm8 = |value: u16, bits: u32| {
                let max = (1u16 << bits) - 1;
                (((value & max) * 255 + max / 2) / max) as u8
            };
            for y in 0..h {
                for x in 0..w {
                    let word = u16_at(px(x, y, 2), 0);
                    out.extend([
                        unorm8(word >> (rb_bits + green_bits), rb_bits),
                        unorm8(word >> rb_bits, green_bits),
                        unorm8(word, rb_bits),
                        255,
                    ]);
                }
            }
            return Some(out);
        }
        23..=25 | 89 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [(v & 0x3ff) as f32, (v >> 10 & 0x3ff) as f32, (v >> 20 & 0x3ff) as f32]
        })),
        26 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [small_float(v & 0x7ff, 6), small_float(v >> 11 & 0x7ff, 6), small_float(v >> 22, 5)]
        })),
        9..=10 => (8, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), half(u16_at(b, 2))])),
        11..=14 => (8, Box::new(move |b| [0, 1, 2].map(|i| f32::from(u16_at(b, i))))),
        33..=34 => (4, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), 0.0])),
        1..=2 => (16, Box::new(move |b| {
            [0, 1, 2].map(|i| f32::from_bits(u32_at(b, i)))
        })),
        15..=16 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)), f32::from_bits(u32_at(b, 1)), 0.0])),
        35..=38 => (4, Box::new(move |b| [f32::from(u16_at(b, 0)), f32::from(u16_at(b, 1)), 0.0])),
        48..=52 => (2, Box::new(move |b| [f32::from(b[0]), f32::from(b[1]), 0.0])),
        39..=43 => (4, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        19..=22 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        44..=47 => (4, Box::new(move |b| [(u32_at(b, 0) & 0xff_ffff) as f32; 3])),
        53..=54 => (2, Box::new(move |b| [half(u16_at(b, 0)); 3])),
        55..=59 => (2, Box::new(move |b| [f32::from(u16_at(b, 0)); 3])),
        60..=65 => (1, Box::new(move |b| [f32::from(b[0]); 3])),
        _ => return None,
    };
    let values: Vec<[f32; 3]> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| decode(px(x, y, n)))
        .collect();
    let grey = matches!(format, 19..=22 | 39..=47 | 53..=65);
    let finite = values.iter().flatten().copied().filter(|v| v.is_finite());
    let (low, high) = if grey {
        finite.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
    } else {
        (0.0, finite.fold(0.0f32, f32::max))
    };
    let range = (high - low).max(1e-20);
    let above = values.iter().filter(|v| v.iter().any(|c| c.is_finite() && *c > low)).count();
    let nonzero_percent = above as f32 * 100.0 / values.len().max(1) as f32;
    let share = |of: fn(&f32) -> bool| {
        values.iter().filter(|v| v.iter().any(of)).count() as f32 * 100.0 / values.len().max(1) as f32
    };
    let (nan_percent, infinite_percent) = (share(|c| c.is_nan()), share(|c| c.is_infinite()));
    tracing::debug!(format, low, high, nonzero_percent, nan_percent, infinite_percent, "capture: a target's values");
    if matches!(format, 1..=2 | 9..=10) && w * h <= 16 {
        for y in 0..h {
            for x in 0..w {
                let b = px(x, y, n);
                let texel: [f32; 4] = if n == 16 {
                    [0, 1, 2, 3].map(|i| f32::from_bits(u32_at(b, i)))
                } else {
                    [0, 1, 2, 3].map(|i| half(u16_at(b, i)))
                };
                tracing::debug!(format, x, y, ?texel, "capture: a target's texel");
            }
        }
    }
    if format == 42 {
        let (mut set, mut packed_high) = (0usize, 0f32);
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                set += usize::from(v != 0);
                let scale = 2f32.powi((v >> 27) as i32 - 24);
                for k in 0..3 {
                    packed_high = packed_high.max((v >> (9 * k) & 0x1ff) as f32 * scale);
                }
            }
        }
        let nonzero_bits_percent = set as f32 * 100.0 / (w * h).max(1) as f32;
        tracing::debug!(format, nonzero_bits_percent, packed_high, "capture: a target's values as packed light");
        let mut classes = [0usize; 6];
        let mut highest_below_ones = 0u32;
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                classes[match v {
                    0 => 0,
                    1..=15 => 1,
                    16..=255 => 2,
                    256..=0x00ff_ffff => 3,
                    u32::MAX => 5,
                    _ => 4,
                }] += 1;
                if v != u32::MAX {
                    highest_below_ones = highest_below_ones.max(v);
                }
            }
        }
        tracing::debug!(
            format,
            width = w,
            height = h,
            zero = classes[0],
            one_to_15 = classes[1],
            to_255 = classes[2],
            to_24_bits = classes[3],
            larger = classes[4],
            all_ones = classes[5],
            highest_below_ones,
            "capture: a target's values as words"
        );
    }
    let curved = matches!(format, 1..=2 | 9..=10 | 26);
    for v in values {
        if v.iter().any(|c| c.is_nan()) {
            out.extend([255, 0, 255, 255]);
            continue;
        }
        if v.iter().any(|c| c.is_infinite()) {
            out.extend([0, 255, 255, 255]);
            continue;
        }
        let c = v.map(|c| {
            let t = ((c - low) / range).clamp(0.0, 1.0);
            ((if curved { t.cbrt() } else { t }) * 255.0) as u8
        });
        out.extend([c[0], c[1], c[2], 255]);
    }
    Some(out)
}

#[cfg(feature = "diagnostics")]
const GRID: u32 = 4;
#[cfg(feature = "diagnostics")]
const SLOT: u64 = 512;

#[cfg(feature = "diagnostics")]
fn probeable(format: i32, samples: u32, dimension: i32, width: u64, height: u64) -> bool {
    matches!(format, 27..=29 | 87 | 90 | 91)
        && samples == 1
        && dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0
        && width >= 64
        && height >= 64
}

#[cfg(feature = "diagnostics")]
pub(crate) fn probe(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<ID3D12Resource> {
    let d = unsafe { texture.GetDesc() };
    if !probeable(d.Format.0, d.SampleDesc.Count, d.Dimension.0, d.Width, d.Height as u64) {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SLOT * u64::from(GRID * GRID),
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
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        for i in 0..GRID * GRID {
            let (x, y) = (
                (2 * (i % GRID) + 1) * d.Width as u32 / (2 * GRID),
                (2 * (i / GRID) + 1) * d.Height / (2 * GRID),
            );
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * u64::from(i),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let pixel = D3D12_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
        }
        Some(buffer)
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn black(buffer: &ID3D12Resource) -> bool {
    let mut data = std::ptr::null_mut();
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return false;
        }
        let bytes =
            std::slice::from_raw_parts(data.cast::<u8>(), (SLOT * u64::from(GRID * GRID)) as usize);
        let level = bytes
            .chunks(SLOT as usize)
            .flat_map(|pixel| pixel[..3].iter().copied())
            .max()
            .unwrap_or(0);
        buffer.Unmap(0, None);
        let mut levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        if levels.len() == 12 {
            levels.pop_front();
        }
        levels.push_back(level);
        level < 8
    }
}

#[cfg(feature = "diagnostics")]
static LEVELS: std::sync::Mutex<std::collections::VecDeque<u8>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn recent_levels() -> Vec<u8> {
    let levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    levels.iter().copied().collect()
}

#[cfg(test)]
mod png_tests {
    use super::{crc32, half_rows};

    #[test]
    fn crc32_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        let sample: Vec<u8> = (0..1000u32).map(|i| (i * 37 % 251) as u8).collect();
        let mut bitwise = !0u32;
        for &b in &sample {
            bitwise ^= u32::from(b);
            for _ in 0..8 {
                bitwise = (bitwise >> 1) ^ (0xedb8_8320 & (bitwise & 1).wrapping_neg());
            }
        }
        assert_eq!(crc32(&sample), !bitwise);
    }

    #[test]
    fn half_rows_gathers_every_other_row_and_pixel_in_rgba_and_bgra() {
        let (width, height, pitch) = (5usize, 5usize, 20usize);
        let mut rows = vec![0u8; pitch * height];
        for y in 0..height {
            for x in 0..width {
                let at = y * pitch + x * 4;
                rows[at..at + 4].copy_from_slice(&[x as u8, y as u8, (10 * x + y) as u8, 255]);
            }
        }
        let (raw, w, h) = half_rows(width as u32, height as u32, pitch, false, &rows);
        assert_eq!((w, h), (2, 2));
        assert_eq!(raw, [0, 0, 0, 0, 2, 0, 20, 0, 0, 2, 2, 2, 2, 22]);
        let (bgra, _, _) = half_rows(width as u32, height as u32, pitch, true, &rows);
        assert_eq!(bgra, [0, 0, 0, 0, 20, 0, 2, 0, 2, 2, 0, 22, 2, 2]);
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod packed_bgr_tests {
    #[test]
    fn packed_bgr_targets_preserve_color_and_skip_row_padding() {
        for (format, words, mixed) in [
            (85, [0xf800u16, 0x07e0, 0x001f, 0x8408], [132, 130, 66, 255]),
            (86, [0x7c00, 0x03e0, 0x801f, 0xc208], [132, 132, 66, 255]),
            (115, [0x0f00, 0x00f0, 0xf00f, 0xf841], [136, 68, 17, 255]),
        ] {
            let [red, green, blue, blend] = words;
            let rows = [red, green, 0xcafe, blue, blend]
                .map(u16::to_le_bytes)
                .concat();
            let expected = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], mixed].concat();
            assert_eq!(
                super::to_rgba(format, 2, 2, 6, &rows),
                Some(expected),
                "format {format}"
            );
        }
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod probe_shape_tests {
    use super::probeable;

    const TEXTURE2D: i32 = 3;
    const TEXTURE1D: i32 = 2;
    const TEXTURE3D: i32 = 4;

    #[test]
    fn probe_rejects_shapes_copy_texture_region_cannot_read() {
        assert!(!probeable(27, 2, TEXTURE2D, 1920, 1080), "2x MSAA target");
        assert!(!probeable(27, 4, TEXTURE2D, 1920, 1080), "4x MSAA target");
        assert!(!probeable(27, 1, TEXTURE1D, 1920, 1080), "1D texture");
        assert!(!probeable(27, 1, TEXTURE3D, 1920, 1080), "3D texture");
        assert!(!probeable(27, 1, 0, 1920, 1080), "buffer");
        assert!(!probeable(27, 1, TEXTURE2D, 63, 1080), "width 63");
        assert!(!probeable(27, 1, TEXTURE2D, 1920, 0), "height 0");
        assert!(!probeable(27, 1, TEXTURE2D, 0, 0), "zero-sized");
        assert!(!probeable(0, 1, TEXTURE2D, 1920, 1080), "R32G32B32A32_FLOAT");
    }

    #[test]
    fn probe_still_accepts_single_sampled_texture2d_targets() {
        for format in [27i32, 28, 29, 87, 90, 91] {
            assert!(probeable(format, 1, TEXTURE2D, 1920, 1080), "format {format}");
            assert!(probeable(format, 1, TEXTURE2D, 64, 64), "format {format} at 64x64");
        }
    }
}
