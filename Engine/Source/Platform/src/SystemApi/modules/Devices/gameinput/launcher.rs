use std::{
    collections::HashMap,
    fmt::Write,
    time::{Duration, Instant},
};

use windows_sys::Win32::UI::Input::{
    KeyboardAndMouse::GetAsyncKeyState,
    XboxController::{XINPUT_STATE, XInputGetState},
};

use super::{
    PadState, host, mouse, playstation,
    remap::{self, Family, Input, UsbId},
    sdl,
};

pub(super) struct DeviceInfo {
    pub id: String,
    pub family: Family,
    pub name: String,
    pub usb: Option<UsbId>,
    pub backend: &'static str,
    pub buttons: u16,
    pub axes: u16,
    pub hats: u16,
}

impl DeviceInfo {
    fn json(&self) -> String {
        let (vid, pid) = self.usb.map_or_else(
            || ("null".into(), "null".into()),
            |(v, p)| (format!("\"{v:04x}\""), format!("\"{p:04x}\"")),
        );
        format!(
            r#"{{"id":{},"family":"{}","name":{},"vid":{vid},"pid":{pid},"backend":"{}","button_count":{},"axis_count":{},"hat_count":{}}}"#,
            string(&self.id),
            self.family.name(),
            string(&self.name),
            self.backend,
            self.buttons,
            self.axes,
            self.hats,
        )
    }
}

pub(super) struct Sample {
    pub info: DeviceInfo,
    pub values: Vec<(Input, f32)>,
}

impl Sample {
    pub(super) fn push(&mut self, input: Input, value: Option<f32>) {
        if let Some(value) = value {
            self.values.push((input, value));
        }
    }

    fn from_native(info: DeviceInfo, state: PadState, capture: bool) -> Self {
        let values = if capture {
            (0..remap::COUNT)
                .map(|i| (Input::Standard(i), remap::standard_value(state, i)))
                .collect()
        } else {
            Vec::new()
        };
        Self { info, values }
    }
}

struct Native {
    usb: [Option<Option<UsbId>>; super::PADS],
    sony: Vec<(u64, PadState)>,
}

impl Native {
    fn new() -> Self {
        Self {
            usb: [None; super::PADS],
            sony: Vec::new(),
        }
    }

    fn samples(&mut self, capture: bool) -> Vec<Sample> {
        let mut out = Vec::new();
        for (i, id) in self.usb.iter_mut().enumerate() {
            let mut state = XINPUT_STATE::default();
            if unsafe { XInputGetState(i as u32, &mut state) } != 0 {
                *id = None;
                continue;
            }
            let usb = *id.get_or_insert_with(|| host::xinput_usb(i as u32));
            out.push(Sample::from_native(
                DeviceInfo {
                    id: format!("xinput:{i}"),
                    family: Family::Xbox,
                    name: format!("XInput controller {}", i + 1),
                    usb,
                    backend: "xinput",
                    buttons: 14,
                    axes: 6,
                    hats: 0,
                },
                host::convert(&state.Gamepad),
                capture,
            ));
        }
        if playstation::mode() != playstation::Mode::Off {
            playstation::pads_into(&mut self.sony);
            for &(id, state) in &self.sony {
                let (name, usb) =
                    playstation::identity(id).unwrap_or(("PlayStation controller", None));
                out.push(Sample::from_native(
                    DeviceInfo {
                        id: format!("playstation_hid:{id}"),
                        family: Family::PlayStation,
                        name: name.into(),
                        usb,
                        backend: "playstation_hid",
                        buttons: 14,
                        axes: 6,
                        hats: 0,
                    },
                    state,
                    capture,
                ));
            }
        }
        out
    }
}

enum Probe {
    Sdl(sdl::Probe),
    Native(Native),
}

impl Probe {
    fn start() -> Self {
        match sdl::Probe::start() {
            Ok(probe) => Self::Sdl(probe),
            Err(_) => Self::Native(Native::new()),
        }
    }

    fn samples(&mut self, capture: bool) -> Vec<Sample> {
        match self {
            Self::Sdl(sdl) => sdl.samples(capture),
            Self::Native(native) => native.samples(capture),
        }
    }
}

