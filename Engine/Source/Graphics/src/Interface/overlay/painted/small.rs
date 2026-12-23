use super::super::panels::{self, Part};
use super::canvas::{Align, Canvas, Face};
use super::paint::{O_CORAL, O_LABEL, O_WHITE, Snapshot};
use crate::overlay::card::{mix, shape};

fn gauge(c: &mut Canvas, fps: f64) {
    let k = c.k;
    let bounds = (18.0 * k, 18.0 * k, 86.0 * k, 86.0 * k);
    shape(
        c,
        bounds,
        34.0 * k,
        4.0 * k,
        |x, y| {
            mix(
                O_CORAL,
                O_LABEL,
                ((x + y - 34.0 * k) / (140.0 * k)).clamp(0.0, 1.0),
            )
        },
        |d| 3.0 * k + 0.5 - d.abs(),
    );
    let rate = format!("{fps:.0}");
    let size = if rate.len() > 3 { 18.0 } else { 24.0 };
    c.text(
        52.0 * k,
        (52.0 - size * 0.67) * k,
        size * k,
        600,
        O_WHITE,
        1.0,
        Align::Middle,
        &rate,
    );
}

pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = (height as f32 / 1080.0).max(0.5) * panels::scale();
    let mut c = Canvas::new((368.0 * k).ceil() as u32, (104.0 * k).ceil() as u32);
    c.k = k;
    c.halo = false;
    c.face = Face::Segoe;
    gauge(&mut c, s.fps);
    let details = panels::shows(Part::SmallDetail);
    let top = if details { 15.0 } else { 28.0 };
    c.leila_icon(104.0, top, 19.0);
    c.text(
        133.0 * k,
        top * k,
        14.0 * k,
        600,
        O_LABEL,
        1.0,
        Align::Left,
        "FPS",
    );
    if s.generation.0 > 1 && s.screen_fps.is_finite() && s.screen_fps > 0.0 {
        let shown = format!("{:.0}", s.screen_fps);
        let width = c.text(
            177.0 * k,
            (top - 4.0) * k,
            20.0 * k,
            600,
            O_WHITE,
            1.0,
            Align::Left,
            &shown,
        );
        c.text(
            183.0 * k + width,
            top * k,
            14.0 * k,
            600,
            O_WHITE,
            1.0,
            Align::Left,
            "displayed",
        );
    }
    let mut detail = String::new();
    if details {
        if s.counted {
            detail.push_str(&format!("1% low  {:.0}       ", s.low1_fps));
        }
        detail.push_str(&format!("{:.1} ms", s.frame_ms));
    }
    let size = if detail.len() > 32 { 12.0 } else { 14.0 };
    c.text(
        104.0 * k,
        40.0 * k,
        size * k,
        600,
        O_WHITE,
        1.0,
        Align::Left,
        &detail,
    );
    let reference = s.frame_ms.max(1.0) as f32;
    for (i, ms) in s.recent.iter().enumerate() {
        if *ms <= 0.0 {
            continue;
        }
        let x = (104.0 + 7.0 * i as f32) * k;
        let bar = (ms / reference * 11.0).clamp(2.0, 21.0);
        let ink = if *ms > 1.5 * reference {
            [245, 207, 98]
        } else {
            O_LABEL
        };
        shape(
            &mut c,
            (x, (84.0 - bar) * k, x + 4.0 * k, 84.0 * k),
            k,
            0.0,
            |_, _| ink,
            |d| 0.5 - d,
        );
    }
    c
}
