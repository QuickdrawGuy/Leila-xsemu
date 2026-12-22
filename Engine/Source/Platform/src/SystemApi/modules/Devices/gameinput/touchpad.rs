use std::sync::LazyLock;
use std::time::{Duration, Instant};

use super::playstation::Sony;
use super::{DOWN, LEFT, MENU, RIGHT, UP, VIEW};

pub(super) const DS_WIDTH: u16 = 1920;
pub(super) const DS_HEIGHT: u16 = 1080;
pub(super) const DS4_WIDTH: u16 = 1920;
pub(super) const DS4_HEIGHT: u16 = 943;

pub(super) const PULSE_DURATION: Duration = Duration::from_millis(80);

const PAN_DEADZONE: f32 = 0.012;
const MAP_PAN_SCALE: f32 = 1.0;

const PINCH_DEADZONE: f32 = 0.025;
const PINCH_WHEEL_SCALE: f32 = 1100.0;
const PINCH_WHEEL_MIN_STEP: i32 = 15;

const SWIPE_MIN_X: f32 = 0.28;
const SWIPE_MIN_Y: f32 = 0.32;
const SWIPE_AXIS_RATIO: f32 = 1.6;
const SWIPE_MAX_DURATION: Duration = Duration::from_millis(450);
const SWIPE_COOLDOWN: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TouchpadMode {
    Off,
    MapOnly,
    Full,
    Split,
}

impl TouchpadMode {
    pub(super) fn map_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(super) fn swipes_enabled(self) -> bool {
        matches!(self, Self::Full | Self::Split)
    }

    pub(super) fn split_click(self) -> bool {
        matches!(self, Self::Split)
    }
}

pub(super) fn parse_mode(raw: Option<&str>) -> TouchpadMode {
    let Some(val) = raw.map(str::trim) else {
        return TouchpadMode::Full;
    };
    if val == "0"
        || val.eq_ignore_ascii_case("off")
        || val.eq_ignore_ascii_case("false")
        || val.eq_ignore_ascii_case("no")
    {
        return TouchpadMode::Off;
    }
    if val.eq_ignore_ascii_case("map") {
        return TouchpadMode::MapOnly;
    }
    if val.eq_ignore_ascii_case("split") {
        return TouchpadMode::Split;
    }
    TouchpadMode::Full
}

