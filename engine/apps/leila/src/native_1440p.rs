use anyhow::{Context, Result, ensure};
use leila_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
use leila_hle::streamline::Mode;
use leila_loader::PreparedImage;

pub(super) fn same(bytes: &[u8], hash: &str) -> bool {
    blake3::hash(bytes).to_hex().as_str() == hash
}

pub(super) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const ALLOW_MODDED_ENV: &str = "LEILA_ALLOW_MODDED";

fn allow_modded() -> bool {
    std::env::var(ALLOW_MODDED_ENV).as_deref() == Ok("1")
}

pub(super) fn size() -> (u32, u32) {
    static SIZE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        let asked = std::env::var("LEILA_NATIVE_SIZE").ok().and_then(|v| {
            let (w, h) = v.trim().split_once(['x', 'X'])?;
            Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
        });
        match asked {
            Some(size) if usable(size) && starts(size) => size,
            Some(size) if usable(size) && held_to_1440(size).is_some() => {
                let held = held_to_1440(size).unwrap_or(DEFAULT);
                println!(
                    "display        LEILA_NATIVE_SIZE={}x{}: the game does not start with more than 1440 lines in a shape wider than 16:9; {}x{} is used",
                    size.0, size.1, held.0, held.1
                );
                held
            }
            Some(size) if usable(size) => {
                println!(
                    "display        LEILA_NATIVE_SIZE={}x{} left out: the game stops at start below 1440 lines or taller than 16:9; 2560x1440 is used (the window scales it to the screen)",
                    size.0, size.1
                );
                DEFAULT
            }
            _ if std::env::var("LEILA_NATIVE_WIDE").as_deref() == Ok("1") => {
                monitor_size().map_or(DEFAULT, for_monitor)
            }
            _ => DEFAULT,
        }
    })
}

const DEFAULT: (u32, u32) = (2560, 1440);

fn starts((w, h): (u32, u32)) -> bool {
    let wide = u64::from(w) * 9 >= u64::from(h) * 16;
    let sixteen_nine = u64::from(w) * 9 == u64::from(h) * 16;
    wide && (h == DEFAULT.1 || (h > DEFAULT.1 && sixteen_nine))
}

fn held_to_1440((w, h): (u32, u32)) -> Option<(u32, u32)> {
    if h <= DEFAULT.1 || u64::from(w) * 9 <= u64::from(h) * 16 {
        return None;
    }
    let width = (u64::from(DEFAULT.1) * u64::from(w) / u64::from(h)) as u32 / 8 * 8;
    let size = (width, DEFAULT.1);
    (usable(size) && starts(size)).then_some(size)
}

fn usable((w, h): (u32, u32)) -> bool {
    (1280..=7680).contains(&w) && (720..=4320).contains(&h) && w % 8 == 0 && h % 8 == 0
}

fn for_monitor((w, h): (u32, u32)) -> (u32, u32) {
    if w == 0 || h == 0 {
        return DEFAULT;
    }
    if (u64::from(w) * 9).abs_diff(u64::from(h) * 16) * 100 <= u64::from(h) * 16 {
        return DEFAULT;
    }
    if h < DEFAULT.1 || u64::from(w) * 9 < u64::from(h) * 16 {
        return DEFAULT;
    }
    let height = h.min(DEFAULT.1) / 8 * 8;
    let width = (u64::from(height) * u64::from(w) / u64::from(h)) as u32 / 8 * 8;
    let size = (width.min(7680), height);
    if usable(size) { size } else { DEFAULT }
}

#[cfg(windows)]
fn monitor_size() -> Option<(u32, u32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?))
}

#[cfg(not(windows))]
fn monitor_size() -> Option<(u32, u32)> {
    None
}

pub(super) fn width() -> u32 {
    size().0
}
pub(super) fn height() -> u32 {
    size().1
}
const SDR_MODE: u32 = 0x0615_c100;
const STOCK_SDR_MODE: &str = "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf";
const LEGACY_UI_WIDTH: u32 = 3840;
const LEGACY_UI_HEIGHT: u32 = 2160;
const UI_POOL: u32 = 0x0247_ad4a;
const UI_POOL_S: u32 = 0x0247_ad45;
const TEMPORAL_SCALE: u32 = 0x028f_1e7e;
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

fn settings_cave_bytes() -> Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]);
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]);
    cave.extend_from_slice(&[0x48, 0xb8]);
    cave.extend_from_slice(&pair(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]);
    cave.extend_from_slice(&[0x48, 0xb8]);
    cave.extend_from_slice(&pair(width(), height()));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]);
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9);
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

fn settings_copy_bytes() -> Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

fn ui_surface_bytes(width: u32, height: u32) -> Result<u64> {
    let texture = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        swizzle: Swizzle::SW_64KB_D_X,
    })
    .map_err(|error| anyhow::anyhow!("UI surface layout ({width}x{height}): {error:?}"))?;
    Ok(texture.size.next_multiple_of(64 * 1024))
}