pub fn list_devices() -> String {
    let mut probe = Probe::start();
    let mut samples = probe.samples(false);
    if matches!(probe, Probe::Native(_)) {
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(250)
            && !samples.iter().any(|p| p.info.family == Family::PlayStation)
        {
            std::thread::sleep(Duration::from_millis(10));
            samples = probe.samples(false);
        }
    }
    let devices = samples
        .iter()
        .map(|p| p.info.json())
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"version":1,"devices":[{devices}]}}"#)
}

const THRESHOLD: f32 = 0.55;
const NEUTRAL: f32 = 0.30;

#[derive(Clone, Copy)]
struct Edge {
    origin: f32,
    armed: bool,
}

impl Edge {
    fn new(channel: Input, value: f32) -> Self {
        let origin = if matches!(channel, Input::RawAxis(_)) {
            value
        } else {
            0.0
        };
        Self {
            origin,
            armed: (value - origin).abs() <= NEUTRAL,
        }
    }

    fn update(&mut self, value: f32) -> Option<bool> {
        let delta = value - self.origin;
        if delta.abs() <= NEUTRAL {
            self.armed = true;
        }
        if self.armed && delta.abs() >= THRESHOLD {
            self.armed = false;
            Some(delta.is_sign_positive())
        } else {
            None
        }
    }
}

fn input_name(channel: Input) -> (&'static str, String) {
    match channel {
        Input::Standard(i) if i < remap::BUTTONS.len() => ("button", remap::name(i).into()),
        Input::Standard(i) if i < remap::BUTTONS.len() + 4 => ("axis", remap::name(i).into()),
        Input::Standard(i) => ("trigger", remap::name(i).into()),
        Input::SdlButton(i) => ("button", format!("sdl_button.{i}")),
        Input::RawButton(i) => ("button", format!("raw_button.{i}")),
        Input::RawAxis(i) => ("axis", format!("raw_axis.{i}")),
        Input::RawHat(i, m) => {
            let direction = remap::HATS.iter().find(|&&(_, mask)| mask == m).unwrap().0;
            ("hat", format!("raw_hat.{i}.{direction}"))
        }
    }
}

fn keys() -> [bool; 256] {
    std::array::from_fn(|vk| {
        vk > 0
            && !matches!(vk, 7 | 0x10..=0x12 | 0xff)
            && unsafe { GetAsyncKeyState(vk as i32) } < 0
    })
}

pub fn capture(timeout_ms: u64) -> String {
    let started = Instant::now();
    if timeout_ms == 0 {
        return r#"{"version":1,"input":null}"#.into();
    }
    let mut previous = keys();
    let mut edges = HashMap::<String, HashMap<Input, Edge>>::new();
    let timeout = Duration::from_millis(timeout_ms);
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut probe = Probe::start();
        while started.elapsed() < timeout {
            if send.send(probe.samples(true)).is_err() {
                break;
            }
            std::thread::sleep(
                Duration::from_millis(8).min(timeout.saturating_sub(started.elapsed())),
            );
        }
    });
    while started.elapsed() < timeout {
        let next = keys();
        for (vk, (&was, &pressed)) in previous.iter().zip(&next).enumerate() {
            if pressed && !was {
                let key = mouse::vk_name(vk as u8);
                let kind = if matches!(vk, 1 | 2 | 4..=6) {
                    "mouse_button"
                } else {
                    "key"
                };
                return format!(
                    r#"{{"version":1,"input":{{"kind":"{kind}","source":{},"vk":{vk}}}}}"#,
                    string(&key)
                );
            }
        }
        previous = next;
        if let Ok(samples) = receive.try_recv() {
            edges.retain(|id, _| samples.iter().any(|s| s.info.id == *id));
            for sample in samples {
                let state = edges.entry(sample.info.id.clone()).or_default();
                for (input, value) in sample.values {
                    let Some(positive) = state
                        .entry(input)
                        .or_insert_with(|| Edge::new(input, value))
                        .update(value)
                    else {
                        continue;
                    };
                    let (kind, source) = input_name(input);
                    let direction = if kind == "axis" {
                        if positive {
                            "\"positive\""
                        } else {
                            "\"negative\""
                        }
                    } else {
                        "null"
                    };
                    return format!(
                        r#"{{"version":1,"input":{{"kind":"{kind}","source":{},"direction":{direction},"value":{value},"device":{}}}}}"#,
                        string(&source),
                        sample.info.json(),
                    );
                }
            }
        }
        std::thread::sleep(Duration::from_millis(8).min(timeout.saturating_sub(started.elapsed())));
    }
    r#"{"version":1,"input":null}"#.into()
}