pub(super) fn mode() -> TouchpadMode {
    static MODE: LazyLock<TouchpadMode> =
        LazyLock::new(|| parse_mode(std::env::var("LEILA_DS_TOUCHPAD").ok().as_deref()));
    *MODE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TouchPoint {
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TouchFrame {
    pub width: u16,
    pub height: u16,
    pub points: [Option<TouchPoint>; 2],
}

impl TouchFrame {
    fn first_active(&self) -> Option<TouchPoint> {
        self.points[0].or(self.points[1])
    }

    fn active_pair(&self) -> (Option<TouchPoint>, Option<TouchPoint>) {
        match self.points {
            [Some(a), Some(b)] => (Some(a), Some(b)),
            [Some(a), None] | [None, Some(a)] => (Some(a), None),
            [None, None] => (None, None),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TouchPackets {
    frames: [TouchFrame; 4],
    len: usize,
}

impl TouchPackets {
    pub(super) fn as_slice(&self) -> &[TouchFrame] {
        &self.frames[..self.len]
    }

    fn push(&mut self, frame: TouchFrame) {
        if self.len < self.frames.len() {
            self.frames[self.len] = frame;
            self.len += 1;
        }
    }
}

fn decode_point(raw: &[u8], width: u16, height: u16) -> Option<TouchPoint> {
    if raw.len() < 4 || raw[0] & 0x80 != 0 {
        return None;
    }
    let id = raw[0] & 0x7F;
    let x = (u16::from(raw[1]) | (u16::from(raw[2] & 0x0F) << 8)).min(width.saturating_sub(1));
    let y = (u16::from(raw[2] >> 4) | (u16::from(raw[3]) << 4)).min(height.saturating_sub(1));
    Some(TouchPoint { id, x, y })
}

fn decode_pair(raw: &[u8], width: u16, height: u16) -> TouchFrame {
    TouchFrame {
        width,
        height,
        points: [
            decode_point(&raw[0..4], width, height),
            decode_point(&raw[4..8], width, height),
        ],
    }
}

pub(super) fn parse_report(pad: Sony, report: &[u8], bluetooth: bool) -> TouchPackets {
    let mut out = TouchPackets::default();
    let Some(&report_id) = report.first() else {
        return out;
    };
    match (pad, report_id, bluetooth) {
        (Sony::DualSense, 0x01, false) if report.len() >= 41 => {
            out.push(decode_pair(&report[33..41], DS_WIDTH, DS_HEIGHT));
        }
        (Sony::DualSense, 0x31, true) if report.len() >= 42 => {
            out.push(decode_pair(&report[34..42], DS_WIDTH, DS_HEIGHT));
        }
        (Sony::DualShock4, 0x01, _) if report.len() >= 43 => {
            let count = usize::from(report[33]).min(3);
            if count == 0 {
                out.push(TouchFrame {
                    width: DS4_WIDTH,
                    height: DS4_HEIGHT,
                    points: [None, None],
                });
            } else {
                for i in 0..count {
                    let off = 34 + i * 9;
                    if off + 9 <= report.len() {
                        out.push(decode_pair(&report[off + 1..off + 9], DS4_WIDTH, DS4_HEIGHT));
                    }
                }
            }
        }
        (Sony::DualShock4, 0x11, _) if report.len() >= 45 => {
            let count = usize::from(report[35]).min(4);
            if count == 0 {
                out.push(TouchFrame {
                    width: DS4_WIDTH,
                    height: DS4_HEIGHT,
                    points: [None, None],
                });
            } else {
                for i in 0..count {
                    let off = 36 + i * 9;
                    if off + 9 <= report.len() {
                        out.push(decode_pair(&report[off + 1..off + 9], DS4_WIDTH, DS4_HEIGHT));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct TouchOutput {
    pub map_pan: [f32; 2],
    pub map_zoom: i32,
    pub pulse_buttons: u32,
    pub clear_pulse: bool,
    pub click_as_menu: bool,
}

#[derive(Clone, Copy, Debug)]
struct PanState {
    id: u8,
    start_x: u16,
    start_y: u16,
    last_x: u16,
    last_y: u16,
    engaged: bool,
}

#[derive(Clone, Copy, Debug)]
struct PinchState {
    ids: (u8, u8),
    start_dist: f32,
    last_dist: f32,
    wheel_accum: f32,
    engaged: bool,
}

impl PinchState {
    fn matches(&self, a: u8, b: u8) -> bool {
        self.ids == (a, b) || self.ids == (b, a)
    }
}

#[derive(Clone, Copy, Debug)]
struct SwipeState {
    id: u8,
    start_x: u16,
    start_y: u16,
    started_at: Instant,
    consumed: bool,
}

#[derive(Debug, Default)]
pub(super) struct TouchpadTracker {
    last_map_open: bool,
    last_clicked: bool,
    locked_click_right: bool,
    suppress_until_lift: bool,
    was_multitouch: bool,
    last_frame: Option<TouchFrame>,
    pan: Option<PanState>,
    pinch: Option<PinchState>,
    swipe: Option<SwipeState>,
    cooldown_until: Option<Instant>,
}

impl TouchpadTracker {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn update(
        &mut self,
        mode: TouchpadMode,
        packets: &TouchPackets,
        touchpad_clicked: bool,
        map_open: bool,
        settings_open: bool,
        now: Instant,
    ) -> TouchOutput {
        let mut out = TouchOutput::default();
        if mode == TouchpadMode::Off {
            return out;
        }
        if settings_open {
            self.pan = None;
            self.pinch = None;
            self.swipe = None;
            self.locked_click_right = false;
            self.last_clicked = touchpad_clicked;
            self.last_map_open = map_open;
            self.suppress_until_lift = true;
            out.clear_pulse = true;
            return out;
        }

        if map_open != self.last_map_open {
            self.last_map_open = map_open;
            self.pan = None;
            self.pinch = None;
            self.swipe = None;
            self.suppress_until_lift = true;
            out.clear_pulse = true;
        }

        if let Some(last) = packets.as_slice().last() {
            self.last_frame = Some(*last);
        }

        if mode.split_click() {
            if touchpad_clicked && !self.last_clicked {
                self.locked_click_right = self
                    .last_frame
                    .and_then(|f| f.first_active().map(|pt| pt.x >= f.width / 2))
                    .unwrap_or(false);
            } else if !touchpad_clicked {
                self.locked_click_right = false;
            }
            out.click_as_menu = touchpad_clicked && self.locked_click_right;
        } else {
            self.locked_click_right = false;
        }
        self.last_clicked = touchpad_clicked;

        if touchpad_clicked {
            self.pan = None;
            self.pinch = None;
            self.swipe = None;
            self.suppress_until_lift = true;
            return out;
        }

        for &frame in packets.as_slice() {
            let (first, second) = frame.active_pair();
            let Some(p0) = first else {
                self.pan = None;
                self.pinch = None;
                self.swipe = None;
                self.suppress_until_lift = false;
                self.was_multitouch = false;
                continue;
            };

            if self.suppress_until_lift {
                continue;
            }

            if map_open && mode.map_enabled() {
                self.swipe = None;
                if let Some(p1) = second {
                    self.pan = None;
                    self.handle_map_pinch(frame, p0, p1, &mut out);
                } else {
                    self.pinch = None;
                    self.handle_map_pan(frame, p0, &mut out);
                }
            } else if !map_open && mode.swipes_enabled() {
                self.pan = None;
                self.pinch = None;
                if second.is_some() {
                    self.was_multitouch = true;
                    self.swipe = None;
                } else if !self.was_multitouch {
                    self.handle_gameplay_swipe(frame, p0, now, &mut out);
                }
            }
        }

        out
    }

    fn handle_map_pan(&mut self, frame: TouchFrame, pt: TouchPoint, out: &mut TouchOutput) {
        let w = f32::from(frame.width.saturating_sub(1).max(1));
        let h = f32::from(frame.height.saturating_sub(1).max(1));
        match self.pan.as_mut() {
            Some(pan) if pan.id == pt.id => {
                if !pan.engaged {
                    let dx = (f32::from(pt.x) - f32::from(pan.start_x)) / w;
                    let dy = (f32::from(pt.y) - f32::from(pan.start_y)) / h;
                    if dx.hypot(dy) >= PAN_DEADZONE {
                        pan.engaged = true;
                        pan.last_x = pt.x;
                        pan.last_y = pt.y;
                        out.map_pan[0] += dx * MAP_PAN_SCALE;
                        out.map_pan[1] += dy * MAP_PAN_SCALE;
                    }
                } else {
                    let dx = (f32::from(pt.x) - f32::from(pan.last_x)) / w;
                    let dy = (f32::from(pt.y) - f32::from(pan.last_y)) / h;
                    pan.last_x = pt.x;
                    pan.last_y = pt.y;
                    out.map_pan[0] += dx * MAP_PAN_SCALE;
                    out.map_pan[1] += dy * MAP_PAN_SCALE;
                }
            }
            _ => {
                self.pan = Some(PanState {
                    id: pt.id,
                    start_x: pt.x,
                    start_y: pt.y,
                    last_x: pt.x,
                    last_y: pt.y,
                    engaged: false,
                });
            }
        }
    }

    fn handle_map_pinch(
        &mut self,
        frame: TouchFrame,
        p0: TouchPoint,
        p1: TouchPoint,
        out: &mut TouchOutput,
    ) {
        let scale = f32::from(frame.width.saturating_sub(1).max(1));
        let dist = ((f32::from(p1.x) - f32::from(p0.x)) / scale)
            .hypot((f32::from(p1.y) - f32::from(p0.y)) / scale);
        match self.pinch.as_mut() {
            Some(pinch) if pinch.matches(p0.id, p1.id) => {
                if !pinch.engaged {
                    let delta = dist - pinch.start_dist;
                    if delta.abs() >= PINCH_DEADZONE {
                        pinch.engaged = true;
                        pinch.last_dist = dist;
                        pinch.wheel_accum += delta * PINCH_WHEEL_SCALE;
                    }
                } else {
                    let delta = dist - pinch.last_dist;
                    pinch.last_dist = dist;
                    pinch.wheel_accum += delta * PINCH_WHEEL_SCALE;
                }
                let emit = pinch.wheel_accum.trunc() as i32;
                if emit.abs() >= PINCH_WHEEL_MIN_STEP {
                    out.map_zoom = out.map_zoom.saturating_add(emit);
                    pinch.wheel_accum -= emit as f32;
                }
            }
            _ => {
                self.pinch = Some(PinchState {
                    ids: (p0.id, p1.id),
                    start_dist: dist,
                    last_dist: dist,
                    wheel_accum: 0.0,
                    engaged: false,
                });
            }
        }
    }

    fn handle_gameplay_swipe(
        &mut self,
        frame: TouchFrame,
        pt: TouchPoint,
        now: Instant,
        out: &mut TouchOutput,
    ) {
        let w = f32::from(frame.width.saturating_sub(1).max(1));
        let h = f32::from(frame.height.saturating_sub(1).max(1));
        match self.swipe.as_mut() {
            Some(swipe) if swipe.id == pt.id => {
                if swipe.consumed {
                    return;
                }
                if now.saturating_duration_since(swipe.started_at) > SWIPE_MAX_DURATION {
                    swipe.consumed = true;
                    return;
                }
                if self.cooldown_until.is_some_and(|until| now < until) {
                    return;
                }
                let dx = (f32::from(pt.x) - f32::from(swipe.start_x)) / w;
                let dy = (f32::from(pt.y) - f32::from(swipe.start_y)) / h;
                let adx = dx.abs();
                let ady = dy.abs();
                let button = if adx >= SWIPE_MIN_X && adx >= ady * SWIPE_AXIS_RATIO {
                    if dx > 0.0 { RIGHT } else { LEFT }
                } else if ady >= SWIPE_MIN_Y && ady >= adx * SWIPE_AXIS_RATIO {
                    if dy < 0.0 { UP } else { DOWN }
                } else {
                    0
                };
                if button != 0 {
                    out.pulse_buttons |= button;
                    swipe.consumed = true;
                    self.cooldown_until = Some(now + SWIPE_COOLDOWN);
                }
            }
            _ => {
                self.swipe = Some(SwipeState {
                    id: pt.id,
                    start_x: pt.x,
                    start_y: pt.y,
                    started_at: now,
                    consumed: false,
                });
            }
        }
    }
}

pub(super) fn split_click(buttons: u32, create_held: bool) -> u32 {
    let buttons = if create_held { buttons } else { buttons & !VIEW };
    buttons | MENU
}

pub(super) fn sdl_packets(dualshock4: bool, fingers: [Option<(u8, f32, f32)>; 2]) -> TouchPackets {
    let (width, height) = if dualshock4 {
        (DS4_WIDTH, DS4_HEIGHT)
    } else {
        (DS_WIDTH, DS_HEIGHT)
    };
    let scale = |v: f32, size: u16| {
        let top = f32::from(size.saturating_sub(1));
        if v.is_finite() {
            (v.clamp(0.0, 1.0) * top).round() as u16
        } else {
            0
        }
    };
    let mut out = TouchPackets::default();
    out.push(TouchFrame {
        width,
        height,
        points: fingers.map(|finger| {
            finger.map(|(id, x, y)| TouchPoint {
                id,
                x: scale(x, width),
                y: scale(y, height),
            })
        }),
    });
    out
}

#[derive(Debug, Default)]
pub(super) struct Touch {
    tracker: TouchpadTracker,
    pulse: Option<(u32, Instant)>,
}

impl Touch {
    pub(super) fn reset(&mut self) {
        self.tracker.reset();
        self.pulse = None;
    }

    pub(super) fn apply(
        &mut self,
        mode: TouchpadMode,
        packets: &TouchPackets,
        click_held: bool,
        create_held: bool,
        buttons: u32,
        now: Instant,
    ) -> u32 {
        if mode == TouchpadMode::Off {
            return buttons;
        }
        let out = self.tracker.update(
            mode,
            packets,
            click_held,
            crate::mapmouse::is_map_active(),
            crate::settings::is_open(),
            now,
        );
        if out.map_pan != [0.0, 0.0] {
            crate::mapmouse::on_touchpad_drag(out.map_pan[0], out.map_pan[1]);
        }
        if out.map_zoom != 0 {
            crate::mapmouse::on_touchpad_zoom(out.map_zoom);
        }
        if out.clear_pulse {
            self.pulse = None;
        }
        if out.pulse_buttons != 0 {
            self.pulse = Some((out.pulse_buttons, now + PULSE_DURATION));
        }
        self.buttons(out.click_as_menu, create_held, buttons, now)
    }

    fn buttons(
        &mut self,
        click_as_menu: bool,
        create_held: bool,
        buttons: u32,
        now: Instant,
    ) -> u32 {
        let mut buttons = if click_as_menu {
            split_click(buttons, create_held)
        } else {
            buttons
        };
        match self.pulse {
            Some((pulse, until)) if now < until => buttons |= pulse,
            Some(_) => self.pulse = None,
            None => {}
        }
        buttons
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_point(active: bool, id: u8, x: u16, y: u16) -> [u8; 4] {
        [
            (if active { 0 } else { 0x80 }) | (id & 0x7F),
            (x & 0xFF) as u8,
            (((x >> 8) & 0x0F) as u8) | (((y & 0x0F) as u8) << 4),
            ((y >> 4) & 0xFF) as u8,
        ]
    }

    fn ds_usb_report(p0: Option<(u8, u16, u16)>, p1: Option<(u8, u16, u16)>) -> [u8; 64] {
        let mut r = [0u8; 64];
        r[0] = 0x01;
        r[33..37].copy_from_slice(&match p0 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r[37..41].copy_from_slice(&match p1 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r
    }

    fn ds_bt_report(p0: Option<(u8, u16, u16)>, p1: Option<(u8, u16, u16)>) -> [u8; 78] {
        let mut r = [0u8; 78];
        r[0] = 0x31;
        r[34..38].copy_from_slice(&match p0 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r[38..42].copy_from_slice(&match p1 {
            Some((id, x, y)) => encode_point(true, id, x, y),
            None => encode_point(false, 0, 0, 0),
        });
        r
    }

    #[test]
    fn split_click_keeps_create_view_bit_when_both_held() {
        assert_eq!(split_click(VIEW, false), MENU);
        assert_eq!(split_click(VIEW, true), VIEW | MENU);
        assert_eq!(split_click(VIEW | UP, false), MENU | UP);
    }

    #[test]
    fn a_swipe_pulse_is_merged_until_it_expires() {
        let mut touch = Touch::default();
        let t0 = Instant::now();
        touch.pulse = Some((UP, t0 + PULSE_DURATION));
        assert_eq!(
            touch.buttons(false, false, 0x4, t0 + Duration::from_millis(20)),
            0x4 | UP
        );
        assert_eq!(touch.buttons(false, false, 0x4, t0 + PULSE_DURATION), 0x4);
        assert!(touch.pulse.is_none());
        touch.pulse = Some((DOWN, t0 + PULSE_DURATION));
        assert_eq!(touch.buttons(true, false, VIEW, t0), MENU | DOWN);
        touch.reset();
        assert!(touch.pulse.is_none());
    }

    #[test]
    fn sdl_fingers_scale_onto_the_hid_surface_and_swipe_like_hid_reports() {
        let packets = sdl_packets(false, [Some((0, 0.5, 1.0)), None]);
        let frame = packets.as_slice()[0];
        assert_eq!((frame.width, frame.height), (DS_WIDTH, DS_HEIGHT));
        assert_eq!(frame.points[0], Some(TouchPoint { id: 0, x: 960, y: 1079 }));
        assert_eq!(frame.points[1], None);

        let ds4 = sdl_packets(true, [None, Some((1, 2.0, f32::NAN))]).as_slice()[0];
        assert_eq!((ds4.width, ds4.height), (DS4_WIDTH, DS4_HEIGHT));
        assert_eq!(ds4.points[1], Some(TouchPoint { id: 1, x: 1919, y: 0 }));

        let mut t = TouchpadTracker::new();
        let t0 = Instant::now();
        let none = sdl_packets(false, [None, None]);
        t.update(TouchpadMode::Full, &none, false, false, false, t0);
        let start = sdl_packets(false, [Some((0, 0.2, 0.5)), None]);
        t.update(TouchpadMode::Full, &start, false, false, false, t0);
        let end = sdl_packets(false, [Some((0, 0.7, 0.52)), None]);
        let out = t.update(
            TouchpadMode::Full,
            &end,
            false,
            false,
            false,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(out.pulse_buttons, RIGHT);
    }

    #[test]
    fn parse_mode_handles_all_values_and_defaults_to_full() {
        assert_eq!(parse_mode(None), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("auto")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some("1")), TouchpadMode::Full);
        assert_eq!(parse_mode(Some(" 0 ")), TouchpadMode::Off);
        assert_eq!(parse_mode(Some("OFF")), TouchpadMode::Off);
        assert_eq!(parse_mode(Some("map")), TouchpadMode::MapOnly);
        assert_eq!(parse_mode(Some("Split")), TouchpadMode::Split);
    }

    #[test]
    fn parses_dualsense_usb_and_bluetooth_full_reports() {
        let usb = ds_usb_report(Some((7, 1234, 567)), Some((8, 1919, 1079)));
        let packets = parse_report(Sony::DualSense, &usb, false);
        assert_eq!(packets.as_slice().len(), 1);
        let f = packets.as_slice()[0];
        assert_eq!((f.width, f.height), (DS_WIDTH, DS_HEIGHT));
        assert_eq!(f.points[0], Some(TouchPoint { id: 7, x: 1234, y: 567 }));
        assert_eq!(f.points[1], Some(TouchPoint { id: 8, x: 1919, y: 1079 }));

        let bt = ds_bt_report(Some((3, 500, 200)), None);
        let packets_bt = parse_report(Sony::DualSense, &bt, true);
        assert_eq!(packets_bt.as_slice().len(), 1);
        assert_eq!(
            packets_bt.as_slice()[0].points,
            [Some(TouchPoint { id: 3, x: 500, y: 200 }), None]
        );

        assert!(parse_report(Sony::DualSense, &[0x01; 10], true).as_slice().is_empty());
    }

    #[test]
    fn parses_dualshock4_usb_and_bt_multi_packet_reports() {
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[33] = 2;
        usb[35..39].copy_from_slice(&encode_point(true, 1, 100, 200));
        usb[39..43].copy_from_slice(&encode_point(false, 0, 0, 0));
        usb[44..48].copy_from_slice(&encode_point(true, 1, 400, 300));
        usb[48..52].copy_from_slice(&encode_point(true, 2, 1600, 942));

        let packets = parse_report(Sony::DualShock4, &usb, false);
        assert_eq!(packets.as_slice().len(), 2);
        assert_eq!(packets.as_slice()[0].points[0], Some(TouchPoint { id: 1, x: 100, y: 200 }));
        assert_eq!(packets.as_slice()[1].points[0], Some(TouchPoint { id: 1, x: 400, y: 300 }));
        assert_eq!(packets.as_slice()[1].points[1], Some(TouchPoint { id: 2, x: 1600, y: 942 }));

        let mut bt = [0u8; 78];
        bt[0] = 0x11;
        bt[35] = 1;
        bt[37..41].copy_from_slice(&encode_point(true, 5, 1919, 942));
        bt[41..45].copy_from_slice(&encode_point(false, 0, 0, 0));
        let packets_bt = parse_report(Sony::DualShock4, &bt, true);
        assert_eq!(packets_bt.as_slice().len(), 1);
        assert_eq!(packets_bt.as_slice()[0].points[0], Some(TouchPoint { id: 5, x: 1919, y: 942 }));

        usb[33] = 0;
        assert_eq!(
            parse_report(Sony::DualShock4, &usb, false).as_slice(),
            &[TouchFrame {
                width: DS4_WIDTH,
                height: DS4_HEIGHT,
                points: [None, None],
            }]
        );
        bt[35] = 0;
        assert_eq!(
            parse_report(Sony::DualShock4, &bt, true).as_slice(),
            &[TouchFrame {
                width: DS4_WIDTH,
                height: DS4_HEIGHT,
                points: [None, None],
            }]
        );
        assert!(parse_report(Sony::DualShock4, &[0x01; 10], true).as_slice().is_empty());
    }

    #[test]
    fn ds4_zero_count_clears_stale_right_half_touch_before_split_click() {
        let t0 = Instant::now();

        let ds4_usb = |touch: Option<(u8, u16, u16)>| {
            let mut r = [0u8; 64];
            r[0] = 0x01;
            if let Some((id, x, y)) = touch {
                r[33] = 1;
                r[35..39].copy_from_slice(&encode_point(true, id, x, y));
                r[39..43].copy_from_slice(&encode_point(false, 0, 0, 0));
            }
            r
        };
        let ds4_bt = |touch: Option<(u8, u16, u16)>| {
            let mut r = [0u8; 78];
            r[0] = 0x11;
            if let Some((id, x, y)) = touch {
                r[35] = 1;
                r[37..41].copy_from_slice(&encode_point(true, id, x, y));
                r[41..45].copy_from_slice(&encode_point(false, 0, 0, 0));
            }
            r
        };

        for bluetooth in [false, true] {
            let mut tracker = TouchpadTracker::new();
            let parse = |touch: Option<(u8, u16, u16)>| {
                if bluetooth {
                    parse_report(Sony::DualShock4, &ds4_bt(touch), true)
                } else {
                    parse_report(Sony::DualShock4, &ds4_usb(touch), false)
                }
            };

            let right_touch = parse(Some((1, 1500, 450)));
            assert!(
                !tracker
                    .update(TouchpadMode::Split, &right_touch, false, false, false, t0)
                    .click_as_menu
            );
            let zero_count = parse(None);
            assert!(
                !tracker
                    .update(
                        TouchpadMode::Split,
                        &zero_count,
                        false,
                        false,
                        false,
                        t0 + Duration::from_millis(20),
                    )
                    .click_as_menu
            );

            assert!(
                !tracker
                    .update(
                        TouchpadMode::Split,
                        &zero_count,
                        true,
                        false,
                        false,
                        t0 + Duration::from_millis(40),
                    )
                    .click_as_menu,
                "bluetooth={bluetooth}: no-touch click after DS4 zero-count lift must stay VIEW"
            );

            tracker.update(
                TouchpadMode::Split,
                &zero_count,
                false,
                false,
                false,
                t0 + Duration::from_millis(60),
            );
            let right_touch2 = parse(Some((2, 1500, 450)));
            assert!(
                tracker
                    .update(
                        TouchpadMode::Split,
                        &right_touch2,
                        true,
                        false,
                        false,
                        t0 + Duration::from_millis(80),
                    )
                    .click_as_menu,
                "bluetooth={bluetooth}: active right-half click should map to MENU"
            );
        }
    }

    #[test]
    fn gameplay_swipes_emit_dpad_pulses_and_reject_brushes_or_slow_drags() {
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        let step = |tracker: &mut TouchpadTracker, p0, now| {
            let packets = parse_report(Sony::DualSense, &ds_usb_report(p0, None), false);
            tracker.update(TouchpadMode::Full, &packets, false, false, false, now)
        };

        assert_eq!(step(&mut tracker, Some((1, 200, 500)), t0).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((1, 390, 510)), t0 + Duration::from_millis(50)).pulse_buttons,
            0
        );
        assert_eq!(step(&mut tracker, None, t0 + Duration::from_millis(60)).pulse_buttons, 0);

        let t1 = t0 + Duration::from_millis(100);
        assert_eq!(step(&mut tracker, Some((2, 300, 500)), t1).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((2, 950, 520)), t1 + Duration::from_millis(60)).pulse_buttons,
            RIGHT
        );
        assert_eq!(
            step(&mut tracker, Some((2, 1600, 520)), t1 + Duration::from_millis(100)).pulse_buttons,
            0
        );
        assert_eq!(step(&mut tracker, None, t1 + Duration::from_millis(120)).pulse_buttons, 0);

        let t2 = t1 + Duration::from_millis(400);
        assert_eq!(step(&mut tracker, Some((3, 960, 800)), t2).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((3, 970, 350)), t2 + Duration::from_millis(70)).pulse_buttons,
            UP
        );
        assert_eq!(step(&mut tracker, None, t2 + Duration::from_millis(90)).pulse_buttons, 0);

        let t3 = t2 + Duration::from_millis(400);
        assert_eq!(step(&mut tracker, Some((4, 1500, 500)), t3).pulse_buttons, 0);
        assert_eq!(
            step(&mut tracker, Some((4, 400, 500)), t3 + Duration::from_millis(600)).pulse_buttons,
            0
        );
    }

    #[test]
    fn map_mode_pans_with_one_finger_and_pinch_zooms_with_two_fingers() {
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        let empty = parse_report(Sony::DualSense, &ds_usb_report(None, None), false);
        tracker.update(TouchpadMode::MapOnly, &empty, false, true, false, t0);

        let p_start = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 500, 500)), None), false);
        let out0 = tracker.update(TouchpadMode::MapOnly, &p_start, false, true, false, t0);
        assert_eq!(out0.map_pan, [0.0, 0.0]);

        let p_move = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 884, 608)), None), false);
        let out1 = tracker.update(TouchpadMode::MapOnly, &p_move, false, true, false, t0);
        assert!(out1.map_pan[0] > 0.19 && out1.map_pan[0] < 0.21);
        assert!(out1.map_pan[1] > 0.09 && out1.map_pan[1] < 0.11);
        assert_eq!(out1.pulse_buttons, 0);

        let pinch0 = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 800, 540)), Some((2, 1120, 540))),
            false,
        );
        assert_eq!(tracker.update(TouchpadMode::MapOnly, &pinch0, false, true, false, t0).map_zoom, 0);

        let spread = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 400, 540)), Some((2, 1520, 540))),
            false,
        );
        let out_in = tracker.update(TouchpadMode::MapOnly, &spread, false, true, false, t0);
        assert!(out_in.map_zoom > 300, "spread should zoom in, got {}", out_in.map_zoom);

        let close = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 700, 540)), Some((2, 1220, 540))),
            false,
        );
        let out_out = tracker.update(TouchpadMode::MapOnly, &close, false, true, false, t0);
        assert!(out_out.map_zoom < -200, "pinch should zoom out, got {}", out_out.map_zoom);

        let drag_after_close = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 1600, 540)), None),
            false,
        );
        let out_close = tracker.update(TouchpadMode::Full, &drag_after_close, false, false, false, t0);
        assert!(out_close.clear_pulse);
        assert_eq!(out_close.pulse_buttons, 0);
    }

    #[test]
    fn split_click_latches_right_half_as_menu_and_left_half_as_view() {
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        let right = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 1400, 500)), None), false);
        assert!(tracker.update(TouchpadMode::Split, &right, true, false, false, t0).click_as_menu);

        let slid_left = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 200, 500)), None), false);
        assert!(tracker.update(TouchpadMode::Split, &slid_left, true, false, false, t0).click_as_menu);

        assert!(!tracker.update(TouchpadMode::Split, &slid_left, false, false, false, t0).click_as_menu);

        assert!(!tracker.update(TouchpadMode::Split, &slid_left, true, false, false, t0).click_as_menu);

        assert!(!tracker.update(TouchpadMode::Full, &right, true, false, false, t0).click_as_menu);
    }

    #[test]
    fn multitouch_lift_and_settings_menu_suppress_spurious_swipes() {
        let mut tracker = TouchpadTracker::new();
        let t0 = Instant::now();

        let two = parse_report(
            Sony::DualSense,
            &ds_usb_report(Some((1, 400, 500)), Some((2, 1200, 500))),
            false,
        );
        assert_eq!(tracker.update(TouchpadMode::Full, &two, false, false, false, t0).pulse_buttons, 0);

        let one_moved = parse_report(Sony::DualSense, &ds_usb_report(Some((1, 1500, 500)), None), false);
        assert_eq!(
            tracker
                .update(TouchpadMode::Full, &one_moved, false, false, false, t0 + Duration::from_millis(40))
                .pulse_buttons,
            0
        );

        let out_menu = tracker.update(TouchpadMode::Split, &one_moved, true, false, true, t0 + Duration::from_millis(60));
        assert!(out_menu.clear_pulse);
        assert!(!out_menu.click_as_menu);
        assert_eq!(out_menu.pulse_buttons, 0);
        assert_eq!(out_menu.map_pan, [0.0, 0.0]);
        assert_eq!(out_menu.map_zoom, 0);
    }
}