fn ui_pool_bytes(targets: (u32, u32)) -> Result<u32> {
    let bytes = ui_surface_bytes(LEGACY_UI_WIDTH, LEGACY_UI_HEIGHT)? * 2 + ui_surface_bytes(targets.0, targets.1)? * 2;
    Ok(u32::try_from(bytes.next_multiple_of(2 << 20))?)
}

fn ui_pool_s_bytes(output: (u32, u32)) -> Result<u32> {
    ui_pool_bytes(if output == (3840, 2160) { output } else { DEFAULT })
}

pub(super) fn prepare(image: &mut PreparedImage, render_1080p: bool, series_s: bool) -> Result<(u32, u32)> {
    ensure!(
        allow_modded() || image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "1440p output is only known for the retail build {RETAIL_BUILD} (set {ALLOW_MODDED_ENV}=1 to allow a modded copy)"
    );

    ensure!(same(&field::<16>(image, SDR_MODE)?[..], STOCK_SDR_MODE), "unexpected Series X SDR mode");

    let pool_size = ui_pool_bytes(DEFAULT)?;
    let pool = field::<5>(image, UI_POOL)?;
    ensure!(*pool == [0xb9, 0, 0, 0, 4], "unexpected Series X UI pool size");
    pool[1..].copy_from_slice(&pool_size.to_le_bytes());
    if series_s {
        let pool_s = field::<5>(image, UI_POOL_S)?;
        ensure!(*pool_s == [0xb8, 0, 0, 0x20, 5], "unexpected Series S UI pool size");
        pool_s[1..].copy_from_slice(&ui_pool_s_bytes(size())?.to_le_bytes());
    }

    let site = field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)?;
    ensure!(same(&site[..], STOCK_SETTINGS_COPY), "unexpected settings copy");
    let cave = field::<SETTINGS_CAVE_LEN>(image, SETTINGS_CAVE)?;
    ensure!(cave.iter().all(|b| *b == 0xcc), "settings cave is not free padding");
    let code = settings_cave_bytes()?;
    cave[..code.len()].copy_from_slice(&code);
    *field::<SETTINGS_COPY_LEN>(image, SETTINGS_COPY)? = settings_copy_bytes()?;

    let scale = field::<4>(image, TEMPORAL_SCALE)?;
    ensure!(*scale == (2.0f32 / 3.0).to_le_bytes(), "unexpected Series X temporal scene scale");
    let (render_width, render_height) = if render_1080p { (1920, 1080) } else { (width(), height()) };
    *scale = (render_width as f32 / width() as f32).to_le_bytes();
    Ok((render_width, render_height))
}

const RENDERER_SELECTION: u32 = 0x007e_9421;
const STOCK_RENDERER_SELECTION: &str = "f0633abf37df17124108b1e37be64645bd4b2412b0524c2f89334f22bd948464";
const UPSCALER_SIZING: u32 = 0x028e_f69a;
const STOCK_UPSCALER_SIZING: &str = "2ae2ac102d12ca003cb218413ef018e4dba68fc2003654a30c1743e13a820ffd";
const NATIVE_LOAD: u32 = 0x028e_f6a8;
const STOCK_NATIVE_LOAD: &str = "2579c24601d173b086a8136edf54ffd82720e6bf186f9139274bb09a45ddadf5";
const SCALED_LOAD: u32 = 0x028e_f6b2;
const STOCK_SCALED_LOAD: &str = "e218882c95d2e16163a409d55b3451519414eb87c4d6220785dc09852d4e14f4";
const UPSCALER_SCALE: u32 = 0x0615_d95c;

pub(super) fn prepare_temporal(image: &mut PreparedImage) -> Result<()> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "the renderer selection is only known for the retail build {RETAIL_BUILD}"
    );
    ensure!(same(&field::<8>(image, RENDERER_SELECTION)?[..], STOCK_RENDERER_SELECTION), "unexpected renderer selection");
    *field::<8>(image, RENDERER_SELECTION)? = [0xb8, 6, 0, 0, 0, 0x90, 0x90, 0x90];
    Ok(())
}

