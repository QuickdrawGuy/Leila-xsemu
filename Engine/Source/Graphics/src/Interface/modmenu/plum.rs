use super::aurora::{Line, View};
use super::{MUSIC, PLAYER, WORLD};
use crate::overlay::card::{dock_background, mix, shape, straight};
use crate::overlay::painted::canvas::{Align, Canvas, Face};

type Color = [u8; 3];
const TEXT: Color = [251, 242, 248];
const MUTED: Color = [205, 181, 210];
const PINK: Color = [244, 169, 210];
const CORAL: Color = [255, 158, 122];
const INK: Color = [34, 16, 42];
const PAGES: [(&str, char); 5] = [
    ("Player", '\u{e77b}'),
    ("World", '\u{e774}'),
    ("Info", '\u{e946}'),
    ("Music", '\u{e8d6}'),
    ("FPS", '\u{e9d9}'),
];

fn panel(c: &mut Canvas, rect: [f32; 4], radius: f32, colors: [Color; 2], alpha: f32, rim: bool) {
    let [x, y, w, h] = rect.map(|p| p * c.k);
    let r = radius * c.k;
    let bounds = (x, y, x + w, y + h);
    shape(
        c,
        bounds,
        r,
        0.0,
        |u, _| mix(colors[0], colors[1], ((u - x) / w).clamp(0.0, 1.0)),
        |d| (0.5 - d).clamp(0.0, 1.0) * alpha,
    );
    if rim {
        let border = 1.5 * c.k;
        shape(
            c,
            bounds,
            r,
            1.0,
            |_, _| PINK,
            |d| (border - d.abs()).clamp(0.0, 1.0),
        );
    }
}

fn text(c: &mut Canvas, pos: [f32; 3], size: f32, color: Color, align: Align, value: &str) {
    let [x, y, width] = pos.map(|n| n * c.k);
    let size = size * c.k;
    let weight = if size >= 19.0 * c.k && c.face != Face::Icons {
        600
    } else {
        400
    };
    let value = c.fitted(value, size, weight, width);
    c.text(x, y - size * 0.66, size, weight, color, 1.0, align, &value);
}

fn center(c: &mut Canvas, x: f32, y: f32, width: f32, size: f32, value: &str) {
    text(c, [x, y, width], size, TEXT, Align::Middle, value);
}

static OUTPUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) enum Hit {
    Page(usize),
    Row(usize, f32),
    Key(u16),
}

pub(super) fn hit(page: usize) -> Option<Hit> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetCursorPos, GetForegroundWindow,
    };
    let output = OUTPUT.load(std::sync::atomic::Ordering::Relaxed);
    let (w, h) = ((output >> 32) as u32, output as u32);
    if w < 640 || h < 360 {
        return None;
    }
    let mut point = POINT { x: 0, y: 0 };
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if GetCursorPos(&mut point) == 0
            || GetClientRect(hwnd, &mut rect) == 0
            || ScreenToClient(hwnd, &mut point) == 0
        {
            return None;
        }
    }
    if rect.right <= 0 || rect.bottom <= 0 {
        return None;
    }
    let (width, height, k) = geometry(page, w, h);
    let (left, top) = crate::overlay::dock_at(w, h, width, height);
    let x = (point.x as f32 * w as f32 / rect.right as f32 - left as f32) / k;
    let y = (point.y as f32 * h as f32 / rect.bottom as f32 - top as f32) / k;
    locate(page, x, y)
}

