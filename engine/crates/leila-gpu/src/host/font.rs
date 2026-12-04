use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Dxgi::Common::*;

pub(super) type Rgb = (u8, u8, u8);

pub(super) const HEAD: &str = "Segoe UI";
pub(super) const MONO: &str = "Consolas";

pub(super) const LOGO: &[u8] = include_bytes!("leila-logo.rgba");
pub(super) const LOGO_SIDE: usize = 256;

pub(super) fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t.clamp(0.0, 1.0)).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

pub(super) mod theme {
    use super::Rgb;
    pub const BG: Rgb = (18, 10, 26);
    pub const BORDER: Rgb = (66, 38, 60);
    pub const DIVIDER: Rgb = (46, 28, 46);
    pub const ROW_HI: Rgb = (48, 24, 44);
    pub const GRAPH_BG: Rgb = (28, 16, 34);
    pub const PINK: Rgb = (255, 79, 154);
    pub const CYAN: Rgb = (255, 122, 92);
    pub const MINT: Rgb = (74, 222, 128);
    pub const AMBER: Rgb = (255, 179, 71);
    pub const CORAL: Rgb = (255, 93, 115);
    pub const TEXT: Rgb = (246, 238, 242);
    pub const LABEL: Rgb = (214, 198, 208);
    pub const MUTED: Rgb = (158, 138, 152);
    pub const SHADOW: Rgb = (6, 3, 8);
    pub const GLOW: Rgb = (255, 140, 190);
    pub const CHIP: Rgb = (34, 18, 40);
    pub const CHIP_EDGE: Rgb = (92, 48, 82);
    pub const CARD: Rgb = (26, 14, 34);
}

pub(super) fn scale_for(height: u32, over: Option<u32>) -> u32 {
    over.filter(|&pct| pct >= 50).map_or_else(|| (height * 117 / 1080).clamp(95, 275), |pct| pct.min(400))
}

pub(super) fn ui_scale(height: u32) -> u32 {
    static OVER: OnceLock<Option<u32>> = OnceLock::new();
    scale_for(height, *OVER.get_or_init(|| std::env::var("LEILA_UI_PCT").ok().and_then(|v| v.trim().parse().ok())))
}

pub(super) const fn s(base: u32, pct: u32) -> u32 {
    (base * pct + 50) / 100
}

pub(super) const fn text_px(base: u32, pct: u32) -> u32 {
    let px = s(base, pct);
    if px < SMALLEST { SMALLEST } else { px }
}

pub(super) const fn layout_scale(pct: u32) -> u32 {
    if pct < LEAST_LAYOUT { LEAST_LAYOUT } else { pct }
}

const LEAST_LAYOUT: u32 = 73;

pub(super) const fn border(pct: u32) -> u32 {
    if pct < 200 { 1 } else { pct / 100 }
}

