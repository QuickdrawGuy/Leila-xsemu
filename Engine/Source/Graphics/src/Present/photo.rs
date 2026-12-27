use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::{D3D12_PLACED_SUBRESOURCE_FOOTPRINT, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::*;

static WAITING: AtomicBool = AtomicBool::new(false);
static WANTED: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn ask(path: PathBuf) {
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    *wanted = Some(path);
    WAITING.store(true, Ordering::Release);
}

pub(crate) fn waiting() -> bool {
    WAITING.load(Ordering::Acquire)
}

pub(crate) fn take() -> Option<PathBuf> {
    if !waiting() {
        return None;
    }
    let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
    WAITING.store(false, Ordering::Release);
    wanted.take()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pixels {
    Rgba8,
    Bgra8,
    Ten,
    Hdr10(f32),
}

fn pixels(format: DXGI_FORMAT, hdr: bool, white: f32) -> Option<Pixels> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some(Pixels::Rgba8),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(Pixels::Bgra8),
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
            Some(if hdr { Pixels::Hdr10(white) } else { Pixels::Ten })
        }
        _ => None,
    }
}

pub(crate) fn save(path: PathBuf, buffer: &ID3D12Resource, footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT) {
    let f = footprint.Footprint;
    let Some(kind) = pixels(f.Format, crate::hdr::hdr_active(), crate::hdr::paper_white()) else {
        tracing::warn!(format = f.Format.0, "photo: not saved, a picture of this kind is not read");
        return;
    };
    let mut data = std::ptr::null_mut();
    let rows = unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), f.RowPitch as usize * f.Height as usize).to_vec();
        buffer.Unmap(0, None);
        rows
    };
    let write = move || match write_file(&path, &png(f.Width, f.Height, f.RowPitch as usize, kind, &rows)) {
        Ok(()) => tracing::info!(width = f.Width, height = f.Height, ?kind, "photo: saved as {}", path.display()),
        Err(e) => tracing::warn!("photo: not saved as {}: {e}", path.display()),
    };
    if let Err(e) = std::thread::Builder::new().name("photo".into()).spawn(write) {
        tracing::warn!(error = %e, "photo: not saved, no thread for it");
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let part = path.with_extension("part");
    let done = std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

fn png(width: u32, height: u32, pitch: usize, kind: Pixels, rows: &[u8]) -> Vec<u8> {
    let line = width as usize * 3;
    let mut raw = Vec::with_capacity((line + 1) * height as usize);
    let mut above = vec![0u8; line];
    let mut now = Vec::with_capacity(line);
    let tables = match kind {
        Pixels::Hdr10(white) => Some(Hdr::new(white)),
        _ => None,
    };
    for row in rows.chunks(pitch).take(height as usize) {
        now.clear();
        for p in row[..width as usize * 4].chunks_exact(4) {
            let ten = || {
                let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                [v & 0x3ff, v >> 10 & 0x3ff, v >> 20 & 0x3ff]
            };
            now.extend(match (kind, &tables) {
                (Pixels::Rgba8, _) => [p[0], p[1], p[2]],
                (Pixels::Bgra8, _) => [p[2], p[1], p[0]],
                (_, Some(hdr)) => hdr.plain(ten()),
                (_, None) => ten().map(|c| ((c * 255 + 511) / 1023) as u8),
            });
        }
        raw.push(2);
        raw.extend(now.iter().zip(&above).map(|(a, b)| a.wrapping_sub(*b)));
        std::mem::swap(&mut above, &mut now);
    }
    crate::capture::png_rgb(width, height, &raw, 6)
}

struct Hdr {
    light: Vec<f32>,
    code: Vec<u8>,
}

impl Hdr {
    const CODES: usize = 4096;
    const KNEE: f32 = 0.75;

    fn new(white: f32) -> Self {
        let light = (0..1024).map(|c| pq_nits(c as f32 / 1023.0) / white).collect();
        let code = (0..=Self::CODES)
            .map(|i| {
                let v = (i as f32 / Self::CODES as f32).powi(2);
                let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                (s * 255.0).round() as u8
            })
            .collect();
        Hdr { light, code }
    }

    fn plain(&self, ten: [u32; 3]) -> [u8; 3] {
        let [r, g, b] = ten.map(|c| self.light[c as usize]);
        let c = [
            1.660_49 * r - 0.587_64 * g - 0.072_85 * b,
            -0.124_55 * r + 1.132_9 * g - 0.008_35 * b,
            -0.018_15 * r - 0.100_58 * g + 1.118_73 * b,
        ];
        let top = c[0].max(c[1]).max(c[2]);
        let keep = if top > Self::KNEE { bent(top) / top } else { 1.0 };
        c.map(|v| self.code[((v * keep).clamp(0.0, 1.0).sqrt() * Self::CODES as f32).round() as usize])
    }
}

fn bent(v: f32) -> f32 {
    let room = 1.0 - Hdr::KNEE;
    let over = (v - Hdr::KNEE) / room;
    Hdr::KNEE + room * over / (1.0 + over)
}

fn pq_nits(v: f32) -> f32 {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 4096.0 * 128.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 4096.0 * 32.0;
    const C3: f32 = 2392.0 / 4096.0 * 32.0;
    let p = v.max(0.0).powf(1.0 / M2);
    10_000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpacked(png: &[u8]) -> Vec<u8> {
        let at = png.windows(4).position(|w| w == b"IDAT").expect("a picture's data");
        let len = u32::from_be_bytes(png[at - 4..at].try_into().unwrap()) as usize;
        let mut out = vec![0u8; 1 << 16];
        let (raw, rc) = zlib_rs::decompress_slice(&mut out, &png[at + 4..at + 4 + len], zlib_rs::InflateConfig::default());
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        raw.to_vec()
    }

    #[test]
    fn a_picture_is_taken_once() {
        assert!(!waiting() && take().is_none());
        ask(PathBuf::from("a.png"));
        ask(PathBuf::from("b.png"));
        assert!(waiting());
        assert_eq!(take(), Some(PathBuf::from("b.png")));
        assert!(!waiting() && take().is_none());
    }

    #[test]
    fn rows_are_told_by_the_row_above_and_padding_is_left_out() {
        let rows = [1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, 2, 2, 2, 0, 4, 4, 4, 0, 9, 9, 9, 9];
        assert_eq!(unpacked(&png(2, 2, 12, Pixels::Rgba8, &rows)), [2, 1, 2, 3, 4, 5, 6, 2, 1, 0, 255, 0, 255, 254]);
        assert_eq!(unpacked(&png(2, 1, 12, Pixels::Bgra8, &rows)), [2, 3, 2, 1, 6, 5, 4]);
        let ten = |r: u32, g: u32, b: u32| (r | g << 10 | b << 20 | 3 << 30).to_le_bytes();
        assert_eq!(unpacked(&png(1, 1, 4, Pixels::Ten, &ten(1023, 0, 512))), [2, 255, 0, 128]);
    }

    #[test]
    fn hdr_keeps_grey_grey_black_black_and_loses_no_step_upwards() {
        assert!((pq_nits(1.0) - 10_000.0).abs() < 1.0 && pq_nits(0.0) == 0.0);
        assert!((pq_nits(0.508) - 100.0).abs() < 1.5);
        let hdr = Hdr::new(150.0);
        assert_eq!(hdr.plain([0; 3]), [0; 3]);
        let mut last = 0;
        for code in 0..1024 {
            let [r, g, b] = hdr.plain([code; 3]);
            assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "{code}: {r} {g} {b}");
            assert!(g >= last, "{code}");
            last = g;
        }
        assert!(last >= 254);
        let half = (0..1024).find(|&c| pq_nits(c as f32 / 1023.0) >= 75.0).unwrap();
        assert!(hdr.plain([half; 3])[1].abs_diff(188) <= 1);
        let [r, g, b] = hdr.plain([700, 100, 100]);
        assert!(r > 200 && g < 60 && b < 60, "{r} {g} {b}");
    }

    #[test]
    fn the_kinds_of_picture() {
        assert_eq!(pixels(DXGI_FORMAT_R10G10B10A2_UNORM, true, 150.0), Some(Pixels::Hdr10(150.0)));
        assert_eq!(pixels(DXGI_FORMAT_R10G10B10A2_UNORM, false, 150.0), Some(Pixels::Ten));
        assert_eq!(pixels(DXGI_FORMAT_B8G8R8A8_UNORM, true, 150.0), Some(Pixels::Bgra8));
        assert_eq!(pixels(DXGI_FORMAT_R16G16B16A16_FLOAT, false, 150.0), None);
    }
}