pub(super) fn prepare_upscaler(image: &mut PreparedImage, mode: Mode) -> Result<()> {
    ensure!(
        allow_modded() || image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "the upscaler path is only known for the retail build {RETAIL_BUILD} (set {ALLOW_MODDED_ENV}=1 to allow a modded copy)"
    );
    ensure!(same(&field::<8>(image, RENDERER_SELECTION)?[..], STOCK_RENDERER_SELECTION), "unexpected renderer selection");
    ensure!(same(&field::<14>(image, UPSCALER_SIZING)?[..], STOCK_UPSCALER_SIZING), "unexpected upscaler render size selection");
    ensure!(same(&field::<10>(image, NATIVE_LOAD)?[..], STOCK_NATIVE_LOAD), "unexpected upscaler native scale load");
    ensure!(same(&field::<8>(image, SCALED_LOAD)?[..], STOCK_SCALED_LOAD), "unexpected upscaler scaled load");
    ensure!(*field::<4>(image, UPSCALER_SCALE)? == (2.0f32 / 3.0).to_le_bytes(), "unexpected upscaler scale");
    let temporal = f32::from_le_bytes(*field::<4>(image, TEMPORAL_SCALE)?);
    ensure!(
        temporal == 2.0 / 3.0 || temporal == 1.0,
        "unexpected temporal scene scale {temporal} (stock 2/3, or 1 with the 1440p output)"
    );
    *field::<8>(image, RENDERER_SELECTION)? = [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90];
    *field::<14>(image, UPSCALER_SIZING)? = [0xb8, mode.ffx_mode(), 0, 0, 0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0xeb, 0x0a];
    if mode != Mode::Quality {
        let literal = NATIVE_LOAD + 4;
        *field::<4>(image, literal)? = mode.scale().to_le_bytes();
        let displacement = literal as i32 - (SCALED_LOAD as i32 + 8);
        *field::<4>(image, SCALED_LOAD + 4)? = displacement.to_le_bytes();
    }
    *field::<4>(image, TEMPORAL_SCALE)? = mode.scale().to_le_bytes();
    Ok(())
}

pub(super) fn prepare_native_scene(image: &mut PreparedImage) -> Result<()> {
    ensure!(
        image.original_hash.to_hex().as_str() == RETAIL_BUILD,
        "the full-size scene is only known for the retail build {RETAIL_BUILD}"
    );
    let scale = field::<4>(image, TEMPORAL_SCALE)?;
    ensure!(*scale == (2.0f32 / 3.0).to_le_bytes(), "unexpected Series X temporal scene scale");
    *scale = 1.0f32.to_le_bytes();
    Ok(())
}

