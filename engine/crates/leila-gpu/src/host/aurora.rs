use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::font::glyph;
use super::{Host, HostList, transition};
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Line {
    Item { text: String, detail: String, state: Option<bool>, picked: bool },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct View {
    pub name: String,
    pub title: String,
    pub cap: String,
    pub lines: Vec<Line>,
    pub note: String,
    pub keys: Vec<(String, String)>,
    pub subtitle: String,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Glyph {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub advance: f32,
}

#[derive(Debug, Clone)]
pub struct Font {
    pub(super) atlas: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub(super) ratio: f32,
    pub(super) base: f32,
    pub(super) cap_top: f32,
    pub(super) glyphs: Vec<Option<Glyph>>,
    pub(super) kerning: std::collections::HashMap<(u8, u8), f32>,
    pub name: String,
}

impl Font {
    pub fn parse(atlas: Vec<u8>, width: usize, height: usize, layout: &str) -> Option<Font> {
        fn fields(line: &str) -> std::collections::HashMap<&str, &str> {
            let mut out = std::collections::HashMap::new();
            for word in line.split_whitespace() {
                if let Some((k, v)) = word.split_once('=') {
                    out.insert(k, v.trim_matches('"'));
                }
            }
            out
        }
        fn num(f: &std::collections::HashMap<&str, &str>, k: &str) -> Option<f32> {
            f.get(k)?.split(',').next()?.parse().ok()
        }
        if atlas.len() < width * height || width == 0 || height == 0 {
            return None;
        }
        let mut glyphs = vec![None; 128];
        let mut kerning = std::collections::HashMap::new();
        let (mut scale_w, mut base, mut pad_top, mut name) = (0.0, 0.0, 0.0, String::new());
        for line in layout.lines() {
            let f = fields(line);
            match line.split_whitespace().next() {
                Some("info") => {
                    pad_top = num(&f, "padding").unwrap_or(0.0);
                    name = line.split('"').nth(1).unwrap_or_default().to_owned();
                }
                Some("common") => {
                    scale_w = num(&f, "scaleW")?;
                    base = num(&f, "base")?;
                }
                Some("char") => {
                    let id = num(&f, "id")? as usize;
                    if id < 128 {
                        glyphs[id] = Some(Glyph {
                            x: num(&f, "x")?,
                            y: num(&f, "y")?,
                            width: num(&f, "width")?,
                            height: num(&f, "height")?,
                            x_offset: num(&f, "xoffset")?,
                            y_offset: num(&f, "yoffset")?,
                            advance: num(&f, "xadvance")?,
                        });
                    }
                }
                Some("kerning") => {
                    let (a, b) = (num(&f, "first")? as u32, num(&f, "second")? as u32);
                    if let (Ok(a), Ok(b)) = (u8::try_from(a), u8::try_from(b)) {
                        kerning.insert((a, b), num(&f, "amount")?);
                    }
                }
                _ => {}
            }
        }
        let cap = glyphs[usize::from(b'H')]?;
        (scale_w > 0.0).then(|| Font { ratio: width as f32 / scale_w, base, cap_top: cap.y_offset + pad_top, atlas, width, height, glyphs, kerning, name })
    }

    pub(super) fn cap(&self) -> f32 {
        self.base - self.cap_top
    }
}
fn find_font(bytes: &[u8]) -> Option<Font> {
    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }
    let face = find(bytes, b"info face=")?;
    let end = face + bytes[face..].iter().position(|&b| b == 0)?;
    let layout = std::str::from_utf8(&bytes[face..end]).ok()?;
    let from = face.saturating_sub(4 << 20);
    let dds = from + bytes[from..face].windows(4).rposition(|w| w == b"DDS ")?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize);
    let (height, width) = (u32_at(dds + 12)?, u32_at(dds + 16)?);
    if u32_at(dds + 4)? != 124 || u32_at(dds + 84)? != 0 || u32_at(dds + 88)? != 8 {
        return None;
    }
    let data = dds + 128;
    let atlas = bytes.get(data..data + width * height)?.to_vec();
    (data + width * height <= face).then_some(())?;
    Font::parse(atlas, width, height, layout)
}
type Rgb = [u8; 3];

