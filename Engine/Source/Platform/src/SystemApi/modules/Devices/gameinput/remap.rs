use std::{collections::HashMap, io::Read, path::PathBuf, sync::LazyLock};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y, mouse,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Family {
    Xbox,
    PlayStation,
    Generic,
}

impl Family {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::Generic => "generic",
        }
    }
}

pub(super) type UsbId = (u16, u16);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Input {
    Standard(usize),
    SdlButton(u8),
    RawButton(u8),
    RawAxis(u8),
    RawHat(u8, u8),
}

pub(super) const BUTTONS: [(&str, u32, &str, i32); 14] = [
    ("a", A, "Cross", 0),
    ("b", B, "Circle", 1),
    ("x", X, "Square", 2),
    ("y", Y, "Triangle", 3),
    ("view", VIEW, "Create / Share", 4),
    ("menu", MENU, "Options", 6),
    ("ls", LEFT_STICK, "L3", 7),
    ("rs", RIGHT_STICK, "R3", 8),
    ("lb", LEFT_SHOULDER, "L1", 9),
    ("rb", RIGHT_SHOULDER, "R1", 10),
    ("dpad_up", UP, "D-pad Up", 11),
    ("dpad_down", DOWN, "D-pad Down", 12),
    ("dpad_left", LEFT, "D-pad Left", 13),
    ("dpad_right", RIGHT, "D-pad Right", 14),
];
pub(super) const AXES: [(&str, &str); 6] = [
    ("lx", "Left Stick X"),
    ("ly", "Left Stick Y"),
    ("rx", "Right Stick X"),
    ("ry", "Right Stick Y"),
    ("lt", "L2"),
    ("rt", "R2"),
];
const AXIS: usize = BUTTONS.len();
const TRIGGER: usize = AXIS + 4;
pub(super) const COUNT: usize = AXIS + AXES.len();
pub(super) const HATS: [(&str, u8); 4] = [("up", 1), ("right", 2), ("down", 4), ("left", 8)];

pub(super) fn name(index: usize) -> &'static str {
    if index < AXIS {
        BUTTONS[index].0
    } else {
        AXES[index - AXIS].0
    }
}

pub(super) fn standard_value(pad: PadState, index: usize) -> f32 {
    if index < AXIS {
        return u8::from(pad.buttons & BUTTONS[index].1 != 0) as f32;
    }
    [
        pad.left_x,
        pad.left_y,
        pad.right_x,
        pad.right_y,
        pad.left_trigger,
        pad.right_trigger,
    ][index - AXIS]
}

fn set(pad: &mut PadState, index: usize, value: f32) {
    if index < AXIS {
        let bit = BUTTONS[index].1;
        pad.buttons = (pad.buttons & !bit) | if value >= 0.5 { bit } else { 0 };
        return;
    }
    let field = match index - AXIS {
        0 => &mut pad.left_x,
        1 => &mut pad.left_y,
        2 => &mut pad.right_x,
        3 => &mut pad.right_y,
        4 => &mut pad.left_trigger,
        _ => &mut pad.right_trigger,
    };
    *field = value.clamp(if index < TRIGGER { -1.0 } else { 0.0 }, 1.0);
}

impl Input {
    fn parse(word: &str) -> Option<Self> {
        if let Some(i) = (0..COUNT).find(|&i| name(i) == word) {
            return Some(Self::Standard(i));
        }
        let (kind, index) = word.split_once('.')?;
        if kind == "raw_hat" {
            let (index, direction) = index.split_once('.')?;
            let (_, bit) = HATS.iter().find(|&&(name, _)| name == direction)?;
            return Some(Self::RawHat(index.parse().ok()?, *bit));
        }
        let index = index.parse().ok()?;
        match kind {
            "sdl_button" if index < 26 => Some(Self::SdlButton(index)),
            "raw_button" => Some(Self::RawButton(index)),
            "raw_axis" => Some(Self::RawAxis(index)),
            _ => None,
        }
    }

    fn signed(self) -> bool {
        matches!(self, Self::Standard(i) if (AXIS..TRIGGER).contains(&i))
            || matches!(self, Self::RawAxis(_))
    }
}

#[derive(Clone, Copy)]
struct Term {
    input: Input,
    invert: bool,
    full_range: bool,
    half: Option<bool>,
}