pub(super) const fn shadow(pct: u32) -> i32 {
    if pct < 220 { 1 } else { (pct / 110) as i32 }
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(hdc: *mut c_void, info: *const BitmapInfo, usage: u32, bits: *mut *mut c_void, section: *mut c_void, offset: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const FW_NORMAL: i32 = 400;
const FW_BOLD: i32 = 700;
const SMALLEST: u32 = 8;

fn colorref((r, g, b): Rgb) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Face {
    pub(super) name: &'static str,
    pub(super) px: u32,
    pub(super) bold: bool,
}

impl Face {
    pub(super) const fn mono(px: u32, bold: bool) -> Face {
        Face { name: MONO, px, bold }
    }

    pub(super) const fn head(px: u32) -> Face {
        Face { name: HEAD, px, bold: true }
    }
}

pub(super) struct Canvas {
    hdc: *mut c_void,
    bitmap: *mut c_void,
    old_bitmap: *mut c_void,
    bits: *mut u8,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32) -> Option<Canvas> {
        if width == 0 || height == 0 {
            return None;
        }
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: width as i32,
                    height: -(height as i32),
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_pels_per_meter: 0,
                    y_pels_per_meter: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(hdc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old_bitmap = SelectObject(hdc, bitmap);
            SetBkMode(hdc, TRANSPARENT);
            Some(Canvas { hdc, bitmap, old_bitmap, bits: bits.cast::<u8>(), width, height })
        }
    }

    fn pixels(&self) -> &[u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    pub(super) fn clear(&mut self, (r, g, b): Rgb) {
        let px = [b, g, r, 0xFF];
        for chunk in self.pixels_mut().chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }

    pub(super) fn fill_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, (r, g, b): Rgb) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.width as usize;
        let px = [b, g, r, 0xFF];
        let buf = self.pixels_mut();
        for y in y0..y1 {
            let row = y as usize * w * 4;
            for chunk in buf[row + x0 as usize * 4..row + x1 as usize * 4].chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
    }

    pub(super) fn stroke_border(&mut self, thickness: u32, height: u32, col: Rgb) {
        let t = thickness.max(1);
        let (w, h) = (self.width, height.min(self.height));
        self.fill_rect(0, 0, w, t, col);
        self.fill_rect(0, h.saturating_sub(t), w, h, col);
        self.fill_rect(0, 0, t, h, col);
        self.fill_rect(w.saturating_sub(t), 0, w, h, col);
    }

    pub(super) fn blend(&mut self, x: u32, y: u32, (r, g, b): Rgb, a: f32) {
        if x >= self.width || y >= self.height || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let at = (y as usize * self.width as usize + x as usize) * 4;
        let px = &mut self.pixels_mut()[at..at + 4];
        for (i, c) in [b, g, r].into_iter().enumerate() {
            px[i] = (f32::from(px[i]) + (f32::from(c) - f32::from(px[i])) * a).round() as u8;
        }
    }

    fn coverage(x: u32, y: u32, (x0, y0, x1, y1): (u32, u32, u32, u32), r: f32) -> f32 {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let (l, t, rr, b) = (x0 as f32 + r, y0 as f32 + r, x1 as f32 - r, y1 as f32 - r);
        let cx = if px < l { l } else if px > rr { rr } else { return 1.0 };
        let cy = if py < t { t } else if py > b { b } else { return 1.0 };
        let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
        (r - d + 0.5).clamp(0.0, 1.0)
    }

    pub(super) fn round_gradient(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, radius: u32, left: Rgb, right: Rgb, alpha: f32) {
        let (x1, y1) = (x1.min(self.width), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let r = (radius.min((x1 - x0) / 2).min((y1 - y0) / 2)) as f32;
        let span = (x1 - x0).saturating_sub(1).max(1) as f32;
        for y in y0..y1 {
            for x in x0..x1 {
                let cover = Self::coverage(x, y, (x0, y0, x1, y1), r);
                if cover > 0.0 {
                    self.blend(x, y, mix(left, right, (x - x0) as f32 / span), cover * alpha);
                }
            }
        }
    }

    pub(super) fn round_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, radius: u32, col: Rgb) {
        self.round_gradient(x0, y0, x1, y1, radius, col, col, 1.0);
    }

    pub(super) fn round_outline(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, radius: u32, line: u32, col: Rgb, fill: Rgb) {
        self.round_rect(x0, y0, x1, y1, radius, col);
        let t = line.max(1);
        if x1 > x0 + 2 * t && y1 > y0 + 2 * t {
            self.round_rect(x0 + t, y0 + t, x1 - t, y1 - t, radius.saturating_sub(t), fill);
        }
    }

    pub(super) fn arrow(&mut self, x: u32, y: u32, size: u32, right: bool, col: Rgb) {
        let h = size.max(3) as f32;
        let w = h * 0.6;
        for dy in 0..size.max(3) {
            let fy = dy as f32 + 0.5;
            let reach = w * (1.0 - (fy - h / 2.0).abs() / (h / 2.0));
            for dx in 0..(w.ceil() as u32 + 1) {
                let fx = dx as f32 + 0.5;
                let cover = (reach - fx + 0.5).clamp(0.0, 1.0);
                let px = if right { x + dx } else { (x + w.ceil() as u32).saturating_sub(dx) };
                self.blend(px, y + dy, col, cover);
            }
        }
    }

    pub(super) fn logo(&mut self, x: u32, y: u32, side: u32) {
        if side == 0 {
            return;
        }
        let n = LOGO_SIDE as f32 / side as f32;
        for dy in 0..side {
            for dx in 0..side {
                let (sx0, sy0) = ((dx as f32 * n) as usize, (dy as f32 * n) as usize);
                let (sx1, sy1) = ((((dx + 1) as f32 * n) as usize).clamp(sx0 + 1, LOGO_SIDE), (((dy + 1) as f32 * n) as usize).clamp(sy0 + 1, LOGO_SIDE));
                let (mut acc, mut alpha, mut count) = ([0f32; 3], 0f32, 0f32);
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let i = (sy * LOGO_SIDE + sx) * 4;
                        let a = f32::from(LOGO[i + 3]) / 255.0;
                        for c in 0..3 {
                            acc[c] += f32::from(LOGO[i + c]) * a;
                        }
                        alpha += a;
                        count += 1.0;
                    }
                }
                if alpha > 0.0 {
                    let col = (acc[0] / alpha, acc[1] / alpha, acc[2] / alpha);
                    self.blend(x + dx, y + dy, (col.0 as u8, col.1 as u8, col.2 as u8), alpha / count);
                }
            }
        }
    }

    pub(super) fn leila_frame(&mut self, width: u32, height: u32, pct: u32) {
        let line = border(pct);
        let rail = s(4, layout_scale(pct)).max(3);
        self.clear(theme::BG);
        self.stroke_border(line, height, theme::BORDER);
        let w = width.min(self.width);
        for x in rail..w.saturating_sub(line) {
            let t = 1.0 - (x - rail) as f32 / w.max(1) as f32;
            self.blend(x, line, theme::GLOW, 0.55 * t);
        }
        let h = height.min(self.height);
        let span = h.saturating_sub(1).max(1) as f32;
        for y in 0..h {
            self.fill_rect(0, y, rail, y + 1, mix(theme::PINK, theme::CYAN, y as f32 / span));
        }
    }

    fn with_face<R>(&mut self, face: Face, drawn: impl FnOnce(*mut c_void) -> R) -> R {
        let name: Vec<u16> = face.name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let font = CreateFontW(
                -(face.px.max(SMALLEST) as i32),
                0,
                0,
                0,
                if face.bold { FW_BOLD } else { FW_NORMAL },
                0,
                0,
                0,
                0,
                0,
                0,
                ANTIALIASED_QUALITY,
                0,
                name.as_ptr(),
            );
            let old = if font.is_null() { std::ptr::null_mut() } else { SelectObject(self.hdc, font) };
            let out = drawn(self.hdc);
            if !font.is_null() {
                SelectObject(self.hdc, old);
                DeleteObject(font);
            }
            out
        }
    }

    pub(super) fn text_width(&mut self, text: &str, face: Face) -> i32 {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return 0;
        }
        self.with_face(face, |hdc| {
            let mut size = GdiSize { cx: 0, cy: 0 };
            unsafe { GetTextExtentPoint32W(hdc, utf16.as_ptr(), utf16.len() as i32, &mut size) };
            size.cx
        })
    }

    pub(super) fn fitted<'a>(&mut self, text: &'a str, face: Face, room: i32) -> &'a str {
        let mut end = text.len();
        while end > 0 && self.text_width(&text[..end], face) > room {
            end = text[..end].char_indices().next_back().map_or(0, |(at, _)| at);
        }
        &text[..end]
    }

    pub(super) fn text(&mut self, x: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32) {
        self.text_from(x, y, text, face, color, shadow, false);
    }

    pub(super) fn text_right(&mut self, right: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32) {
        self.text_from(right, y, text, face, color, shadow, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn text_from(&mut self, x: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32, from_right: bool) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return;
        }
        self.with_face(face, |hdc| {
            let count = utf16.len() as i32;
            unsafe {
                let x = if from_right {
                    let mut size = GdiSize { cx: 0, cy: 0 };
                    GetTextExtentPoint32W(hdc, utf16.as_ptr(), count, &mut size);
                    x - size.cx
                } else {
                    x
                };
                if shadow > 0 {
                    SetTextColor(hdc, colorref(theme::SHADOW));
                    TextOutW(hdc, x + shadow, y + shadow, utf16.as_ptr(), count);
                }
                SetTextColor(hdc, colorref(color));
                TextOutW(hdc, x, y, utf16.as_ptr(), count);
            }
        });
    }

    #[cfg(test)]
    pub(super) fn pixel(&self, x: u32, y: u32) -> Rgb {
        let at = (y as usize * self.width as usize + x as usize) * 4;
        let px = &self.pixels()[at..at + 4];
        (px[2], px[1], px[0])
    }

    pub(super) fn pack(&self, format: DXGI_FORMAT, pitch: usize) -> Option<Vec<u8>> {
        let each = bpp(format)? as usize;
        let (w, h) = (self.width as usize, self.height as usize);
        if pitch < w * each {
            return None;
        }
        let src = self.pixels();
        let mut out = vec![0u8; pitch * h];
        let halves: Vec<u16> = if format == DXGI_FORMAT_R16G16B16A16_FLOAT { (0..=255).map(|c| half(linear(c))).collect() } else { Vec::new() };
        let mut ten = ten_bit(format);
        for y in 0..h {
            let from = &src[y * w * 4..(y + 1) * w * 4];
            let to = &mut out[y * pitch..y * pitch + w * each];
            for (s, d) in from.chunks_exact(4).zip(to.chunks_exact_mut(each)) {
                let (b, g, r) = (s[0], s[1], s[2]);
                match format {
                    DXGI_FORMAT_B8G8R8A8_UNORM => d.copy_from_slice(&[b, g, r, 0xFF]),
                    DXGI_FORMAT_R8G8B8A8_UNORM => d.copy_from_slice(&[r, g, b, 0xFF]),
                    DXGI_FORMAT_R10G10B10A2_UNORM => d.copy_from_slice(&ten([r, g, b]).to_le_bytes()),
                    _ => {
                        for (i, v) in [halves[r as usize], halves[g as usize], halves[b as usize], 0x3C00].into_iter().enumerate() {
                            d[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                }
            }
        }
        Some(out)
    }

    pub(super) fn pack_see(&self, pitch: usize, clear: Rgb) -> Option<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        if pitch < w * 4 {
            return None;
        }
        let src = self.pixels();
        let mut out = vec![0u8; pitch * h];
        for y in 0..h {
            let from = &src[y * w * 4..(y + 1) * w * 4];
            let to = &mut out[y * pitch..y * pitch + w * 4];
            for (s, d) in from.chunks_exact(4).zip(to.chunks_exact_mut(4)) {
                let rgb = (s[2], s[1], s[0]);
                d.copy_from_slice(&[rgb.0, rgb.1, rgb.2, if rgb == clear { 0 } else { 0xFF }]);
            }
        }
        Some(out)
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.hdc);
        }
    }
}

