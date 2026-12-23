use super::{Align, BackgroundKey, Canvas, Face, Rgb, background, inside, mix, shape, straight};
use crate::overlay::{Band, Row, Tone, panels};

const WHITE: Rgb = [255, 244, 250];
const SOFT: Rgb = [222, 196, 219];
const ROSE: Rgb = [255, 167, 207];
const SUN: Rgb = [255, 163, 116];
const ALERT: Rgb = [255, 210, 107];

fn label(c: &mut Canvas, at: [f32; 3], size: f32, tone: Rgb, align: Align, value: &str) {
    let k = c.k;
    let weight = if tone == SOFT { 400 } else { 600 };
    let value = c.fitted(value, size * k, weight, at[2] * k);
    c.text(
        at[0] * k,
        (at[1] - size * 0.66) * k,
        size * k,
        weight,
        tone,
        1.0,
        align,
        &value,
    );
}

fn line(c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, col: Rgb) {
    let k = c.k;
    if w > 0.0 {
        shape(
            c,
            (x * k, y * k, (x + w) * k, (y + h) * k),
            0.5 * w.min(h) * k,
            0.0,
            |_, _| col,
            inside,
        );
    }
}

fn span(row: &Row, i: usize) -> &str {
    row.spans.get(i).map_or("", |s| s.text.trim())
}