impl Term {
    fn parse(word: &str) -> Option<Self> {
        let (word, full_range) = word.strip_prefix('~').map_or((word, false), |s| (s, true));
        let (word, invert) = word.strip_prefix('!').map_or((word, false), |s| (s, true));
        let (word, half) = if let Some(s) = word.strip_suffix('+') {
            (s, Some(true))
        } else if let Some(s) = word.strip_suffix('-') {
            (s, Some(false))
        } else {
            (word, None)
        };
        let input = Input::parse(word)?;
        if invert && !input.signed() && !matches!(input, Input::Standard(i) if i >= TRIGGER) {
            return None;
        }
        if full_range && !input.signed() {
            return None;
        }
        Some(Self {
            input,
            invert,
            full_range,
            half,
        })
    }

    fn value(self, mut value: f32, signed_target: bool) -> f32 {
        if self.invert {
            value = if self.input.signed() {
                -value
            } else {
                1.0 - value
            };
        }
        if self.full_range {
            value = (value + 1.0) * 0.5;
        }
        if let Some(positive) = self.half {
            value = if self.input.signed() && !self.full_range {
                if positive {
                    value.max(0.0)
                } else {
                    (-value).max(0.0)
                }
            } else {
                value
            };
            return if signed_target && !positive {
                -value
            } else {
                value
            };
        }
        if signed_target { value } else { value.max(0.0) }
    }
}

type Profile = [Option<Vec<Term>>; COUNT];

#[derive(Default)]
pub(super) struct Config {
    families: HashMap<Family, Profile>,
    devices: HashMap<UsbId, Profile>,
}

#[derive(Default)]
pub(super) struct Routes<'a> {
    family: Option<&'a Profile>,
    device: Option<&'a Profile>,
}

impl Routes<'_> {
    pub(super) fn active(&self) -> bool {
        self.family.is_some() || self.device.is_some()
    }

    pub(super) fn apply(
        &self,
        baseline: PadState,
        mut read: impl FnMut(Input) -> Option<f32>,
    ) -> PadState {
        if !self.active() {
            return baseline;
        }
        let mut out = baseline;
        for i in 0..COUNT {
            let Some(terms) = self
                .device
                .and_then(|m| m[i].as_ref())
                .or_else(|| self.family.and_then(|m| m[i].as_ref()))
            else {
                continue;
            };
            let signed = (AXIS..TRIGGER).contains(&i);
            let mut positive = 0.0f32;
            let mut negative = 0.0f32;
            for &term in terms {
                if let Some(v) = read(term.input) {
                    let mapped = term.value(v, signed);
                    positive = positive.max(mapped);
                    negative = negative.min(mapped);
                }
            }
            set(&mut out, i, positive + negative);
        }
        out
    }

    pub(super) fn standard(&self, state: PadState) -> PadState {
        self.apply(state, |input| match input {
            Input::Standard(i) => Some(standard_value(state, i)),
            _ => None,
        })
    }
}

impl Config {
    pub(super) fn enabled(&self) -> bool {
        !self.families.is_empty() || !self.devices.is_empty()
    }

    pub(super) fn for_pad(&self, family: Family, id: Option<UsbId>) -> Routes<'_> {
        Routes {
            family: self.families.get(&family),
            device: id.and_then(|id| self.devices.get(&id)),
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        let mut config = Self::default();
        let mut profile: Option<&mut Profile> = None;
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let err = |why: &str| format!("line {}: {why}", i + 1);
            let line = line
                .split(['#', ';'])
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if line.is_empty() {
                continue;
            }
            if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                profile = Some(match section {
                    "xbox" => config.families.entry(Family::Xbox).or_default(),
                    "playstation" => config.families.entry(Family::PlayStation).or_default(),
                    "generic" => config.families.entry(Family::Generic).or_default(),
                    _ => {
                        let id = section
                            .strip_prefix("device ")
                            .and_then(usb_id)
                            .ok_or_else(|| err("expected a family or [device vvvv:pppp]"))?;
                        config.devices.entry(id).or_default()
                    }
                });
                continue;
            }
            let profile = profile
                .as_deref_mut()
                .ok_or_else(|| err("mapping outside a section"))?;
            let (target, sources) = line
                .split_once('=')
                .ok_or_else(|| err("expected output = input"))?;
            let index = (0..COUNT)
                .find(|&i| name(i) == target.trim())
                .ok_or_else(|| err("unknown Xbox-layout output"))?;
            if profile[index].is_some() {
                return Err(err("duplicate output in section"));
            }
            let sources = sources.trim();
            let terms = if sources == "none" {
                Vec::new()
            } else {
                sources
                    .split(',')
                    .map(|word| Term::parse(word.trim()).ok_or_else(|| err("invalid input")))
                    .collect::<Result<Vec<_>, _>>()?
            };
            profile[index] = Some(terms);
        }
        config.families.retain(|_, p| p.iter().any(Option::is_some));
        config.devices.retain(|_, p| p.iter().any(Option::is_some));
        Ok(config)
    }
}