fn keys_json(text: &str) -> String {
    if text.eq_ignore_ascii_case("none") || text.is_empty() {
        return "[]".into();
    }
    format!(
        "[{}]",
        text.split(',')
            .map(|key| string(key.trim()))
            .collect::<Vec<_>>()
            .join(",")
    )
}

pub fn actions() -> String {
    let pad = (0..remap::COUNT).map(|i| {
        let id = remap::name(i);
        let (kind, ps) = if i < remap::BUTTONS.len() {
            ("button", remap::BUTTONS[i].2)
        } else {
            let axis = i - remap::BUTTONS.len();
            (if axis < 4 { "axis" } else { "trigger" }, remap::AXES[axis].1)
        };
        format!(
            r#"{{"id":"{id}","kind":"{kind}","defaults":{{"xbox":"{id}","playstation":"{id}","generic":"{id}","raw":null}},"playstation_label":{}}}"#,
            string(ps),
        )
    }).collect::<Vec<_>>().join(",");
    let keyboard = mouse::CONTROLS.iter().map(|m| (m.key, m.aliases, m.label, m.default_text))
        .chain([
            ("melee", &[][..], "Additional melee (X)", "none"),
            ("confirm", &[][..], "Confirm (A)", "ENTER"),
            ("cancel", &[][..], "Cancel (B)", "BACKSPACE"),
            ("pause", &[][..], "Additional pause (Menu)", "P"),
            ("map", &[][..], "Map (Menu)", "M"),
        ]).map(|(key, aliases, label, modern)| {
            let aliases = aliases.iter().map(|s| string(s)).collect::<Vec<_>>().join(",");
            let classic = mouse::classic_binding(key).unwrap_or(modern);
            format!(
                r#"{{"id":"{key}","label":{},"aliases":[{aliases}],"defaults":{{"modern":{},"classic":{}}}}}"#,
                string(label), keys_json(modern), keys_json(classic),
            )
        }).collect::<Vec<_>>().join(",");
    let absolute = |path: std::path::PathBuf| std::path::absolute(&path).unwrap_or(path);
    format!(
        r#"{{"version":1,"controls_file":{},"controller_file":{},"pad_actions":[{pad}],"keyboard_actions":[{keyboard}]}}"#,
        string(&absolute(mouse::controls_path()).to_string_lossy()),
        string(&absolute(remap::path()).to_string_lossy()),
    )
}

fn string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0'..='\u{1f}' => {
                write!(out, "\\u{:04x}", c as u32).unwrap();
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_neutral_then_an_edge() {
        let channel = Input::Standard(remap::BUTTONS.len());
        let mut edge = Edge::new(channel, 0.75);
        assert_eq!(edge.update(0.9), None);
        assert_eq!(edge.update(0.0), None);
        assert_eq!(edge.update(-0.4), None);
        assert_eq!(edge.update(-0.6), Some(false));
        assert_eq!(edge.update(-0.7), None);
    }

    #[test]
    fn raw_capture_detects_movement_from_an_end_stop() {
        let mut edge = Edge::new(Input::RawAxis(0), -1.0);
        assert_eq!(edge.update(-1.0), None);
        assert_eq!(edge.update(-0.25), Some(true));
    }

    #[test]
    fn json_escapes_paths_and_device_names() {
        assert_eq!(
            string("D:\\a\"b\n\t\u{0}\u{03a9}"),
            "\"D:\\\\a\\\"b\\u000a\\u0009\\u0000\u{03a9}\""
        );
    }
}