fn locate(page: usize, x: f32, y: f32) -> Option<Hit> {
    if !(20.0..620.0).contains(&x) {
        return None;
    }
    if (172.0..285.0).contains(&y) {
        return TABS
            .get(((x - 20.0) / 120.0) as usize)
            .copied()
            .map(Hit::Page);
    }
    let (count, step) = layout(page);
    let end = FIRST + count as f32 * step;
    if (FIRST..end).contains(&y) {
        return Some(Hit::Row(((y - FIRST) / step) as usize, x));
    }
    if (end + 72.0..end + 147.0).contains(&y) {
        if x > 425.0 {
            return Some(Hit::Key(super::VK_ESCAPE));
        }
        if x < 226.0 {
            return Some(Hit::Key(if x < 76.0 {
                super::VK_TAB | super::SHIFTED
            } else {
                super::VK_TAB
            }));
        }
        if page == MUSIC {
            return Some(Hit::Key(super::VK_RETURN));
        }
        return Some(Hit::Key(if x < 273.0 {
            super::VK_UP
        } else {
            super::VK_DOWN
        }));
    }
    None
}

const WIDTH: f32 = 640.0;
const FIRST: f32 = 294.0;
const TABS: [usize; 5] = [PLAYER, WORLD, 3, MUSIC, 4];

fn layout(page: usize) -> (usize, f32) {
    match page {
        WORLD => (9, 59.0),
        MUSIC => (8, 65.0),
        3 => (5, 80.0),
        4 => (2, 90.0),
        0 => (5, 75.0),
        _ => (4, 90.0),
    }
}

fn geometry(page: usize, w: u32, h: u32) -> (u32, u32, f32) {
    let (n, step) = layout(page);
    let k = 0.85 * (w as f32 / 1920.0).min(h as f32 / 1080.0);
    (
        (WIDTH * k).round() as u32,
        ((FIRST + n as f32 * step + 147.0) * k).round() as u32,
        k,
    )
}

fn glyph(c: &mut Canvas, x: f32, y: f32, ch: char, size: f32, color: Color) {
    c.face = Face::Icons;
    text(c, [x, y, 46.0], size, color, Align::Middle, &ch.to_string());
    c.face = Face::Segoe;
}

fn symbol(page: usize, i: usize) -> char {
    match page {
        PLAYER => ['\u{e77b}', '\u{e735}', '\u{e75c}', '\u{ea18}'][i],
        WORLD if i < 6 => '\u{e823}',
        WORLD => '\u{e9ca}',
        MUSIC if i == 0 => '\u{e721}',
        MUSIC => '\u{e8d6}',
        3 => ['\u{e707}', '\u{e823}', '\u{e774}', '\u{e735}', '\u{e9d9}'][i],
        0 => PAGES[i].1,
        _ => '\u{e9d9}',
    }
}

fn row(c: &mut Canvas, v: &View, i: usize, step: f32) {
    let Line::Item {
        text: name,
        detail,
        state,
        picked,
    } = &v.lines[i];
    let y = FIRST + (i as f32 + 0.5) * step;
    let ink = if *picked { INK } else { TEXT };
    if *picked {
        panel(
            c,
            [19.0, y - step * 0.5 + 4.0, 602.0, step - 8.0],
            15.0,
            [PINK, CORAL],
            1.0,
            false,
        );
    } else {
        panel(
            c,
            [33.0, y + step * 0.5 - 1.0, 574.0, 1.0],
            0.5,
            [PINK, CORAL],
            0.22,
            false,
        );
    }
    if v.page == PLAYER && i == 0 {
        panel(c, [47.0, y - 3.0, 26.0, 6.0], 2.0, [ink; 2], 1.0, false);
        panel(c, [57.0, y - 13.0, 6.0, 26.0], 2.0, [ink; 2], 1.0, false);
    } else {
        glyph(c, 60.0, y, symbol(v.page, i), 24.0, ink);
    }
    let value = detail.replace('\u{3}', "‹").replace('\u{4}', "›");
    let wanted = v.page == PLAYER && i == 1;
    let reserved = if wanted {
        248.0
    } else if state.is_some() {
        85.0
    } else if value.is_empty() {
        48.0
    } else if v.page == 3 {
        300.0
    } else {
        201.0
    };
    let size = if v.page == MUSIC {
        19.0
    } else if v.page == WORLD {
        22.0
    } else {
        25.0
    };
    text(c, [93.0, y, 510.0 - reserved], size, ink, Align::Left, name);
    if let Some(on) = state {
        let track = if *picked {
            [INK; 2]
        } else if *on {
            [PINK, CORAL]
        } else {
            [[96, 67, 100]; 2]
        };
        panel(c, [540.0, y - 15.0, 58.0, 30.0], 15.0, track, 1.0, false);
        panel(
            c,
            [if *on { 572.0 } else { 544.0 }, y - 11.0, 22.0, 22.0],
            11.0,
            [TEXT; 2],
            1.0,
            false,
        );
    } else if wanted {
        let stars = value
            .trim_matches(['‹', '›', ' '])
            .parse::<usize>()
            .unwrap_or(0);
        for n in 0..5 {
            glyph(
                c,
                412.0 + n as f32 * 35.0,
                y,
                if n < stars { '\u{e735}' } else { '\u{e734}' },
                25.0,
                ink,
            );
        }
        for (x, s) in [(375.0, "‹"), (589.0, "›")] {
            text(c, [x, y, 30.0], 32.0, ink, Align::Middle, s);
        }
    } else if value.is_empty() && v.page != MUSIC && v.page != 3 {
        text(c, [595.0, y, 45.0], 26.0, ink, Align::Right, "↵");
    } else {
        text(
            c,
            [596.0, y, reserved - 12.0],
            if v.page == MUSIC { 17.0 } else { 21.0 },
            if *picked { INK } else { MUTED },
            Align::Right,
            &value,
        );
    }
}