const fn hex(c: u32) -> Rgb {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

const BG_TOP: Rgb = hex(0x10_15_26);
const BG_BOTTOM: Rgb = hex(0x0A_0D_18);
const BORDER: Rgb = hex(0x2B_33_55);
const RULE: Rgb = hex(0x22_29_44);
const PICKED: Rgb = hex(0x22_2E_58);
const TEXT: Rgb = hex(0xE8_EC_F8);
const SOFT: Rgb = hex(0xB4_BB_D2);
const DIM: Rgb = hex(0x6E_77_96);
const TEAL: Rgb = hex(0x2E_F2_C4);
const BLUE: Rgb = hex(0x4A_A8_FF);
const VIOLET: Rgb = hex(0xA6_6B_FF);
const ON: Rgb = hex(0x1B_8A_5E);
const OFF: Rgb = hex(0x34_3A_55);
const AMBER: Rgb = hex(0xFF_C8_5C);
const CAP: Rgb = hex(0x25_2C_4A);
const CAP_EDGE: Rgb = hex(0x3B_45_70);

fn aurora(t: f32) -> Rgb {
    let (a, b, t) = if t < 0.5 { (TEAL, BLUE, t * 2.0) } else { (BLUE, VIOLET, t * 2.0 - 1.0) };
    mix(a, b, t)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8)
}

const WIDTH: usize = 372;
const MOST: usize = 440;
const PAD: usize = 14;
const CELL: usize = 6;

#[rustfmt::skip]
fn dots(c: u8) -> [u8; 7] {
    match c {
        1 => [0b00100, 0b01110, 0b10101, 0b00100, 0b00100, 0b00100, 0b00100],
        2 => [0b00100, 0b00100, 0b00100, 0b00100, 0b10101, 0b01110, 0b00100],
        3 => [0, 0b00100, 0b01000, 0b11111, 0b01000, 0b00100, 0],
        4 => [0, 0b00100, 0b00010, 0b11111, 0b00010, 0b00100, 0],
        5 => [0, 0b00100, 0b01110, 0b11111, 0b01110, 0b00100, 0],
        b'\'' => [0b00100, 0b00100, 0, 0, 0, 0, 0],
        b'%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        b'#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b01010, 0b11111, 0b01010],
        b'$' => [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100],
        _ => glyph(c.to_ascii_uppercase()),
    }
}

const BODY: f32 = 7.0;
const TITLE: f32 = 14.0;
const EDGE_SLOPE: f32 = 16.0 / 255.0;

struct Canvas {
    width: usize,
    height: usize,
    scale: usize,
    px: Vec<Rgb>,
    font: Option<&'static Font>,
    pen: Option<Pen>,
}

