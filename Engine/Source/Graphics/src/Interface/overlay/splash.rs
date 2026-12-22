
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

use super::{Picture, Texel, encode};

const LOGO: &[u8] = include_bytes!("leila-logo.rgba");
const SIDE: u32 = 256;
const BLACK: u32 = 64;
const IN: f32 = 0.8;
const HOLD: f32 = 1.8;
const OUT: f32 = 0.8;

fn fade(t: f32) -> Option<f32> {
    if !(0.0..IN + HOLD + OUT).contains(&t) {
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

fn logo_place(width: u32, height: u32) -> Option<(u32, u32, u32)> {
    let scale = (height / 540).max(1).min((width / SIDE).max(1)).min((height.saturating_sub(BLACK) / SIDE).max(1));
    let side = SIDE * scale;
    (side <= width && side <= height).then(|| (side, (width - side) / 2, (height - side) / 2))
}

fn wanted() -> bool {
    std::env::var_os("LEILA_LAUNCHER").is_some_and(|v| v == "1") && std::env::var_os("LEILA_SPLASH").is_none_or(|v| v != "0")
}

static DONE: AtomicBool = AtomicBool::new(false);
static BEGAN: Mutex<Option<Instant>> = Mutex::new(None);

struct Uploaded {
    key: (u32, u32, i32),
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}
static UPLOADED: Mutex<Option<Uploaded>> = Mutex::new(None);

pub(super) fn active() -> bool {
    if DONE.load(Ordering::Relaxed) {
        return false;
    }
    if !wanted() {
        DONE.store(true, Ordering::Relaxed);
        return false;
    }
    true
}

fn picture(scale: u32, alpha: f32) -> Picture {
    let side = SIDE * scale;
    let mut pixels = vec![[0u8; 3]; (side * (side + BLACK)) as usize];
    for y in 0..side {
        for x in 0..side {
            let i = (((y / scale) * SIDE + x / scale) * 4) as usize;
            let k = f32::from(LOGO[i + 3]) / 255.0 * alpha;
            pixels[(y * side + x) as usize] = [0, 1, 2].map(|c| (f32::from(LOGO[i + c]) * k + 0.5) as u8);
        }
    }
    Picture { width: side, height: side + BLACK, pixels, rgba: None }
}

pub(super) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    format: DXGI_FORMAT,
    texel: Texel,
    width: u32,
    height: u32,
) -> Option<ID3D12Resource> {
    let began = *BEGAN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
    let Some(alpha) = fade(began.elapsed().as_secs_f32()) else {
        DONE.store(true, Ordering::Relaxed);
        *UPLOADED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return None;
    };
    let Some((side, x, y)) = logo_place(width, height) else { return None };
    let scale = side / SIDE;
    let key = (scale, alpha.to_bits(), format.0);
    let mut cache = UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
    let hit = cache.as_ref().filter(|u| u.key == key).map(|u| (u.buffer.clone(), u.footprint));
    let (buffer, footprint) = match hit {
        Some(hit) => hit,
        None => {
            let picture = picture(scale, alpha);
            let pitch = (u64::from(picture.width) * texel.bytes() as u64).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT));
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, pitch * u64::from(picture.height))?;
            unsafe { encode(&picture, texel, data, pitch as usize) };
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: picture.width,
                    Height: picture.height,
                    Depth: 1,
                    RowPitch: pitch as u32,
                },
            };
            *cache = Some(Uploaded { key, buffer: buffer.clone(), footprint });
            (buffer, footprint)
        }
    };
    let rtv = host.rtv(0, Some(back), None);
    let from = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(&buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    let to = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(back) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    unsafe {
        list.ResourceBarrier(&[transition(
            back,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )]);
        list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0], None);
        list.ResourceBarrier(&[transition(
            back,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        let part = D3D12_BOX { left: 0, top: 0, front: 0, right: side, bottom: side, back: 1 };
        list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
    }
    Some(buffer)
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
    }

    #[test]
    fn the_logo_is_centred_and_fits_or_is_not_drawn() {
        for (w, h) in [(2560u32, 1440u32), (1920, 1080), (1366, 768), (3840, 2160)] {
            let (side, x, y) = logo_place(w, h).expect("the logo fits");
            assert!(side > 0 && side % SIDE == 0);
            assert_eq!((x, y), ((w - side) / 2, (h - side) / 2));
            assert!(x + side <= w && y + side <= h);
        }
        assert_eq!(logo_place(100, 50), None);
    }

    #[test]
    fn the_logo_is_its_square_of_pixels() {
        assert_eq!(LOGO.len(), (SIDE * SIDE * 4) as usize);
        let p = picture(2, 1.0);
        assert_eq!((p.width, p.height), (512, 512 + BLACK));
        assert!(p.pixels[(512 * 512) as usize..].iter().all(|px| *px == [0, 0, 0]));
    }
}