fn ten(c: u8) -> u32 {
    u32::from(c) * 1023 / 255
}

fn ten_bit(format: DXGI_FORMAT) -> impl FnMut([u8; 3]) -> u32 {
    let pq = format == DXGI_FORMAT_R10G10B10A2_UNORM && super::hdr_active();
    let white = if pq { super::paper_white() } else { 0.0 };
    let mut last: Option<([u8; 3], u32)> = None;
    move |rgb| match last {
        Some((seen, word)) if seen == rgb => word,
        _ => {
            let [r, g, b] = rgb;
            let word = if pq { super::hdr::pq_word(rgb, white) } else { ten(r) | ten(g) << 10 | ten(b) << 20 | 3 << 30 };
            last = Some((rgb, word));
            word
        }
    }
}

fn linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn half(v: f32) -> u16 {
    let v = v.clamp(0.0, 1.0);
    if v < 6.1e-5 {
        return (v / 5.96e-8).round() as u16;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = (bits >> 13) & 0x3FF;
    ((exp as u32) << 10 | mant) as u16
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn encode(format: DXGI_FORMAT, rgb: [u8; 3]) -> Option<Vec<u8>> {
    let [r, g, b] = rgb;
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => vec![r, g, b, 0xFF],
        DXGI_FORMAT_B8G8R8A8_UNORM => vec![b, g, r, 0xFF],
        DXGI_FORMAT_R10G10B10A2_UNORM => ten_bit(format)([r, g, b]).to_le_bytes().to_vec(),
        DXGI_FORMAT_R16G16B16A16_FLOAT => [linear(r), linear(g), linear(b), 1.0].iter().flat_map(|&v| half(v).to_le_bytes()).collect(),
        _ => return None,
    })
}