impl Canvas {
    fn new(width: usize, height: usize, scale: usize, font: Option<&'static Font>, segoe: bool) -> Canvas {
        let (width, height) = (width * scale, height * scale);
        let pen = if font.is_none() && segoe { Pen::new(width, ((TITLE / SEGOE_CAP * 1.5) as usize + 4) * scale) } else { None };
        Canvas { width, height, scale, px: vec![BG_BOTTOM; width * height], font, pen }
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        for yy in y..(y + h).min(self.height) {
            let row = yy * self.width;
            for xx in x..(x + w).min(self.width) {
                self.px[row + xx] = c;
            }
        }
    }

    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        let s = self.scale;
        self.fill(x * s, y * s, w * s, h * s, c);
    }

    fn dot(&mut self, x: usize, y: usize, c: Rgb) {
        self.rect(x, y, 1, 1, c);
    }

    fn blend(&mut self, x: usize, y: usize, c: Rgb, a: f32) {
        if x < self.width && y < self.height {
            let at = y * self.width + x;
            self.px[at] = mix(self.px[at], c, a);
        }
    }

    fn rounded(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        if w < 3 || h < 3 {
            return self.rect(x, y, w, h, c);
        }
        self.rect(x + 1, y, w - 2, h, c);
        self.rect(x, y + 1, 1, h - 2, c);
        self.rect(x + w - 1, y + 1, 1, h - 2, c);
    }

    fn framed(&mut self, x: usize, y: usize, w: usize, h: usize, fill: Rgb, edge: Rgb) {
        self.rounded(x, y, w, h, edge);
        self.rounded(x + 1, y + 1, w - 2, h - 2, fill);
    }

    fn glyph(&self, c: u8) -> Option<(&'static Font, Glyph)> {
        let font = self.font?;
        (c >= 32).then_some(())?;
        Some((font, (*font.glyphs.get(usize::from(c))?)?))
    }

    fn measure(&self, s: &str, size: f32) -> usize {
        if self.font.is_none() && self.pen.is_some() {
            return self.measure_segoe(s, size);
        }
        let mut w = 0.0;
        let mut last = None;
        for &c in s.as_bytes() {
            w += match self.glyph(c) {
                Some((font, g)) => {
                    let k = size / font.cap();
                    let kern = last.and_then(|l| font.kerning.get(&(l, c))).copied().unwrap_or(0.0);
                    last = Some(c);
                    (g.advance + kern) * k
                }
                None => {
                    last = None;
                    size / 7.0 * CELL as f32
                }
            };
        }
        w.ceil() as usize
    }

    fn text(&mut self, x: usize, y: usize, s: &str, size: f32, colour: impl Fn(usize) -> Rgb) -> usize {
        if self.font.is_none() && self.pen.is_some() {
            return self.text_segoe(x, y, s, size, &colour);
        }
        let scale = self.scale as f32;
        let mut pen = x as f32 * scale;
        let top = y as f32 * scale;
        let mut last = None;
        for &c in s.as_bytes() {
            match self.glyph(c) {
                Some((font, g)) => {
                    let k = size * scale / font.cap();
                    if let Some(kern) = last.and_then(|l| font.kerning.get(&(l, c))) {
                        pen += kern * k;
                    }
                    self.draw_glyph(font, g, pen, top - font.cap_top * k, k, &colour);
                    pen += g.advance * k;
                    last = Some(c);
                }
                None => {
                    pen += self.dots_at(pen, top, c, size, &colour);
                    last = None;
                }
            }
        }
        (pen / scale).ceil() as usize
    }

    fn draw_glyph(&mut self, font: &Font, g: Glyph, pen: f32, top: f32, k: f32, colour: &impl Fn(usize) -> Rgb) {
        let (left, gtop) = (pen + g.x_offset * k, top + g.y_offset * k);
        let x0 = left.floor().max(0.0) as usize;
        let y0 = gtop.floor().max(0.0) as usize;
        let x1 = ((left + g.width * k).ceil().max(0.0) as usize).min(self.width);
        let y1 = ((gtop + g.height * k).ceil().max(0.0) as usize).min(self.height);
        let texel = k / font.ratio;
        for y in y0..y1 {
            let v = ((y as f32 + 0.5 - gtop) / k + g.y) * font.ratio - 0.5;
            for x in x0..x1 {
                let u = ((x as f32 + 0.5 - left) / k + g.x) * font.ratio - 0.5;
                let d = sample(font, u, v);
                let a = ((0.5 - d) / EDGE_SLOPE * texel + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    let c = colour(x / self.scale);
                    self.blend(x, y, c, a);
                }
            }
        }
    }

    fn write(&mut self, x: usize, y: usize, s: &str, c: Rgb) -> usize {
        self.text(x, y, s, BODY, |_| c)
    }

    fn write_right(&mut self, right: usize, y: usize, s: &str, c: Rgb) {
        let w = self.measure(s, BODY);
        self.write(right.saturating_sub(w), y, s, c);
    }
}

fn sample(font: &Font, u: f32, v: f32) -> f32 {
    let at = |x: isize, y: isize| -> f32 {
        let x = x.clamp(0, font.width as isize - 1) as usize;
        let y = y.clamp(0, font.height as isize - 1) as usize;
        f32::from(font.atlas[y * font.width + x]) / 255.0
    };
    let (fx, fy) = (u.floor(), v.floor());
    let (tx, ty) = (u - fx, v - fy);
    let (x, y) = (fx as isize, fy as isize);
    let top = at(x, y) + (at(x + 1, y) - at(x, y)) * tx;
    let bottom = at(x, y + 1) + (at(x + 1, y + 1) - at(x, y + 1)) * tx;
    top + (bottom - top) * ty
}

fn key_cap(cv: &mut Canvas, x: usize, y: usize, key: &str, what: &str) -> usize {
    let w = cv.measure(key, BODY) + 8;
    cv.framed(x, y, w, 13, CAP, CAP_EDGE);
    cv.write(x + 4, y + 3, key, TEXT);
    let after = cv.write(x + w + 4, y + 3, what, DIM);
    after + 7
}

