use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::font::{bpp, painter};
use super::{Host, HostList, transition};

use super::font::{LOGO, LOGO_SIDE as SIDE};
const BLACK: u32 = 64;
const UPLOADS: usize = 4;
const IN: f32 = 0.8;
const HOLD: f32 = 1.8;
const OUT: f32 = 0.8;

fn fade(t: f32) -> Option<f32> {
    if t < 0.0 || t >= IN + HOLD + OUT {
        return None;
    }
    let a = if t < IN {
        t / IN
    } else if t < IN + HOLD {
        1.0
    } else {
        1.0 - (t - IN - HOLD) / OUT
    };
    let a = a.clamp(0.0, 1.0);
    Some(a * a * (3.0 - 2.0 * a))
}

fn tiles(width: u32, height: u32, wide: u32, tall: u32) -> Vec<(u32, u32, u32, u32)> {
    let mut out = Vec::new();
    let mut y = 0;
    while y < height {
        let h = tall.min(height - y);
        let mut x = 0;
        while x < width {
            let w = wide.min(width - x);
            out.push((x, y, w, h));
            x += w;
        }
        y += h;
    }
    out
}

fn wanted() -> bool {
    std::env::var_os("LEILA_LAUNCHER").is_some_and(|v| v == "1") && std::env::var_os("LEILA_SPLASH").is_none_or(|v| v != "0")
}

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    used: bool,
}

unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let bytes_per = bpp(format)?;
        let side = SIDE as u32 * scale;
        let pitch = (side * bytes_per).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(side + BLACK);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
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
        Some(Buffers { format, scale, pitch, uploads, card: card?, turn: 0, used: false })
    }

    fn write(&mut self, alpha: f32) {
        let Some((bytes_per, mut paint)) = painter(self.format) else { return };
        let (scale, pitch, side) = (self.scale as usize, self.pitch as usize, SIDE * self.scale as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        let to = self.uploads[self.turn].1;
        let mut source = vec![0u8; SIDE * bytes_per];
        let mut row = vec![0u8; side * bytes_per];
        let mut black = vec![0u8; bytes_per];
        paint([0, 0, 0], &mut black);
        for y in 0..side + BLACK as usize {
            if y >= side {
                if y == side {
                    for px in row.chunks_exact_mut(bytes_per) {
                        px.copy_from_slice(&black);
                    }
                }
            } else if y % scale == 0 {
                let line = (y / scale) * SIDE * 4;
                for x in 0..SIDE {
                    let i = line + x * 4;
                    let k = f32::from(LOGO[i + 3]) / 255.0 * alpha;
                    let px = [0, 1, 2].map(|c| (f32::from(LOGO[i + c]) * k + 0.5) as u8);
                    paint(px, &mut source[x * bytes_per..(x + 1) * bytes_per]);
                }
                for x in 0..side {
                    let from = (x / scale) * bytes_per;
                    row[x * bytes_per..(x + 1) * bytes_per].copy_from_slice(&source[from..from + bytes_per]);
                }
            }
            unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), to.add(y * pitch), row.len()) };
        }
    }
}

pub(super) struct Splash {
    began: Option<Instant>,
    done: bool,
    failed: bool,
    buffers: Option<Buffers>,
}

impl Splash {
    pub(super) fn new() -> Splash {
        Splash { began: None, done: !wanted(), failed: false, buffers: None }
    }

    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        if self.done || self.failed {
            return;
        }
        let began = *self.began.get_or_insert_with(Instant::now);
        let Some(alpha) = fade(began.elapsed().as_secs_f32()) else {
            self.done = true;
            std::mem::forget(self.buffers.take());
            return;
        };
        let scale = (height / 540).max(1).min((width / SIDE as u32).max(1)).min((height.saturating_sub(BLACK) / SIDE as u32).max(1));
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
        }
        let Some(buffers) = &mut self.buffers else { return };
        buffers.write(alpha);
        let side = SIDE as u32 * scale;
        if side > width || side > height {
            return;
        }
        let list = &list.list;
        unsafe {
            if std::mem::replace(&mut buffers.used, true) {
                list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
            list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: side,
                            Height: side + BLACK,
                            Depth: 1,
                            RowPitch: buffers.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            for (x, y, w, h) in tiles(width, height, side, BLACK) {
                let part = D3D12_BOX { left: 0, top: side, front: 0, right: w, bottom: side + h, back: 1 };
                list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
            }
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: side, bottom: side, back: 1 };
            list.CopyTextureRegion(&to, (width - side) / 2, (height - side) / 2, 0, &from, Some(&part));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_fades_in_holds_and_fades_out() {
        assert_eq!(fade(-0.1), None);
        assert_eq!(fade(0.0), Some(0.0));
        assert!(fade(IN / 2.0).is_some_and(|a| a > 0.0 && a < 1.0));
        assert_eq!(fade(IN + HOLD / 2.0), Some(1.0));
        assert!(fade(IN + HOLD + OUT / 2.0).is_some_and(|a| a > 0.0 && a < 1.0));
        assert_eq!(fade(IN + HOLD + OUT), None);
        let mut last = 0.0;
        for i in 0..80 {
            let a = fade(i as f32 * IN / 80.0).unwrap();
            assert!(a >= last);
            last = a;
        }
    }

    #[test]
    fn the_black_tiles_cover_the_picture_once() {
        for (w, h, side) in [(2560u32, 1440u32, 512u32), (1920, 1080, 512), (1366, 768, 256), (100, 50, 256)] {
            let t = tiles(w, h, side, BLACK);
            assert_eq!(t.iter().map(|&(_, _, a, b)| u64::from(a) * u64::from(b)).sum::<u64>(), u64::from(w) * u64::from(h));
            assert!(t.iter().all(|&(x, y, a, b)| a > 0 && b > 0 && a <= side && b <= BLACK && x + a <= w && y + b <= h));
        }
    }

    #[test]
    fn the_logo_is_its_square_of_pixels() {
        assert_eq!(LOGO.len(), SIDE * SIDE * 4);
        assert!(LOGO.chunks(4).any(|p| p[3] == 255 && p[0] > 200) && LOGO.chunks(4).any(|p| p[3] == 255 && p[0] < 20));
    }
}
