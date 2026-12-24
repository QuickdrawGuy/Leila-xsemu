use crate::{
    config::Config,
    download, engine, engine_ini, latewarp, launch,
    system::{self, Specs},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Feature {
    RtQuality,
    RayReconstruction,
    FrameWarp,
    RayRegen,
    Foveation,
    UltraQuality,
}
use Feature::*;

const PICTURE: [(Feature, &str, &str); 5] = [
    (RtQuality, "rt_quality", "LEILA_RT_QUALITY"),
    (RayReconstruction, "ray_reconstruction", "LEILA_RAY_RECONSTRUCTION"),
    (FrameWarp, "frame_warp", "LEILA_FRAME_WARP"),
    (RayRegen, "fsr_ray_regeneration", "LEILA_FSR_RAY_REGEN"),
    (Foveation, "foveation", "LEILA_FOVEATION"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    Default,
    Nvidia,
    Amd,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Preset(Preset),
    Toggle(Feature, bool),
}

type Selection = BTreeSet<Feature>;
type Blocked = BTreeMap<Feature, &'static str>;

#[derive(Serialize)]
pub struct Panel {
    enabled: Selection,
    blocked: Blocked,
    presets: BTreeMap<Preset, Selection>,
    current: Option<Preset>,
}

#[derive(Default)]
struct Support {
    device: system::Features,
    warp: bool,
    denoiser: bool,
    dlss_ready: bool,
}

fn streamline(cfg: &Config, specs: &Specs) -> bool {
    let rtx = specs.gpu.as_ref().and_then(system::rtx_series);
    launch::wants_dlss(cfg, specs)
        && cfg.options.frame_gen == "dlss"
        && (rtx == Some(3) || (rtx >= Some(4) && cfg.options.frame_pacing != "leila"))
}

impl Support {
    fn detect(cfg: &Config, specs: &Specs, preparing: bool) -> Self {
        let gpu = specs.gpu.as_ref();
        Self {
            device: system::features(specs),
            warp: (preparing || cfg.managed_picture.contains(&FrameWarp))
                && gpu.is_some_and(|g| g.vendor == "NVIDIA")
                && latewarp::ready(cfg, specs, preparing),
            denoiser: gpu.is_some_and(|g| g.vendor == "AMD") && engine::fsr_regeneration_ready(&cfg.install_dir),
            dlss_ready: preparing
                || (launch::upscaler(cfg, specs) == "dlss" && download::ray_reconstruction_ready(&cfg.nvidia_dir())),
        }
    }

    fn blocked(&self, cfg: &Config, specs: &Specs) -> Blocked {
        let mut b = Blocked::new();
        let o = &cfg.options;
        let gpu = specs.gpu.as_ref();
        let rtx = gpu.and_then(system::rtx_series);
        let dlss = launch::wants_dlss(cfg, specs);
        let streamline = streamline(cfg, specs);
        for f in [RtQuality, RayReconstruction] {
            if rtx.is_none() {
                b.insert(f, "rtx");
            } else if !dlss || !self.dlss_ready {
                b.insert(f, "dlss");
            }
        }
        if !gpu.is_some_and(|g| g.vendor == "NVIDIA") {
            b.insert(FrameWarp, "nvidia");
        } else if !self.warp {
            b.insert(FrameWarp, "warpDll");
        } else if o.upscaler == "off" {
            b.insert(FrameWarp, "upscaler");
        } else if streamline {
            b.insert(FrameWarp, "streamline");
        }

        if !gpu.is_some_and(|g| {
            g.vendor == "AMD" && matches!(system::number_after(&g.name.to_uppercase(), "RX"), Some(9000..=9999))
        }) {
            b.insert(RayRegen, "rx9000");
        } else if !self.denoiser {
            b.insert(RayRegen, "amdDll");
        }

        if o.upscaler == "off" {
            b.insert(UltraQuality, "upscaler");
        }
        if !matches!(launch::resolution(&o.resolution), "3440x1440" | "5120x1440") {
            b.insert(Foveation, "wide");
        } else if !self.device.vrs {
            b.insert(Foveation, "vrs");
        } else if o.upscaler == "off" || o.dlss == "dlaa" {
            b.insert(Foveation, "belowNative");
        }
        b
    }
}

fn selected(ini: &str, key: &str) -> bool {
    matches!(engine_ini::value_in(ini, key).as_deref(), Some("on" | "1" | "true" | "yes" | "path-traced-like"))
}

impl Panel {
    fn new(cfg: &Config, specs: &Specs, ini: &str, support: Support) -> Self {
        let blocked = support.blocked(cfg, specs);
        let o = &cfg.options;
        let mut enabled = Selection::new();
        for (f, key, _) in PICTURE {
            if selected(ini, key) {
                enabled.insert(f);
            }
        }
        if o.dlss == "ultraquality" {
            enabled.insert(UltraQuality);
        }
        let mut presets = BTreeMap::new();
        presets.insert(Preset::Default, Selection::new());
        if !blocked.contains_key(&RtQuality) && !blocked.contains_key(&RayReconstruction) {
            let mut best = Selection::from([RtQuality, RayReconstruction]);
            if !blocked.contains_key(&FrameWarp) {
                best.insert(FrameWarp);
            }
            presets.insert(Preset::Nvidia, best);
        }
        if !blocked.contains_key(&RayRegen) {
            presets.insert(Preset::Amd, Selection::from([RayRegen]));
        }
        let extras: Selection = enabled.iter().copied().filter(|&f| f != UltraQuality).collect();
        let current = presets.iter().find_map(|(&p, values)| (*values == extras).then_some(p));
        Self { enabled, blocked, presets, current }
    }

    fn apply(&self, cfg: &mut Config, change: Change) -> Result<(), String> {
        let mut next = self.enabled.clone();
        let mut o = cfg.options.clone();
        match change {
            Change::Preset(p) => {
                next = self.presets.get(&p).ok_or("Preset unavailable on this PC.")?.clone();
                next.extend(self.enabled.get(&UltraQuality));
            }
            Change::Toggle(f, on) => {
                if on && self.blocked.contains_key(&f) {
                    return Err("Enhancement unavailable on this PC.".into());
                }
                if on {
                    next.insert(f);
                } else {
                    next.remove(&f);
                }
                if f == RtQuality && on {
                    next.insert(RayReconstruction);
                }
                if f == RayReconstruction && !on {
                    next.remove(&RtQuality);
                }
            }
        }
        if next.contains(&UltraQuality) {
            o.dlss = "ultraquality".into();
        } else if o.dlss == "ultraquality" {
            o.dlss = "console".into();
        }
        o.validate()?;
        let mut edits = Vec::new();
        for (f, key, _) in PICTURE {
            let on = next.contains(&f);
            if on == self.enabled.contains(&f) {
                continue;
            }
            let value = if !on {
                "off"
            } else if f == RtQuality {
                "Path-traced-like"
            } else {
                "on"
            };
            edits.push(("picture", key, value.into()));
            if on {
                cfg.managed_picture.insert(f);
            } else {
                cfg.managed_picture.remove(&f);
            }
        }
        if !edits.is_empty() {
            engine_ini::write(&cfg.data_dir(), &edits)?;
        }
        cfg.set_options(o);
        Ok(())
    }
}

const LOOK: [Feature; 4] = [RtQuality, RayReconstruction, RayRegen, Foveation];

pub fn look(cfg: &Config) -> BTreeSet<Feature> {
    let ini = engine_ini::read(&cfg.data_dir()).unwrap_or_default();
    PICTURE.into_iter().filter(|(f, key, _)| LOOK.contains(f) && selected(&ini, key)).map(|(f, ..)| f).collect()
}

pub fn set_look(cfg: &mut Config, want: &BTreeSet<Feature>) -> Result<(), String> {
    let now = look(cfg);
    let mut edits = Vec::new();
    for (f, key, _) in PICTURE {
        if !LOOK.contains(&f) || now.contains(&f) == want.contains(&f) {
            continue;
        }
        let value = match (want.contains(&f), f) {
            (false, _) => "off",
            (true, RtQuality) => "Path-traced-like",
            _ => "on",
        };
        edits.push(("picture", key, value.into()));
        if want.contains(&f) {
            cfg.managed_picture.insert(f);
        } else {
            cfg.managed_picture.remove(&f);
        }
    }
    if edits.is_empty() { Ok(()) } else { engine_ini::write(&cfg.data_dir(), &edits) }
}

pub fn panel(cfg: &Config, specs: &Specs) -> Result<Panel, String> {
    let ini = engine_ini::read(&cfg.data_dir())?;
    Ok(Panel::new(cfg, specs, &ini, Support::detect(cfg, specs, true)))
}

pub fn change(cfg: &mut Config, specs: &Specs, action: Change) -> Result<(), String> {
    panel(cfg, specs)?.apply(cfg, action)
}

pub fn switches(cfg: &Config, specs: &Specs) -> Vec<(String, String)> {
    if cfg.managed_picture.is_empty() {
        return Vec::new();
    }
    let blocked = Support::detect(cfg, specs, false).blocked(cfg, specs);
    let mut flags = opt_in_flags(cfg, &blocked);
    if flags.iter().any(|(k, v)| k == "LEILA_RAY_RECONSTRUCTION" && v == "1") {
        flags.extend(CLEAN_LIGHT.iter().map(|k| (k.to_string(), "1".to_string())));
    }
    flags
}

const CLEAN_LIGHT: [&str; 6] = [
    "LEILA_RR_PASS_MATCH",
    "LEILA_RR_GUIDE_DECODE",
    "LEILA_RR_GLASS_MASK",
    "LEILA_DLSS_SANITIZE",
    "LEILA_RR_REACTIVE_FALLBACK",
    "LEILA_ALPHA_RESOLVE_GRID",
];

fn opt_in_flags(cfg: &Config, blocked: &Blocked) -> Vec<(String, String)> {
    let mut flags = Vec::new();
    if !cfg.managed_picture.is_empty() {
        let ini = engine_ini::read(&cfg.data_dir()).unwrap_or_default();
        flags.extend(
            PICTURE
                .into_iter()
                .filter(|(f, key, _)| cfg.managed_picture.contains(f) && selected(&ini, key))
                .map(|(f, _, flag)| (flag.into(), if blocked.contains_key(&f) { "0" } else { "1" }.into())),
        );
    }
    flags
}

#[cfg(test)]
mod tests;