fn paint(view: &View, scale: usize, font: Option<&'static Font>, segoe: bool) -> Canvas {
    let mut cv = Canvas::new(WIDTH, MOST, scale, font, segoe);
    for y in 0..MOST {
        let row = mix(BG_TOP, BG_BOTTOM, y as f32 / MOST as f32);
        cv.rect(0, y, WIDTH, 1, row);
    }
    for x in 0..WIDTH {
        let c = aurora(x as f32 / (WIDTH - 1) as f32);
        cv.rect(x, 0, 1, 3, c);
        cv.dot(x, 3, mix(c, BG_TOP, 0.6));
    }
    let title_y = 14;
    let name_w = cv.measure(&view.name, TITLE).max(1);
    let end = cv.text(PAD, title_y, &view.name, TITLE, |x| aurora(x.saturating_sub(PAD) as f32 / name_w as f32));
    cv.text(end + 5, title_y, &view.title, TITLE, |_| TEXT);
    let cap_w = cv.measure(&view.cap, BODY) + 8;
    cv.framed(WIDTH - PAD - cap_w, title_y + 1, cap_w, 13, CAP, CAP_EDGE);
    cv.write(WIDTH - PAD - cap_w + 4, title_y + 4, &view.cap, TEXT);
    let mut y = title_y + 21;
    if !view.subtitle.is_empty() {
        cv.write(PAD, y, "\u{5}", TEAL);
        cv.write(PAD + 9, y, &view.subtitle, DIM);
        y += 11;
    }
    y += 5;
    cv.rect(PAD, y, WIDTH - 2 * PAD, 1, RULE);
    y += 8;

    let footer = 8 + 14 + 16 * 2 + 8;
    for line in &view.lines {
        if y + 20 > MOST - footer {
            break;
        }
        match line {
            Line::Item { text, detail, state, picked } => {
                let h = 15;
                if *picked {
                    cv.rounded(PAD, y, WIDTH - 2 * PAD, h, PICKED);
                    cv.rect(PAD, y + 2, 2, h - 4, TEAL);
                    cv.write(PAD + 6, y + 4, "\u{4}", TEAL);
                }
                cv.write(PAD + 15, y + 4, text, if *picked { TEXT } else { SOFT });
                let mut right = WIDTH - PAD - 6;
                if let Some(on) = state {
                    let (label, fill, ink) = if *on { ("On", ON, TEXT) } else { ("Off", OFF, DIM) };
                    let w = 27;
                    cv.rounded(right + 6 - w - 2, y + 2, w, h - 4, fill);
                    let lw = cv.measure(label, BODY);
                    cv.write(right + 6 - w - 2 + (w.saturating_sub(lw)) / 2, y + 4, label, ink);
                    right -= w + 6;
                }
                if !detail.is_empty() {
                    cv.write_right(right, y + 4, detail, if *picked { SOFT } else { DIM });
                }
                y += h + 2;
            }
        }
    }

    y += 6;
    cv.rect(PAD, y, WIDTH - 2 * PAD, 1, RULE);
    y += 8;
    if !view.note.is_empty() {
        cv.write(PAD, y, "\u{5}", AMBER);
        cv.write(PAD + 9, y, &view.note, AMBER);
    }
    y += 14;
    let mut x = PAD;
    for (key, what) in &view.keys {
        let w = cv.measure(key, BODY) + 8 + 4 + cv.measure(what, BODY) + 7;
        if x + w > WIDTH - PAD {
            x = PAD;
            y += 16;
        }
        x = key_cap(&mut cv, x, y, key, what);
    }
    y += 16 + 6;
    let height = y.min(MOST);
    cv.height = height * scale;
    cv.px.truncate(cv.width * cv.height);
    for x in 1..WIDTH - 1 {
        cv.dot(x, height - 1, BORDER);
    }
    for yy in 4..height - 1 {
        cv.dot(0, yy, BORDER);
        cv.dot(WIDTH - 1, yy, BORDER);
    }
    cv
}
const SEGOE_CAP: f32 = 0.70;