pub(super) fn picture(rows: &[Row], width: u32, height: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let mut body = 202.0_f32;
    for row in &rows[5..] {
        body += match &row.band {
            Band::Meter { mark: None, .. } => 0.0,
            Band::Meter { .. } => 20.0,
            _ => 26.0,
        };
    }
    let k = ((height as f32 / 1080.0).max(0.6) * panels::scale())
        .min(width as f32 / 344.0)
        .min(height as f32 / body);
    if k <= 0.0 {
        return None;
    }
    let w = (344.0 * k).ceil() as u32;
    let h = (body * k).ceil() as u32;
    let colors = panels::background();
    let opacity = panels::opacity();
    let key = BackgroundKey::new(
        1,
        w,
        h,
        k,
        (colors[1][0], colors[1][1], colors[1][2], opacity),
        22.0,
    );
    let mut c = background(key, w, h, |c| {
        let tint = colors[1].map(|x| x as u8);
        let base = mix([43, 19, 49], tint, 0.43);
        shape(
            c,
            (0.0, 0.0, w as f32, h as f32),
            22.0 * k,
            0.0,
            |_, y| mix(base, [24, 13, 30], y / h as f32),
            |d| inside(d).clamp(0.0, 1.0) * opacity * 0.96,
        );
        shape(
            c,
            (8.0 * k, 8.0 * k, 336.0 * k, 109.0 * k),
            17.0 * k,
            0.0,
            |x, _| mix([98, 44, 83], [67, 32, 57], x / w as f32),
            |d| inside(d).clamp(0.0, 1.0) * 0.74 * opacity,
        );
        for x in [114.0, 230.0] {
            line_scaled(c, k, x, 127.0, 39.0);
        }
        shape(
            c,
            (18.0 * k, 178.0 * k, 326.0 * k, 179.0 * k),
            0.0,
            0.0,
            |_, _| [101, 65, 94],
            inside,
        );
    });
    c.k = k;
    c.face = Face::Segoe;
    c.halo = false;
    let head = &rows[0];
    c.leila_icon(17.0, 27.0, 24.0);
    let base = span(head, 0);
    let digits = base.len().min(4) as f32;
    let size = if digits > 3.0 {
        21.0
    } else if digits > 2.0 {
        26.0
    } else {
        31.0
    };
    label(&mut c, [45.0, 39.0, 57.0], size, WHITE, Align::Left, base);
    label(
        &mut c,
        [49.0 + digits * size * 0.59, 39.0, 35.0],
        14.0,
        ROSE,
        Align::Left,
        "FPS",
    );
    if head.spans.len() >= 3 {
        label(
            &mut c,
            [326.0, 39.0, 100.0],
            18.0,
            WHITE,
            Align::Right,
            span(head, head.spans.len() - 1),
        );
    }
    if head.spans.len() == 4 {
        let shown = span(head, 1).trim_matches(['(', ')']);
        label(
            &mut c,
            [177.0, 30.0, 80.0],
            22.0,
            WHITE,
            Align::Middle,
            shown,
        );
        label(
            &mut c,
            [177.0, 52.0, 85.0],
            14.0,
            ROSE,
            Align::Middle,
            "displayed",
        );
    }
    if let Band::Bars(bars) = &rows[1].band {
        let step = 298.0 / bars.len().max(1) as f32;
        for (i, (v, t)) in bars.iter().enumerate() {
            let x = i as f32 * step;
            let bh = (f32::from(*v) * 29.0 / 255.0).max(2.0);
            let ink = if *t == Tone::Fixed {
                ALERT
            } else {
                mix(ROSE, SUN, x / 298.0)
            };
            line(&mut c, 23.0 + x, 96.0 - bh, step * 0.68, bh, ink);
        }
    }
    for (i, row) in rows[2..5].iter().enumerate() {
        let x = 57.0 + i as f32 * 115.0;
        let (rate, time) = span(row, 1).split_once("fps").map_or_else(
            || (span(row, 1).to_owned(), ""),
            |(fps, ms)| (format!("{} fps", fps.trim()), ms.trim()),
        );
        label(
            &mut c,
            [x, 125.0, 105.0],
            13.0,
            SOFT,
            Align::Middle,
            span(row, 0),
        );
        label(&mut c, [x, 145.0, 105.0], 17.0, WHITE, Align::Middle, &rate);
        label(
            &mut c,
            [x, 164.0, 105.0],
            13.0,
            ROSE,
            Align::Middle,
            time.trim(),
        );
    }
    let mut y = 190.0;
    for (i, row) in rows.iter().enumerate().skip(5) {
        if let Band::Meter { parts, mark, .. } = &row.band {
            if let Some(at) = mark {
                line(&mut c, 19.0, y + 3.0, 306.0, 7.0, [77, 54, 76]);
                let mut x = 19.0;
                for &(length, color) in parts {
                    let len = f32::from(length) * 306.0 / 65535.0;
                    line(&mut c, x, y + 3.0, len, 7.0, color);
                    x += len;
                }
                line(
                    &mut c,
                    18.0 + 306.0 * f32::from(*at) / 65535.0,
                    y,
                    2.0,
                    13.0,
                    WHITE,
                );
                y += 20.0;
            }
            continue;
        }
        if let Some(Band::Meter {
            parts, mark: None, ..
        }) = rows.get(i + 1).map(|r| &r.band)
        {
            if let Some(&(length, color)) = parts.first() {
                line(&mut c, 19.0, y + 9.0, 7.0, 7.0, color);
                line(&mut c, 197.0, y + 10.0, 52.0, 5.0, [80, 55, 78]);
                line(
                    &mut c,
                    197.0,
                    y + 10.0,
                    (52.0 * f32::from(length) / 65535.0).max(2.0),
                    5.0,
                    color,
                );
            }
            label(
                &mut c,
                [33.0, y + 12.0, 159.0],
                14.0,
                SOFT,
                Align::Left,
                span(row, 0),
            );
            label(
                &mut c,
                [325.0, y + 12.0, 73.0],
                14.0,
                WHITE,
                Align::Right,
                span(row, 1),
            );
        } else {
            let ink = if row.spans.get(1).is_some_and(|s| s.tone == Tone::Fixed) {
                ALERT
            } else {
                WHITE
            };
            label(
                &mut c,
                [19.0, y + 12.0, 110.0],
                14.0,
                ROSE,
                Align::Left,
                span(row, 0),
            );
            label(
                &mut c,
                [325.0, y + 12.0, 190.0],
                14.0,
                ink,
                Align::Right,
                span(row, 1),
            );
        }
        y += 26.0;
    }
    Some((w, h, straight(&c.px)))
}

fn line_scaled(c: &mut Canvas, k: f32, x: f32, y: f32, h: f32) {
    shape(
        c,
        (x * k, y * k, (x + 1.0) * k, (y + h) * k),
        0.0,
        0.0,
        |_, _| [101, 65, 94],
        inside,
    );
}