fn guidance(v: &View, i: usize) -> &str {
    if !v.note.is_empty() {
        return &v.note;
    }
    match (v.page, i) {
        (PLAYER, 0) => "Restore health and armour together.",
        (PLAYER, 1) => "Use ← → to change your wanted level.",
        (PLAYER, 2) => "Remove all wanted stars.",
        (PLAYER, _) => "Prevent new wanted stars until switched off.",
        (WORLD, 0) => "Use ← → to adjust the hour.",
        (WORLD, 1..=4) => "Select a preset to set the time.",
        (WORLD, 5) => "Hold the clock at the current time.",
        (WORLD, 6) => "Use ← → to change the weather.",
        (WORLD, 7) => "Keep the current weather.",
        (WORLD, _) => "Resume natural weather changes.",
        (3, _) => "Live player and world information",
        (4, 0) => "Enable the counter to choose a layout.",
        (4, _) => "Use ← → to switch between Normal and Detailed.",
        (MUSIC, _) => &v.subtitle,
        _ => "Choose a page.",
    }
}

pub(super) fn picture(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    OUTPUT.store(
        (u64::from(w) << 32) | u64::from(h),
        std::sync::atomic::Ordering::Relaxed,
    );
    if w < 640 || h < 360 {
        return super::aurora::picture(v, w, h);
    }
    let (width, height, k) = geometry(v.page, w, h);
    let (count, step) = layout(v.page);
    let end = FIRST + count as f32 * step;
    let picked = v
        .lines
        .iter()
        .position(|l| matches!(l, Line::Item { picked: true, .. }))
        .unwrap_or(0);
    let current = if v.page == 0 {
        picked
    } else {
        TABS.iter().position(|&p| p == v.page).unwrap_or(0)
    };
    let mut c = dock_background(width, height, k, current as u8, |c| {
        c.k = k;
        c.face = Face::Segoe;
        c.halo = false;
        panel(
            c,
            [0.0, 0.0, WIDTH, end + 147.0],
            30.0,
            [[50, 21, 53], [32, 12, 36]],
            0.97,
            false,
        );
        c.leila_icon(263.0, 29.0, 114.0);
        for y in [172.0, 284.0, end + 70.0] {
            panel(c, [26.0, y, 588.0, 1.0], 0.5, [PINK, CORAL], 0.35, false);
        }
        for (j, (name, ch)) in PAGES.iter().enumerate() {
            let x = 80.0 + j as f32 * 120.0;
            let col = if j == current { TEXT } else { MUTED };
            glyph(c, x, 211.0, *ch, 28.0, col);
            text(c, [x, 252.0, 115.0], 21.0, col, Align::Middle, name);
            if j == current {
                panel(
                    c,
                    [x - 49.0, 275.0, 98.0, 5.0],
                    2.5,
                    [PINK, CORAL],
                    1.0,
                    false,
                );
            }
        }
    });
    c.k = k;
    c.face = Face::Segoe;
    c.halo = false;
    for i in 0..count.min(v.lines.len()) {
        row(&mut c, v, i, step);
    }
    if let Some((elapsed, total)) = v.playback.filter(|(_, t)| *t > 0) {
        panel(
            &mut c,
            [
                34.0,
                end + 5.0,
                572.0 * elapsed.min(total) as f32 / total as f32,
                3.0,
            ],
            1.5,
            [PINK, CORAL],
            1.0,
            false,
        );
    }
    text(
        &mut c,
        [320.0, end + 35.0, 575.0],
        18.0,
        MUTED,
        Align::Middle,
        guidance(v, picked),
    );
    let music = v.page == MUSIC;
    let naming = music && v.keys.iter().any(|(_, s)| s == "Keep");
    let back = music && v.keys.iter().any(|(k, s)| k == "Esc" && s != "Close");
    let actions = if naming {
        [("Enter", "Save"), ("Bksp", "Erase"), ("Esc", "Cancel")]
    } else if v.cap == "Pad" {
        [
            ("LB RB", "Pages"),
            ("A", "Select"),
            ("B", if back { "Back" } else { "Close" }),
        ]
    } else if music {
        [
            ("Tab", "Pages"),
            ("Enter", "Select"),
            ("Esc", if back { "Back" } else { "Close" }),
        ]
    } else {
        [("Q  E", "Pages"), ("↑ ↓", "Move"), ("Esc", "Close")]
    };
    for (j, (key, label)) in actions.into_iter().enumerate() {
        let x = 40.0 + j as f32 * 199.0;
        panel(
            &mut c,
            [x, end + 92.0, 68.0, 34.0],
            8.0,
            [PINK, CORAL],
            0.18,
            false,
        );
        center(&mut c, x + 34.0, end + 109.0, 65.0, 17.0, key);
        text(
            &mut c,
            [x + 80.0, end + 109.0, 108.0],
            18.0,
            TEXT,
            Align::Left,
            label,
        );
    }
    Some((width, height, straight(&c.px)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_matches_drawn_rows() {
        for (index, page) in TABS.into_iter().enumerate() {
            assert!(
                matches!(locate(page,80.0+120.0*index as f32,220.0),Some(Hit::Page(p)) if p==page)
            );
            let (n, step) = layout(page);
            for i in 0..n {
                assert!(
                    matches!(locate(page,320.0,FIRST+step*(i as f32+0.5)),Some(Hit::Row(j,_)) if j==i)
                );
            }
        }
    }

    #[test]
    fn every_dock_fits_and_keeps_transparent_corners() {
        let mut menu = super::super::Leila::new();
        for page in 0..=5 {
            menu.page = page;
            let view = if page == MUSIC {
                View {
                    page,
                    ..Default::default()
                }
            } else {
                menu.view()
            };
            for (w, h) in [(1920, 1080), (3440, 1440)] {
                let (width, height, px) = picture(&view, w, h).unwrap();
                if w == 1920
                    && let Some(dir) = std::env::var_os("LEILA_PANEL_PICTURES")
                {
                    let mut out = format!("P6 {width} {height} 255\n").into_bytes();
                    for p in &px {
                        out.extend_from_slice(&p[..3]);
                    }
                    std::fs::write(
                        std::path::Path::new(&dir).join(format!("dock-{page}.ppm")),
                        out,
                    )
                    .unwrap();
                }
                assert!(width <= w && height <= h);
                assert_eq!(px.len(), (width * height) as usize);
                assert_eq!(px[0][3], 0);
                assert!(px.iter().any(|p| p[3] > 240));
            }
        }
    }
}