fn runs(s: &str) -> Vec<(bool, &str)> {
    let mut out: Vec<(bool, &str)> = Vec::new();
    let mut from = 0;
    for (i, c) in s.char_indices() {
        let sign = c < ' ';
        let before = s[from..i].chars().next().map(|f| f < ' ');
        if before.is_some_and(|b| b != sign) {
            out.push((!sign, &s[from..i]));
            from = i;
        }
    }
    if let Some(f) = s[from..].chars().next() {
        out.push((f < ' ', &s[from..]));
    }
    out
}

impl Canvas {
    fn dots_at(&mut self, pen: f32, top: f32, c: u8, size: f32, colour: &impl Fn(usize) -> Rgb) -> f32 {
        let scale = self.scale as f32;
        let d = size * scale / 7.0;
        for (dy, row) in dots(c).iter().enumerate() {
            for dx in 0..5 {
                if row >> (4 - dx) & 1 != 0 {
                    let (x0, y0) = (pen + dx as f32 * d, top + dy as f32 * d);
                    let colour = colour((x0 / scale) as usize);
                    self.fill(x0.round() as usize, y0.round() as usize, ((x0 + d).round() - x0.round()) as usize, ((y0 + d).round() - y0.round()) as usize, colour);
                }
            }
        }
        CELL as f32 * d
    }

    fn measure_segoe(&self, s: &str, size: f32) -> usize {
        let Some(pen) = &self.pen else { return 0 };
        let em = (size * self.scale as f32 / SEGOE_CAP).round() as i32;
        let mut w = 0.0;
        for (sign, run) in runs(s) {
            w += if sign { run.chars().count() as f32 * CELL as f32 * size / 7.0 * self.scale as f32 } else { pen.render(run, em, false).0 as f32 };
        }
        (w / self.scale as f32).ceil() as usize
    }

    fn text_segoe(&mut self, x: usize, y: usize, s: &str, size: f32, colour: &impl Fn(usize) -> Rgb) -> usize {
        let scale = self.scale as f32;
        let (mut pen, top) = (x as f32 * scale, y as f32 * scale);
        let em = (size * scale / SEGOE_CAP).round() as i32;
        for (sign, run) in runs(s) {
            if sign {
                for c in run.bytes() {
                    pen += self.dots_at(pen, top, c, size, colour);
                }
            } else {
                pen += self.segoe_run(pen, top, run, em, colour);
            }
        }
        (pen / scale).ceil() as usize
    }

    fn segoe_run(&mut self, pen: f32, top: f32, run: &str, em: i32, colour: &impl Fn(usize) -> Rgb) -> f32 {
        let Some(bitmap) = self.pen.take() else { return 0.0 };
        let (width, ascent) = bitmap.render(run, em, true);
        let y0 = (top - (ascent as f32 - SEGOE_CAP * em as f32)).round() as i32;
        let x0 = pen.round() as i32;
        let rows = ((em as f32 * 1.5) as i32).min(bitmap.h as i32);
        for py in 0..rows {
            for px in 0..(width + 2).min(bitmap.w as i32) {
                let cover = bitmap.cover(px as u32, py as u32);
                let (sx, sy) = (x0 + px, y0 + py);
                if cover > 0.0 && sx >= 0 && sy >= 0 {
                    let c = colour(sx as usize / self.scale);
                    self.blend(sx as usize, sy as usize, c, cover);
                }
            }
        }
        self.pen = Some(bitmap);
        width as f32
    }
}

struct Pen {
    dc: windows::Win32::Graphics::Gdi::HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    bits: *mut u8,
    w: u32,
    h: u32,
}