fn field<const N: usize>(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; N]> {
    let offset = image.info.rva_to_file_offset(rva).context("display profile field missing")? as usize;
    image
        .bytes
        .get_mut(offset..offset + N)
        .context("incomplete display profile field")?
        .try_into()
        .context("invalid display profile field length")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_follows_the_monitor_shape() {
        assert_eq!(for_monitor((1920, 1080)), (2560, 1440));
        assert_eq!(for_monitor((3840, 2160)), (2560, 1440));
        assert_eq!(for_monitor((3440, 1440)), (3440, 1440));
        assert_eq!(for_monitor((5120, 1440)), (5120, 1440));
        assert_eq!(for_monitor((5120, 2160)), (3408, 1440));
        assert_eq!(for_monitor((3840, 1820)), (3032, 1440));
        assert_eq!(for_monitor((0, 0)), (2560, 1440));
        assert_eq!(for_monitor((2560, 1080)), (2560, 1440));
        assert_eq!(for_monitor((3840, 1080)), (2560, 1440));
        assert_eq!(for_monitor((4096, 1152)), (2560, 1440));
        assert_eq!(for_monitor((2752, 1152)), (2560, 1440));
        assert_eq!(for_monitor((1920, 1200)), (2560, 1440));
        assert_eq!(for_monitor((2560, 1600)), (2560, 1440));
        assert_eq!(for_monitor((3840, 2400)), (2560, 1440));
        assert!(starts((2560, 1440)) && starts((3840, 2160)) && starts((3440, 1440)));
        assert!(!starts((1920, 1080)) && !starts((2560, 1600)) && !starts((1280, 720)));
        assert!(!starts((3840, 1600)) && !starts((5120, 2160)));
        assert_eq!(held_to_1440((3840, 1600)), Some((3456, 1440)));
        assert_eq!(held_to_1440((5120, 2160)), Some((3408, 1440)));
        assert_eq!(held_to_1440((3840, 2160)), None);
        assert_eq!(held_to_1440((3440, 1440)), None);
    }

    #[test]
    fn ui_pool_sizes() {
        assert_eq!(ui_pool_bytes((1920, 1080)).unwrap(), 0x520_0000);
        assert_eq!(ui_pool_bytes(DEFAULT).unwrap(), 0x5e0_0000);
        assert_eq!(ui_pool_s_bytes(DEFAULT).unwrap(), 0x5e0_0000);
        assert_eq!(ui_pool_s_bytes((3440, 1440)).unwrap(), 0x5e0_0000);
        assert_eq!(ui_pool_s_bytes((3840, 2160)).unwrap(), 0x800_0000);
    }

    #[test]
    fn grows_the_series_s_ui_pool_to_the_series_x_size() {
        let Some(path) = std::env::var_os("LEILA_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut image = leila_loader::prepare(&bytes).unwrap();
        prepare(&mut image, false, false).unwrap();
        assert_eq!(*field::<5>(&mut image, UI_POOL_S).unwrap(), [0xb8, 0, 0, 0x20, 5]);
        let mut image = leila_loader::prepare(&bytes).unwrap();
        prepare(&mut image, false, true).unwrap();
        let x = *field::<5>(&mut image, UI_POOL).unwrap();
        let s = *field::<5>(&mut image, UI_POOL_S).unwrap();
        assert_eq!((s[0], &s[1..]), (0xb8, &x[1..]));
        assert!(u32::from_le_bytes(x[1..].try_into().unwrap()) > 0x0520_0000);
    }

    #[test]
    fn patches_the_retail_image_for_1440p() {
        let Some(path) = std::env::var_os("LEILA_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for (render_1080p, scene) in [(false, (2560, 1440)), (true, (1920, 1080))] {
            let mut image = leila_loader::prepare(&bytes).unwrap();
            assert_eq!(prepare(&mut image, render_1080p, false).unwrap(), scene);
            assert!(same(&field::<16>(&mut image, SDR_MODE).unwrap()[..], STOCK_SDR_MODE));
            let scale = f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap());
            assert_eq!((width() as f32 * scale) as u32, scene.0);
            assert_eq!(*field::<5>(&mut image, UI_POOL).unwrap(), [0xb9, 0x00, 0x00, 0xe0, 0x05]);
            assert_eq!(*field::<SETTINGS_COPY_LEN>(&mut image, SETTINGS_COPY).unwrap(), settings_copy_bytes().unwrap());
            let code = settings_cave_bytes().unwrap();
            let cave = *field::<SETTINGS_CAVE_LEN>(&mut image, SETTINGS_CAVE).unwrap();
            assert_eq!(cave[..code.len()], code[..]);
            let back = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap());
            assert_eq!((SETTINGS_CAVE + code.len() as u32).wrapping_add_signed(back), SETTINGS_COPY + SETTINGS_COPY_LEN as u32);
            assert!(prepare(&mut image, render_1080p, false).is_err());
        }
    }

    #[test]
    fn patches_the_renderer_to_its_temporal_pass() {
        let Some(path) = std::env::var_os("LEILA_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut image = leila_loader::prepare(&bytes).unwrap();
        prepare_temporal(&mut image).unwrap();
        assert_eq!(*field::<8>(&mut image, RENDERER_SELECTION).unwrap(), [0xb8, 6, 0, 0, 0, 0x90, 0x90, 0x90]);
        assert!(prepare_temporal(&mut image).is_err());
    }

    #[test]
    fn patches_the_upscaler_path() {
        let Some(path) = std::env::var_os("LEILA_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        for native in [false, true] {
            for mode in [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance] {
                let mut image = leila_loader::prepare(&bytes).unwrap();
                if native {
                    prepare(&mut image, false, false).unwrap();
                }
                prepare_upscaler(&mut image, mode).unwrap();
                assert_eq!(*field::<8>(&mut image, RENDERER_SELECTION).unwrap(), [0xb8, 7, 0, 0, 0, 0x90, 0x90, 0x90]);
                let sizing = *field::<14>(&mut image, UPSCALER_SIZING).unwrap();
                assert_eq!(sizing[1], mode.ffx_mode());
                assert_eq!(sizing[12..], [0xeb, 0x0a]);
                assert_eq!(UPSCALER_SIZING + 14 + 0x0a, SCALED_LOAD);
                let disp = i32::from_le_bytes(*field::<4>(&mut image, SCALED_LOAD + 4).unwrap());
                let loaded = (SCALED_LOAD + 8).wrapping_add_signed(disp);
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, loaded).unwrap()), mode.scale());
                assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap()), mode.scale());
                assert_eq!(*field::<4>(&mut image, UPSCALER_SCALE).unwrap(), (2.0f32 / 3.0).to_le_bytes());
                assert!(prepare_upscaler(&mut image, mode).is_err());
            }
        }
    }

    #[test]
    fn patches_the_native_scene() {
        let Some(path) = std::env::var_os("LEILA_DISPLAY_PROFILE_TEST_IMAGE") else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let mut image = leila_loader::prepare(&bytes).unwrap();
        let stock = image.bytes.clone();
        prepare_native_scene(&mut image).unwrap();
        assert_eq!(f32::from_le_bytes(*field::<4>(&mut image, TEMPORAL_SCALE).unwrap()), 1.0);
        let changed = stock.iter().zip(&image.bytes).filter(|(a, b)| a != b).count();
        assert!((1..=4).contains(&changed));
        assert!(prepare_native_scene(&mut image).is_err());
    }
}