pub(super) fn painter(format: DXGI_FORMAT) -> Option<(usize, impl FnMut([u8; 3], &mut [u8]))> {
    let bytes = bpp(format)? as usize;
    let mut word = ten_bit(format);
    Some((bytes, move |[r, g, b]: [u8; 3], out: &mut [u8]| match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => out.copy_from_slice(&[r, g, b, 0xFF]),
        DXGI_FORMAT_B8G8R8A8_UNORM => out.copy_from_slice(&[b, g, r, 0xFF]),
        DXGI_FORMAT_R10G10B10A2_UNORM => out.copy_from_slice(&word([r, g, b]).to_le_bytes()),
        _ => {
            for (i, v) in [linear(r), linear(g), linear(b), 1.0].into_iter().enumerate() {
                out[2 * i..2 * i + 2].copy_from_slice(&half(v).to_le_bytes());
            }
        }
    }))
}

pub(super) fn bpp(format: DXGI_FORMAT) -> Option<u32> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

#[rustfmt::skip]
#[allow(unreachable_patterns, clippy::match_overlapping_arm)]
pub(super) const fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'%' => [0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        b'*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        b':' => [0, 0b01100, 0b01100, 0, 0b01100, 0b01100, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b',' => [0, 0, 0, 0, 0b01100, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b' ' => [0; 7],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: [DXGI_FORMAT; 4] =
        [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT];

    #[test]
    fn the_scale_follows_the_height_between_its_limits() {
        assert_eq!(scale_for(720, None), 95);
        assert_eq!(scale_for(1080, None), 117);
        assert_eq!(scale_for(1440, None), 156);
        assert_eq!(scale_for(2160, None), 234);
        assert_eq!(scale_for(4320, None), 275);
        assert_eq!(scale_for(1080, Some(50)), 50);
        assert_eq!(scale_for(1080, Some(49)), 117);
        assert_eq!(scale_for(1080, Some(200)), 200);
        assert_eq!((s(13, 100), s(13, 95), s(13, 275), s(21, 50)), (13, 12, 36, 11));
    }

    #[test]
    fn a_picture_packs_to_the_bytes_of_its_format() {
        let mut c = Canvas::new(3, 2).expect("a canvas");
        for colour in [theme::BG, theme::PINK, theme::TEXT, (0, 0, 0), (255, 255, 255)] {
            c.clear(colour);
            for format in FORMATS {
                let each = bpp(format).unwrap() as usize;
                let pitch = 256;
                let picture = c.pack(format, pitch).expect("packed");
                assert_eq!(picture.len(), pitch * 2);
                let want = encode(format, [colour.0, colour.1, colour.2]).unwrap();
                assert_eq!(want.len(), each);
                for y in 0..2 {
                    for x in 0..3 {
                        assert_eq!(&picture[y * pitch + x * each..][..each], &want[..], "{format:?} {colour:?}");
                    }
                    assert!(picture[y * pitch + 3 * each..(y + 1) * pitch].iter().all(|&b| b == 0));
                }
            }
        }
        assert!(c.pack(DXGI_FORMAT_R8_UNORM, 256).is_none());
        assert!(c.pack(DXGI_FORMAT_R16G16B16A16_FLOAT, 16).is_none(), "a pitch too small for the row");
        assert_eq!(encode(DXGI_FORMAT_R16G16B16A16_FLOAT, [255, 0, 255]).unwrap(), [0, 0x3C, 0, 0, 0, 0x3C, 0, 0x3C]);
    }

    #[test]
    fn text_is_drawn_and_measured() {
        let mut c = Canvas::new(200, 40).expect("a canvas");
        c.clear(theme::BG);
        let face = Face::mono(16, false);
        let w = c.text_width("HELLO 123", face);
        assert!(w > 40 && w < 120, "{w}");
        assert_eq!(c.text_width("MMMMM", face), c.text_width("iiiii", face));
        assert_eq!(c.text_width("MMMMM", Face::mono(16, true)), c.text_width("MMMMM", face));
        assert_eq!(c.text_width("", face), 0);
        assert_eq!(c.fitted("HELLO 123", face, w), "HELLO 123");
        assert_eq!(c.fitted("HELLO 123", face, w - 1), "HELLO 12");
        assert_eq!(c.fitted("HELLO 123", face, 0), "");
        assert_eq!((text_px(13, 100), text_px(13, 50), layout_scale(50), layout_scale(95)), (13, 8, 73, 95));
        c.text(10, 10, "HELLO 123", face, theme::TEXT, 0);
        let lit = |c: &Canvas, x0: u32, x1: u32| (x0..x1).any(|x| (0..40).any(|y| c.pixel(x, y) != theme::BG));
        assert!(lit(&c, 10, 10 + w as u32));
        assert!(!lit(&c, 0, 10) && !lit(&c, 11 + w as u32, 200));
        assert!((0..200).any(|x| (0..40).any(|y| c.pixel(x, y) == theme::TEXT)), "no pixel of the full colour");
        c.clear(theme::BG);
        c.text_right(190, 10, "HELLO 123", face, theme::CYAN, 0);
        assert!(lit(&c, 190 - w as u32, 190));
        assert!(!lit(&c, 0, 189 - w as u32) && !lit(&c, 191, 200));
        let see = c.pack_see(1024, theme::BG).expect("packed");
        let alphas: Vec<u8> = (0..40usize).flat_map(|y| (0..200usize).map(move |x| (x, y))).map(|(x, y)| see[y * 1024 + x * 4 + 3]).collect();
        assert!(alphas.contains(&0) && alphas.contains(&0xFF));
        assert_eq!(&see[..4], &[theme::BG.0, theme::BG.1, theme::BG.2, 0]);
    }

    #[test]
    fn the_dot_letters_are_kept() {
        let unknown = glyph(b'#');
        for c in (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./%-><*:_=()+,!? ") {
            assert_ne!(glyph(c), unknown, "{}", c as char);
        }
    }
}