impl Pen {
    fn new(w: usize, h: usize) -> Option<Pen> {
        use windows::Win32::Graphics::Gdi::*;
        let (w, h) = (w as u32, h as u32);
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
            Some(Pen { dc, bitmap, bits: bits.cast(), w, h })
        }
    }

    fn render(&self, text: &str, em: i32, draw: bool) -> (i32, i32) {
        use windows::Win32::Graphics::Gdi::*;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let face: Vec<u16> = "Segoe UI".encode_utf16().chain(Some(0)).collect();
        unsafe {
            let font = CreateFontW(
                -em,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                windows::core::PCWSTR(face.as_ptr()),
            );
            let old = SelectObject(self.dc, font.into());
            let mut extent = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut extent);
            let mut metrics = TEXTMETRICW::default();
            let _ = GetTextMetricsW(self.dc, &mut metrics);
            if draw {
                let cols = ((extent.cx + 4).max(0) as u32).min(self.w) as usize;
                for row in 0..((metrics.tmHeight + 2).max(0) as u32).min(self.h) {
                    std::ptr::write_bytes(self.bits.add(row as usize * self.w as usize * 4), 0, cols * 4);
                }
                let _ = TextOutW(self.dc, 0, 0, &wide);
                let _ = GdiFlush();
            }
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
            (extent.cx, metrics.tmAscent)
        }
    }

    fn cover(&self, x: u32, y: u32) -> f32 {
        if x >= self.w || y >= self.h {
            return 0.0;
        }
        f32::from(unsafe { *self.bits.add((y as usize * self.w as usize + x as usize) * 4 + 1) }) / 255.0
    }
}

impl Drop for Pen {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(self.bitmap.into());
            let _ = windows::Win32::Graphics::Gdi::DeleteDC(self.dc);
        }
    }
}

static FONT: std::sync::OnceLock<Font> = std::sync::OnceLock::new();

pub(super) fn font() -> Option<&'static Font> {
    FONT.get()
}

fn read<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    let mut done = 0;
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as _, out.as_mut_ptr().cast(), N, &mut done) };
    (ok != 0 && done == N).then_some(out)
}

pub fn install_font(base: usize) {
    let section = (|| {
        let pe = base + u32::from_le_bytes(read(base + 0x3C)?) as usize;
        let sections = u16::from_le_bytes(read(pe + 6)?) as usize;
        let first = pe + 24 + u16::from_le_bytes(read(pe + 20)?) as usize;
        (0..sections).find_map(|i| {
            let at = first + 40 * i;
            (read::<8>(at)? == *b".rdata\0\0").then_some(())?;
            Some((base + u32::from_le_bytes(read(at + 12)?) as usize, u32::from_le_bytes(read(at + 8)?) as usize))
        })
    })();
    let Some((at, size)) = section else {
        tracing::info!("leila menu: no read-only data in the image; the menu is written in Segoe UI");
        return;
    };
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, size) };
    match find_font(bytes) {
        Some(font) => {
            tracing::info!(font = %font.name, atlas = format_args!("{}x{}", font.width, font.height), "leila menu: the title's font");
            let _ = FONT.set(font);
        }
        None => tracing::info!("leila menu: no font found in the title; the menu is written in Segoe UI"),
    }
}
fn encoder(format: DXGI_FORMAT) -> Option<(usize, fn(Rgb, &mut [u8]))> {
    fn rgba8(c: Rgb, out: &mut [u8]) {
        out.copy_from_slice(&[c[0], c[1], c[2], 0xFF]);
    }
    fn bgra8(c: Rgb, out: &mut [u8]) {
        out.copy_from_slice(&[c[2], c[1], c[0], 0xFF]);
    }
    fn rgb10a2(c: Rgb, out: &mut [u8]) {
        let ten = |v: u8| (u32::from(v) * 1023 + 127) / 255;
        out.copy_from_slice(&(ten(c[0]) | ten(c[1]) << 10 | ten(c[2]) << 20 | 3 << 30).to_le_bytes());
    }
    fn half(c: Rgb, out: &mut [u8]) {
        for (i, &v) in c.iter().enumerate() {
            out[2 * i..2 * i + 2].copy_from_slice(&to_half(srgb_to_linear(v)).to_le_bytes());
        }
        out[6..8].copy_from_slice(&to_half(1.0).to_le_bytes());
    }
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => (4, rgba8),
        DXGI_FORMAT_B8G8R8A8_UNORM => (4, bgra8),
        DXGI_FORMAT_R10G10B10A2_UNORM => (4, rgb10a2),
        DXGI_FORMAT_R16G16B16A16_FLOAT => (8, half),
        _ => return None,
    })
}

fn srgb_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn to_half(v: f32) -> u16 {
    if v < 6.2e-5 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = (bits >> 13) & 0x3FF;
    ((exp as u32) << 10 | mant) as u16
}
const UPLOADS: usize = 4;

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    used: bool,
    height: u32,
}

unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (bytes_per, _) = encoder(format)?;
        let pitch = (WIDTH as u32 * scale * bytes_per as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(MOST as u32 * scale);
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
        Some(Buffers { format, scale, pitch, uploads, card: card?, turn: 0, fresh: false, used: false, height: 0 })
    }

    fn write(&mut self, cv: &Canvas) {
        let Some((bytes_per, encode)) = encoder(self.format) else { return };
        let pitch = self.pitch as usize;
        let mut row = vec![0u8; cv.width * bytes_per];
        self.turn = (self.turn + 1) % UPLOADS;
        let to = self.uploads[self.turn].1;
        for y in 0..cv.height {
            for x in 0..cv.width {
                let at = x * bytes_per;
                encode(cv.px[y * cv.width + x], &mut row[at..at + bytes_per]);
            }
            unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), to.add(y * pitch), row.len()) };
        }
        self.height = cv.height as u32;
        self.fresh = true;
    }
}
#[cfg(test)]
pub(super) fn paint_for_test(view: &View) -> (usize, usize) {
    let cv = paint(view, 1, None, false);
    (cv.width, cv.height)
}

pub(super) struct Painter {
    buffers: Option<Buffers>,
    failed: bool,
    painted: Option<View>,
    painted_at: Option<Instant>,
}