fn usb_id(text: &str) -> Option<UsbId> {
    let (vid, pid) = text.split_once(':')?;
    if vid.len() != 4 || pid.len() != 4 {
        return None;
    }
    let pair = (
        u16::from_str_radix(vid, 16).ok()?,
        u16::from_str_radix(pid, 16).ok()?,
    );
    (pair.0 != 0 && pair.1 != 0).then_some(pair)
}

pub(super) fn path() -> PathBuf {
    mouse::controls_path().with_file_name("controller-remaps.ini")
}

const MAX_FILE: u64 = 256 * 1024;

fn load(path: &std::path::Path) -> Result<Config, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("file exceeds 256 KiB".into());
    }
    Config::parse(&mouse::decode_controls(&bytes))
}

pub(super) fn config() -> &'static Config {
    static CONFIG: LazyLock<Config> = LazyLock::new(|| {
        let path = path();
        load(&path).unwrap_or_else(|why| {
            tracing::warn!(file = %path.display(), %why, "controller mappings ignored");
            Config::default()
        })
    });
    &CONFIG
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_preserves_every_bit_of_unmapped_state() {
        let pad = PadState {
            buttons: 0x8000_0000 | A,
            left_x: -0.0,
            left_trigger: 0.21,
            ..Default::default()
        };
        let parsed = Config::parse("; comment\n[xbox]\n").unwrap();
        assert!(!parsed.enabled());
        let next = parsed.for_pad(Family::Xbox, None).standard(pad);
        assert_eq!(next, pad);
        assert_eq!(next.left_x.to_bits(), pad.left_x.to_bits());
    }

    #[test]
    fn swaps_inverts_and_maps_triggers_in_both_directions() {
        let c = Config::parse("[xbox]\nlx=rx\nrx=!lx\na=lt\nlt=a\nry=b-,y+\nview=none").unwrap();
        let pad = PadState {
            buttons: A | B | VIEW,
            left_x: 0.25,
            right_x: -0.8,
            left_trigger: 0.7,
            ..Default::default()
        };
        let next = c.for_pad(Family::Xbox, None).standard(pad);
        assert_eq!(next.buttons, A | B);
        assert_eq!(
            (next.left_x, next.right_x, next.left_trigger, next.right_y),
            (-0.8, -0.25, 1.0, -1.0)
        );
    }

    #[test]
    fn device_overrides_one_output_and_inherits_the_family() {
        let c = Config::parse("[playstation]\na=b\nb=a\n[device 054C:0CE6]\na=x").unwrap();
        let pad = PadState {
            buttons: A | X,
            ..Default::default()
        };
        assert_eq!(
            c.for_pad(Family::PlayStation, Some((0x54c, 0xce6)))
                .standard(pad)
                .buttons,
            A | B | X
        );
        assert_eq!(
            c.for_pad(Family::PlayStation, Some((0x54c, 0xdf2)))
                .standard(pad)
                .buttons,
            B | X
        );
    }

    #[test]
    fn raw_inputs_and_missing_channels() {
        let c = Config::parse("[generic]\na=raw_button.17\nlx=raw_axis.2\nlt=raw_axis.3-\nrt=~!raw_axis.3\ndpad_up=raw_hat.0.up").unwrap();
        let out =
            c.for_pad(Family::Generic, None)
                .apply(PadState::default(), |input| match input {
                    Input::RawButton(17) | Input::RawHat(0, 1) => Some(1.0),
                    Input::RawAxis(3) => Some(-0.75),
                    _ => None,
                });
        assert_eq!(out.buttons, A | UP);
        assert_eq!(
            (out.left_x, out.left_trigger, out.right_trigger),
            (0.0, 0.75, 0.875)
        );
    }

    #[test]
    fn invalid_file_discards_even_earlier_valid_mappings() {
        let path =
            std::env::temp_dir().join(format!("leila-invalid-pad-map-{}.ini", std::process::id()));
        std::fs::write(&path, "[xbox]\na=b\nb=raw_axis.999").unwrap();
        let result = load(&path);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_err());
        assert!(!result.unwrap_or_default().enabled());
        assert!(Config::parse("[xbox]\na=b\na=x").is_err());
    }
}