impl Painter {
    pub(super) fn new() -> Painter {
        Painter { buffers: None, failed: false, painted: None, painted_at: None }
    }

    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT, view: View) {
        if self.failed {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = (height / 720).clamp(1, (width / WIDTH as u32).max(1)).min((height / MOST as u32).max(1));
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
            self.painted = None;
        }
        let Some(buffers) = &mut self.buffers else { return };
        let due = self.painted_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(33));
        if self.painted.as_ref() != Some(&view) && (due || self.painted.is_none()) {
            buffers.write(&paint(&view, scale as usize, font(), true));
            self.painted = Some(view);
            self.painted_at = Some(Instant::now());
        }
        let w = (WIDTH as u32 * scale).min(width);
        let h = buffers.height.min(height);
        if h == 0 {
            return;
        }
        let x = (24 * scale).min(width - w);
        let y = (height - h) / 2;
        let list = &list.list;
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: WIDTH as u32 * scale,
                            Height: MOST as u32 * scale,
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
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> View {
        View {
            name: "Leila".to_owned(),
            title: "Player".to_owned(),
            cap: "F2/F4".to_owned(),
            subtitle: "Leila / Player".to_owned(),
            lines: vec![
                Line::Item { text: "Heal and armour".to_owned(), detail: String::new(), state: None, picked: false },
                Line::Item { text: "Wanted level".to_owned(), detail: "\u{3} 2 \u{4}".to_owned(), state: None, picked: true },
                Line::Item { text: "Never wanted".to_owned(), detail: String::new(), state: Some(true), picked: false },
                Line::Item { text: "Time".to_owned(), detail: "12:00".to_owned(), state: None, picked: false },
            ],
            note: "Wanted level 2".to_owned(),
            keys: vec![("\u{1}\u{2}".to_owned(), "Pick".to_owned()), ("Enter".to_owned(), "Do it".to_owned()), ("Esc".to_owned(), "Back".to_owned())],
        }
    }

    fn boxes() -> &'static Font {
        static BOXES: std::sync::OnceLock<Font> = std::sync::OnceLock::new();
        BOXES.get_or_init(|| {
            let mut layout = String::from("info face=\"Boxes\" size=10 padding=0,0,0,0\ncommon lineHeight=12 base=10 scaleW=16 scaleH=16\n");
            for c in 32..127 {
                layout += &format!("char id={c} x=4 y=4 width=8 height=8 xoffset=0 yoffset=2 xadvance=9\n");
            }
            let atlas = (0..256).map(|i| if (4..12).contains(&(i % 16)) && (4..12).contains(&(i / 16)) { 0 } else { 255 }).collect();
            Font::parse(atlas, 16, 16, &layout).expect("a font")
        })
    }

    #[test]
    fn the_panel_is_painted_within_its_bounds_in_each_font() {
        for (scale, font, segoe) in [(1, None, false), (2, None, false), (2, Some(boxes()), false), (1, None, true), (2, None, true)] {
            let cv = paint(&sample_view(), scale, font, segoe);
            assert_eq!(cv.width, WIDTH * scale);
            assert!(cv.height > 100 * scale && cv.height <= MOST * scale, "height {}", cv.height);
            assert_eq!(cv.px.len(), cv.width * cv.height);
            assert_eq!(cv.px[0], TEAL);
            assert_eq!(cv.px[cv.width - 1], VIOLET);
            assert!(cv.px.contains(&TEXT), "font {} segoe {segoe}", font.is_some());
            assert!(cv.px.contains(&PICKED));
            assert!(cv.px.contains(&ON));
        }
    }

    #[test]
    fn a_font_layout_is_read_and_measured() {
        let f = boxes();
        assert_eq!(f.cap(), 8.0);
        assert_eq!(f.ratio, 1.0);
        assert!(f.glyphs[usize::from(b'a')].is_some());
        let cv = Canvas::new(10, 10, 1, Some(f), false);
        assert_eq!(cv.measure("ab", BODY), (2.0 * 9.0 * BODY / 8.0_f32).ceil() as usize);
        let cv = Canvas::new(10, 10, 1, None, true);
        assert!(cv.measure("Heal and armour", BODY) > cv.measure("Heal", BODY));
    }

    #[test]
    fn the_font_is_found_in_the_titles_bytes() {
        let (w, h) = (16usize, 16usize);
        let mut bytes = vec![0xAAu8; 100];
        let dds = bytes.len();
        let mut header = vec![0u8; 128];
        header[..4].copy_from_slice(b"DDS ");
        header[4..8].copy_from_slice(&124u32.to_le_bytes());
        header[12..16].copy_from_slice(&(h as u32).to_le_bytes());
        header[16..20].copy_from_slice(&(w as u32).to_le_bytes());
        header[88..92].copy_from_slice(&8u32.to_le_bytes());
        bytes.extend(header);
        bytes.extend((0..w * h).map(|i| if (4..12).contains(&(i % w)) && (4..12).contains(&(i / w)) { 0u8 } else { 255 }));
        bytes.extend(b"info face=\"Test Face\" size=10 padding=0,0,0,0\ncommon lineHeight=12 base=10 scaleW=16 scaleH=16\n");
        for c in 32..127 {
            bytes.extend(format!("char id={c} x=4 y=4 width=8 height=8 xoffset=0 yoffset=2 xadvance=9\n").bytes());
        }
        bytes.push(0);
        let font = find_font(&bytes).expect("found");
        assert_eq!((font.name.as_str(), font.width, font.height), ("Test Face", 16, 16));
        assert!(dds > 0);
        assert!(find_font(&bytes[..dds]).is_none());
    }

    #[test]
    fn signs_and_letters_are_told_apart() {
        assert_eq!(runs("Up \u{1}\u{2} Pick"), vec![(false, "Up "), (true, "\u{1}\u{2}"), (false, " Pick")]);
        assert_eq!(runs("Esc"), vec![(false, "Esc")]);
        assert!(runs("").is_empty());
    }

    #[test]
    fn colours_are_encoded_per_format() {
        let (n, f) = encoder(DXGI_FORMAT_B8G8R8A8_UNORM).unwrap();
        let mut out = vec![0; n];
        f([1, 2, 3], &mut out);
        assert_eq!(out, [3, 2, 1, 0xFF]);
        let (n, f) = encoder(DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap();
        let mut out = vec![0; n];
        f([255, 0, 255], &mut out);
        assert_eq!(out, [0, 0x3C, 0, 0, 0, 0x3C, 0, 0x3C]);
        assert_eq!(to_half(0.5), 0x3800);
    }

    #[test]
    #[ignore]
    fn leila_preview() {
        let Some(path) = std::env::var_os("LEILA_LEILA_PREVIEW") else { return };
        let font = std::env::var_os("LEILA_LEILA_FONT_FROM").and_then(|exe| std::fs::read(exe).ok()).and_then(|bytes| find_font(&bytes)).map(|f| &*Box::leak(Box::new(f)));
        assert!(std::env::var_os("LEILA_LEILA_FONT_FROM").is_none() || font.is_some(), "no font in the title");
        let cv = paint(&sample_view(), 2, font, true);
        let mut out = format!("P6\n{} {}\n255\n", cv.width, cv.height).into_bytes();
        for p in &cv.px {
            out.extend_from_slice(p);
        }
        std::fs::write(path, out).unwrap();
    }
}
