use crate::best::{self, Wish};
use crate::config::{Config, Options};
use crate::presets;
use crate::system::{Specs, Storage};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

fn default_true() -> bool { true }
fn is_false(v: &bool) -> bool { !*v }

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pc {
    pub laptop: bool,
    pub low_power: bool,
    pub gpu: String,
    pub vram: u32,
    pub cpu: String,
    pub ram: u32,
    #[serde(default)]
    pub weak_cpu: bool,
    #[serde(default)]
    pub focus: Focus,
    #[serde(default)]
    pub small_page_file: bool,
    #[serde(default)]
    pub integrated: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(default = "default_true")]
    pub avx2: bool,
    #[serde(default = "default_true")]
    pub avx512: bool,
    #[serde(default)]
    pub storage: Storage,
    #[serde(default)]
    pub cache_storage: Storage,
    #[serde(default)]
    pub legacy: bool,
    #[serde(default)]
    pub no_barriers: bool,
    #[serde(default)]
    pub handheld: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Card {
    group: String,
    name: String,
    vendor: String,
    vram: u32,
    laptop: bool,
    band: String,
    #[serde(default, skip_serializing_if = "is_false")]
    shared: bool,
    #[serde(default, skip_serializing)]
    handheld: bool,
    #[serde(default, skip_serializing, deserialize_with = "parse_device_ids")]
    device_ids: Vec<u32>,
    #[serde(default, skip_serializing)]
    cpu_hints: Vec<String>,
    #[serde(default, skip_serializing)]
    fixes: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Focus {
    Performance,
    #[default]
    Balanced,
    Quality,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cpu {
    id: String,
    title: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Memory {
    gb: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    cards: Vec<Card>,
    cpu: Vec<Cpu>,
    memory: Vec<Memory>,
}

fn parse(data: &str) -> Option<Catalog> {
    let c: Catalog = serde_json::from_str(data).ok()?;
    let mut keys = HashSet::new();
    if c.cards.len() > 512 || ![false, true].iter().all(|l| c.cards.iter().any(|g| g.laptop == *l && g.name == "Other")) {
        return None;
    }
    for g in &c.cards {
        if g.device_ids.len() > 32
            || g.device_ids.iter().any(|&id| id == 0 || id > 0xFFFF)
            || g.device_ids.iter().enumerate().any(|(i, id)| g.device_ids[..i].contains(id))
            || g.cpu_hints.len() > 16
            || g.cpu_hints.iter().any(|h| h.trim().is_empty() || h.len() > 32)
            || (g.shared && g.vendor == "AMD" && g.device_ids.is_empty())
            || g.name.trim().is_empty()
            || g.group.trim().is_empty()
            || !(4..=128).contains(&g.vram)
            || !matches!(g.band.as_str(), "A" | "B" | "C" | "D" | "E")
            || g.fixes.iter().any(|key| !crate::fixes::known(key))
            || !keys.insert((&g.name, g.laptop, g.vram))
        {
            return None;
        }
    }
    let classes = ["older", "six", "six_weak", "quad", "quad4", "modern", "many", "x3d"];
    if c.cpu.len() != classes.len()
        || !classes.iter().all(|id| c.cpu.iter().any(|p| p.id == *id))
        || c.memory.len() != 4
        || ![8, 16, 32, 64].iter().all(|gb| c.memory.iter().any(|m| m.gb == *gb))
    {
        return None;
    }
    Some(c)
}

fn catalog() -> &'static Catalog {
    static DATA: OnceLock<Catalog> = OnceLock::new();
    DATA.get_or_init(|| parse(include_str!("../hardware-presets.json")).expect("built-in PC list"))
}

#[derive(Serialize)]
pub struct Picker {
    cards: &'static [Card],
    cpu: &'static [Cpu],
    memory: &'static [Memory],
    detected: Pc,
}

pub fn picker(specs: &Specs, cfg: &Config) -> Picker {
    let c = catalog();
    Picker { cards: &c.cards, cpu: &c.cpu, memory: &c.memory, detected: detect_for(specs, cfg) }
}

fn parse_device_ids<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u32),
        Text(String),
    }
    Vec::<Id>::deserialize(deserializer)?
        .into_iter()
        .map(|id| match id {
            Id::Number(n) => Ok(n),
            Id::Text(text) => {
                let text = text.trim();
                let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                    u32::from_str_radix(hex, 16)
                } else if text.len() == 4 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
                    u32::from_str_radix(text, 16)
                } else {
                    text.parse::<u32>()
                };
                parsed.map_err(serde::de::Error::custom)
            }
        })
        .collect()
}

fn cpu_class(specs: &Specs) -> &'static str {
    let name = specs.cpu.to_ascii_uppercase();
    let threads = specs.threads.max(1);
    let cores = specs.cores.min(threads).max(1);
    if name.contains("X3D") {
        "x3d"
    } else if specs.avx2 && (threads >= 24 || cores >= 12) {
        "many"
    } else if specs.avx2 && (threads >= 16 || cores >= 8) {
        "modern"
    } else if specs.avx2 && cores == 6 && threads >= 6 {
        if specs.avx2_half || threads <= cores { "six_weak" } else { "six" }
    } else if specs.avx2 && !specs.avx512 && specs.cores == 4 && specs.threads == 8 {
        "quad"
    } else if specs.avx2 && !specs.avx512 && specs.cores == 4 && specs.threads == 4 {
        "quad4"
    } else {
        "older"
    }
}

fn handheld_in<'a>(c: &'a Catalog, specs: &Specs) -> Option<&'a Card> {
    let gpu = specs.gpu.as_ref()?;
    let raw = gpu.name.to_ascii_uppercase();
    if !(gpu.vendor == "AMD" || raw.contains("RADEON") || raw.contains("CUSTOM GPU") || raw.contains("AMD")) {
        return None;
    }
    let compact = raw.replace("(TM)", "").replace("(R)", "").replace([' ', '(', ')', '-'], "");
    let normalized = |s: &str| s.to_ascii_uppercase().replace(' ', "");
    if c.cards.iter().any(|g| !g.handheld && g.name != "Other" && compact.contains(&normalized(&g.name))) {
        return None;
    }
    let cards: Vec<&Card> = c.cards.iter().filter(|g| g.handheld).collect();
    let by_token = |token: &str| cards.iter().copied().find(|g| normalized(&g.name).contains(token));
    let cpu = specs.cpu.to_ascii_uppercase();
    let by_cpu = if cpu.contains("Z2 EXTREME") { by_token("890M") }
        else if cpu.contains("Z1 EXTREME") { by_token("780M") }
        else if cpu.contains("Z2 GO") { by_token("680M") }
        else if cpu.contains("RYZEN Z2") { by_token("780M") }
        else if cpu.contains("RYZEN Z1") { by_token("740M") }
        else if cpu.contains("CUSTOM APU 0405") || cpu.contains("VAN GOGH") || cpu.contains("SEPHIROTH") { by_token("0405") }
        else { None };
    if compact.contains("780M") && by_cpu.is_none() {
        return None;
    }
    let by_gpu = cards.iter().copied().filter(|g| compact.contains(&normalized(&g.name)))
        .max_by_key(|g| g.name.len());
    let by_id = cards.iter().copied().find(|g| g.device_id_known(gpu));
    by_cpu.or(by_gpu).or(by_id)
}

impl Card {
    fn device_id_known(&self, gpu: &crate::system::Gpu) -> bool {
        gpu.device_id != 0 && self.device_ids.contains(&gpu.device_id)
    }
}

pub fn handheld(specs: &Specs) -> bool {
    handheld_in(catalog(), specs).is_some()
}

fn page_file_tight(pf: Option<&crate::system::PageFile>) -> bool {
    let Some(pf) = pf else { return false; };
    !pf.configured || pf.managed || pf.max_mb < 24 * 1024
        || pf.commit_limit_mb.is_some_and(|mb| mb < 24 * 1024)
}

fn is_polaris_id(id: u32) -> bool {
    (0x67C0..=0x67FF).contains(&id) || matches!(id, 0x6981 | 0x6985 | 0x6986 | 0x6987 | 0x699F)
}

fn integrated_gpu(gpu: &crate::system::Gpu) -> bool {
    gpu.integrated
        || crate::system::is_integrated_gpu(&gpu.vendor, &gpu.name, gpu.device_id, gpu.vram_mb)
}

const INTEL_IGPU_ARC_IDS: &[u32] = &[
    0x7D40, 0x7D45, 0x7D55, 0x7D60, 0x7DD5,
    0x6420, 0x64A0, 0x64B0,
    0x7D51, 0x7DD1, 0x7D41, 0x7D67, 0xB640,
    0xB080, 0xB081, 0xB082, 0xB083, 0xB084, 0xB085, 0xB086, 0xB087,
    0xB08F, 0xB090, 0xB0A0, 0xB0A1, 0xB0B0,
    0xFD80, 0xFD81,
];

const INTEL_IGPU_XE_IDS: &[u32] = &[
    0x9A40, 0x9A49, 0x9A59, 0x9A60, 0x9A68, 0x9A70, 0x9A78, 0x9AC0, 0x9AC9, 0x9AD9, 0x9AF8,
    0x4680, 0x4682, 0x4688, 0x468A, 0x468B, 0x4690, 0x4692, 0x4693,
    0x46A0, 0x46A1, 0x46A2, 0x46A3, 0x46A6, 0x46A8, 0x46AA, 0x462A, 0x4626, 0x4628,
    0x46B0, 0x46B1, 0x46B2, 0x46B3, 0x46C0, 0x46C1, 0x46C2, 0x46C3,
    0x46D0, 0x46D1, 0x46D2, 0x46D3, 0x46D4,
    0xA780, 0xA781, 0xA782, 0xA783, 0xA788, 0xA789, 0xA78A, 0xA78B,
    0xA721, 0xA7A1, 0xA7A9, 0xA7AC, 0xA7AD,
    0xA720, 0xA7A0, 0xA7A8, 0xA7AA, 0xA7AB,
    0x4541, 0x4551, 0x4555, 0x4557, 0x4570, 0x4571,
    0x4E51, 0x4E55, 0x4E57, 0x4E61, 0x4E71,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntelI {
    Arc,
    Xe,
}

fn intel_igpu(gpu: &crate::system::Gpu, cpu: &str) -> Option<IntelI> {
    if gpu.vendor != "Intel" || gpu.vram_mb >= 1024 { return None; }
    let raw = gpu.name.to_ascii_uppercase();
    let name: String = raw.replace("(TM)", "").replace("(R)", "")
        .chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if name.contains("ARCA") || name.contains("ARCB") || name.contains("MAX") || name.contains("PRO") {
        return None;
    }
    if INTEL_IGPU_ARC_IDS.contains(&gpu.device_id) { return Some(IntelI::Arc); }
    if INTEL_IGPU_XE_IDS.contains(&gpu.device_id) { return Some(IntelI::Xe); }
    if name.contains("ARC") { return Some(IntelI::Arc); }
    if name.contains("IRIS") && name.contains("XE") { return Some(IntelI::Xe); }
    if name == "INTELGRAPHICS" && (cpu.contains("CORE") || cpu.contains("ULTRA")) {
        return Some(IntelI::Arc);
    }
    None
}

pub fn xess_frames_card(gpu: &crate::system::Gpu) -> bool {
    let name = gpu.name.to_ascii_uppercase();
    gpu.vendor != "Intel"
        || !(INTEL_IGPU_XE_IDS.contains(&gpu.device_id) || ["IRIS", "UHD", "HD GRAPHICS"].iter().any(|old| name.contains(old)))
}

fn intel_igpu_card_name(name: &str, kind: IntelI) -> &'static str {
    match kind {
        IntelI::Arc => {
            if name.contains("140V") { "Arc 140V" }
            else if name.contains("130V") { "Arc 130V" }
            else if name.contains("ARC") { "Arc Graphics" }
            else { "Intel Graphics" }
        }
        IntelI::Xe => {
            if name.contains("IRIS") && name.contains("XE") { "Iris Xe" }
            else if name.contains("UHD") { "UHD Graphics" }
            else { "Intel Graphics" }
        }
    }
}

pub fn detect(specs: &Specs) -> Pc {
    detect_with(specs, Storage::Unknown, Storage::Unknown)
}

pub fn detect_for(specs: &Specs, cfg: &Config) -> Pc {
    let storage = cfg.game_dir.as_deref().map(crate::system::storage_of).unwrap_or(Storage::Unknown);
    let cache_storage = crate::system::storage_of(&cfg.install_dir);
    detect_with(specs, storage, cache_storage)
}

pub fn detect_with(specs: &Specs, storage: Storage, cache_storage: Storage) -> Pc {
    let c = catalog();
    let class = cpu_class(specs);
    let handheld_card = handheld_in(c, specs);
    let ram_mb = if handheld_card.is_some() { crate::system::installed_ram_mb(specs) } else { specs.ram_mb };
    let ram = c.memory.iter().filter(|m| u64::from(m.gb) * 950 <= ram_mb)
        .map(|m| m.gb).max().unwrap_or(8);
    let platform = &specs.platform;
    let legacy = platform.legacy();
    let no_barriers = platform.probed && !platform.enhanced_barriers;
    if let Some(card) = handheld_card {
        return Pc { focus: Focus::Balanced, laptop: card.laptop, low_power: false,
            gpu: card.name.clone(), vram: card.vram, cpu: class.into(), ram,
            weak_cpu: false, integrated: false, shared: card.shared, small_page_file: false,
            avx2: specs.avx2, avx512: specs.avx512, storage, cache_storage,
            legacy, no_barriers, handheld: true };
    }
    let gpu = specs.gpu.as_ref();
    let vendor = gpu.map_or("", |g| g.vendor.as_str());
    let cpu = specs.cpu.to_ascii_uppercase();
    let raw = gpu.map(|g| g.name.to_ascii_uppercase()).unwrap_or_default();
    let name = raw.replace("(TM)", "").replace("(R)", "").replace([' ', '(', ')'], "");
    let compact: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let vram = gpu.map_or(0, |g| ((g.vram_mb + 512) / 1024) as u32);
    let device_id = gpu.map_or(0, |g| g.device_id);
    let weak_cpu = !specs.avx2 || specs.cores.min(specs.threads) <= 2 || specs.threads < 4
        || ["CELERON", "ATHLON", "PENTIUM"].iter().any(|w| cpu.contains(w));
    let small_page_file = ram == 16 && page_file_tight(specs.page_file.as_ref());
    let normalized = |s: &str| s.to_ascii_uppercase().replace(' ', "");

    if let Some(g) = gpu.filter(|_| vendor == "AMD") {
        let memory_ok = g.vram_mb <= 4096 || g.vram_mb <= g.shared_mb;
        if memory_ok {
            let uma_hits: Vec<&Card> = c.cards.iter()
                .filter(|c| c.shared && c.vendor == "AMD")
                .filter(|c| name.contains(&normalized(&c.name))
                    || (device_id != 0 && c.device_ids.contains(&device_id)))
                .collect();
            if !uma_hits.is_empty() {
                let name_hits: Vec<&Card> = uma_hits.iter().copied()
                    .filter(|c| name.contains(&normalized(&c.name))).collect();
                let pool = if name_hits.is_empty() { &uma_hits } else { &name_hits };
                let hinted = pool.iter().copied().find(|c| {
                    let model = normalized(&c.name);
                    let token = model.strip_prefix("RADEON").unwrap_or(&model);
                    let token = token.trim_end_matches("GRAPHICS");
                    cpu.contains(token) || c.cpu_hints.iter().any(|h| cpu.contains(&h.to_ascii_uppercase()))
                });
                let card = hinted
                    .or_else(|| pool.iter().copied().min_by_key(|c| (c.band != "E", c.name.len())))
                    .unwrap();
                let low_power = raw.contains("MAX-Q") || raw.contains("MAX Q")
                    || specs.on_battery || specs.battery_saver;
                return Pc {
                    focus: Focus::Balanced, laptop: true, low_power,
                    gpu: card.name.clone(), vram: card.vram, cpu: class.into(), ram,
                    avx2: specs.avx2, avx512: specs.avx512, weak_cpu,
                    integrated: false, shared: true, small_page_file, storage, cache_storage,
                    legacy, no_barriers, handheld: false,
                };
            }
        }
    }

    if let Some(kind) = gpu.and_then(|g| intel_igpu(g, &cpu)) {
        let wanted = intel_igpu_card_name(&compact, kind);
        if let Some(card) = c.cards.iter().find(|g| g.shared && g.laptop && g.vendor == "Intel" && g.name == wanted) {
            let low_power = raw.contains("MAX-Q") || raw.contains("MAX Q")
                || specs.on_battery || specs.battery_saver;
            return Pc {
                focus: Focus::Balanced, laptop: true, low_power,
                gpu: card.name.clone(), vram: card.vram, cpu: class.into(), ram,
                avx2: specs.avx2, avx512: specs.avx512, weak_cpu,
                integrated: false, shared: true, small_page_file, storage, cache_storage,
                legacy, no_barriers, handheld: false,
            };
        }
    }

    let integrated = gpu.is_some_and(|g| g.is_integrated() || g.integrated || integrated_gpu(g));
    let id_mobile_only = device_id != 0 && gpu.is_some_and(|g| vram > 0 || g.vendor == "AMD" || g.vendor == "Intel")
        && c.cards.iter().any(|g| g.laptop && !g.shared && !g.handheld && g.name != "Other" && g.device_ids.contains(&device_id))
        && !c.cards.iter().any(|g| !g.laptop && !g.shared && !g.handheld && g.name != "Other" && g.device_ids.contains(&device_id));
    let mobile_by_name = c.cards.iter().any(|g| g.laptop && !g.shared && !g.handheld && g.name != "Other"
        && name.contains(&normalized(&g.name)) && !c.cards.iter().any(|d| !d.laptop && !d.shared && !d.handheld && d.name == g.name));
    let laptop = id_mobile_only || mobile_by_name
        || ["LAPTOP", "MOBILE", "MAX-Q", "MAXQ", "NOTEBOOK"].iter().any(|s| name.contains(s));

    let vendor_ok = |g: &Card| vendor.is_empty() || vendor == "Other" || g.vendor == vendor || g.vendor == "Other";
    let dev_match = |g: &Card| device_id != 0 && g.device_ids.contains(&device_id);
    let id_known = device_id != 0 && c.cards.iter().any(|g| g.device_ids.contains(&device_id));
    let id_ok = |g: &Card| device_id == 0 || g.device_ids.is_empty()
        || g.device_ids.contains(&device_id) || id_known;
    let by_name = |g: &Card| !g.shared && !g.handheld && g.laptop == laptop && g.name != "Other"
        && vendor_ok(g) && id_ok(g) && name.contains(&normalized(&g.name));
    let within = if integrated { None } else {
        c.cards.iter().filter(|g| by_name(g) && g.vram.abs_diff(vram) <= 1)
            .max_by_key(|g| (g.name.len(), dev_match(g), g.vram <= vram || vram == 0,
                std::cmp::Reverse(g.vram.abs_diff(vram))))
    };
    let fallback = if integrated { None } else {
        c.cards.iter()
            .filter(|g| by_name(g) && (vram == 0 || g.vram <= vram))
            .max_by_key(|g| (g.name.len(), dev_match(g), std::cmp::Reverse(g.vram.abs_diff(vram))))
    };
    let mut card = within.or(fallback);

    let is_polaris = gpu.is_some_and(|g| g.vendor == "AMD" && is_polaris_id(device_id));
    if is_polaris {
        let hit_polaris = card.is_some_and(|g| g.device_ids.iter().any(|&id| is_polaris_id(id)));
        let is_2048sp = name.contains("2048SP");
        if is_2048sp || !hit_polaris {
            let same_laptop: Vec<&Card> = c.cards.iter()
                .filter(|g| !g.shared && !g.handheld && g.laptop == laptop && g.device_ids.contains(&device_id)).collect();
            let mut pool: Vec<&Card> = if same_laptop.is_empty() {
                c.cards.iter().filter(|g| !g.shared && !g.handheld && g.device_ids.contains(&device_id)).collect()
            } else { same_laptop };
            if pool.is_empty() {
                pool = c.cards.iter().filter(|g| !g.shared && !g.handheld && g.laptop == laptop
                    && g.device_ids.iter().any(|&id| is_polaris_id(id))).collect();
                if pool.is_empty() {
                    pool = c.cards.iter().filter(|g| !g.shared && !g.handheld && g.device_ids.iter().any(|&id| is_polaris_id(id))).collect();
                }
            }
            let named: Vec<&Card> = if is_2048sp {
                pool.iter().copied().filter(|g| g.name == "RX 570").collect()
            } else {
                pool.iter().copied().filter(|g| name.contains(&normalized(&g.name))).collect()
            };
            if !named.is_empty() { pool = named; }
            let fits: Vec<&Card> = if vram == 0 { pool } else {
                pool.into_iter().filter(|g| g.vram <= vram).collect()
            };
            if let Some(picked) = fits.into_iter().min_by_key(|g| (
                g.vram.abs_diff(vram),
                u8::from(g.name != "RX 580" && g.name != "RX 590"),
            )) {
                card = Some(picked);
            }
        }
    }

    if card.is_none() && device_id != 0 {
        card = c.cards.iter().filter(|g| !g.shared && !g.handheld && g.laptop == laptop && g.name != "Other"
            && vendor_ok(g) && g.device_ids.contains(&device_id))
            .filter(|g| vram == 0 || g.vram <= vram)
            .max_by_key(|g| (g.vram == vram, g.name.len(), std::cmp::Reverse(g.vram.abs_diff(vram))));
    }

    if card.is_none() {
        let rdna1_id = gpu.is_some_and(|g| g.vendor == "AMD" && !g.integrated
            && crate::system::amd_rdna1_device(g.device_id));
        if rdna1_id {
            card = c.cards.iter()
                .filter(|g| !g.shared && !g.handheld && g.laptop == laptop && g.vendor == "AMD" && crate::system::amd_rdna1_model(&g.name))
                .min_by_key(|g| (g.vram > vram, g.vram.abs_diff(vram), std::cmp::Reverse(g.name.len()),
                    std::cmp::Reverse(crate::system::number_after(&g.name.to_ascii_uppercase(), "RX").unwrap_or(0))));
        }
    }

    let card = card.unwrap_or_else(|| {
        c.cards.iter().filter(|g| !g.shared && !g.handheld && g.laptop == laptop && g.name == "Other")
            .min_by_key(|g| (g.vram > vram, g.vram.abs_diff(vram))).unwrap()
    });
    let integrated = integrated && card.name == "Other";
    let low_power = laptop && (raw.contains("MAX-Q") || raw.contains("MAX Q") || name.contains("MAXQ")
        || specs.on_battery || specs.battery_saver);
    Pc { focus: Focus::Balanced, laptop, low_power,
        gpu: card.name.clone(), vram: card.vram, cpu: class.into(), ram,
        weak_cpu, integrated, shared: card.shared, small_page_file,
        avx2: specs.avx2, avx512: specs.avx512, storage, cache_storage,
        legacy, no_barriers, handheld: false }
}

pub fn with_detected_platform(mut pc: Pc, specs: &Specs) -> Pc {
    let detected = detect(specs);
    pc.legacy = detected.legacy;
    pc.no_barriers = detected.no_barriers;
    pc
}

fn card_for(pc: &Pc) -> Option<&'static Card> {
    catalog().cards.iter().find(|g| g.laptop == pc.laptop && g.name == pc.gpu && g.vram == pc.vram)
}

#[derive(Serialize)]
pub struct Plan {
    pub options: Options,
    pub tier: &'static str,
    pub advice: Vec<String>,
    #[serde(skip)]
    pub presets: presets::Saved,
}

fn slow_cpu(pc: &Pc) -> bool {
    pc.weak_cpu || matches!(pc.cpu.as_str(), "older" | "quad" | "quad4" | "six_weak")
}

fn shares_memory(pc: &Pc) -> bool {
    pc.shared || pc.integrated || pc.handheld || card_for(pc).is_some_and(|g| g.shared || g.handheld)
}

pub fn facts(pc: &Pc) -> presets::Facts {
    let series = pc.gpu.strip_prefix("RTX ").and_then(|n| n.split(' ').next()).and_then(|n| n.parse::<u32>().ok()).map(|n| n / 1000);
    presets::Facts {
        shared_memory: shares_memory(pc),
        memory_gb: pc.ram,
        video_memory_gb: (pc.vram > 0).then_some(pc.vram),
        rtx_series: series,
        slow_processor: slow_cpu(pc),
        power: power(&pc.gpu, pc.laptop),
        arc: pc.gpu.starts_with("Arc"),
        no_start: pc.no_barriers || card_for(pc).is_some_and(lacks_something),
        screen: (0, 0),
    }
}

pub fn facts_of(specs: &Specs) -> presets::Facts {
    let pc = detect(specs);
    let gpu = specs.gpu.as_ref();
    let known = power(&pc.gpu, pc.laptop);
    presets::Facts {
        power: if pc.gpu == "Other" { gpu.map_or(known, |g| power(&g.name, pc.laptop)) } else { known },
        arc: pc.gpu.starts_with("Arc") || gpu.is_some_and(crate::launch::intel_arc),
        memory_gb: ((specs.ram_mb + 512) / 1024) as u32,
        video_memory_gb: gpu.map(|g| ((g.vram_mb + 512) / 1024) as u32).filter(|&v| v > 0),
        rtx_series: gpu.and_then(crate::system::rtx_series),
        slow_processor: slow_cpu(&pc) && (specs.cores > 0 || specs.threads <= 8),
        no_start: pc.no_barriers || gpu.is_some_and(|g| crate::system::lacks_enhanced_barriers(g) || g.rdna1()),
        ..facts(&pc)
    }
}

pub fn facts_here(specs: &Specs) -> presets::Facts {
    presets::Facts { screen: crate::system::screen(), ..facts_of(specs) }
}

pub fn card_name(specs: &Specs) -> String {
    let raw = specs.gpu.as_ref().map(|g| g.name.replace("(TM)", "").replace("(R)", "")).unwrap_or_default();
    let words: Vec<&str> = raw.split_whitespace().filter(|w| !["NVIDIA", "AMD", "INTEL", "GEFORCE", "GPU"].contains(&w.to_uppercase().as_str())).collect();
    let words = if words.len() > 2 && words[0] == "Radeon" && words[1] == "RX" { &words[1..] } else { &words[..] };
    words.join(" ")
}

fn power(name: &str, laptop: bool) -> u32 {
    let name = name.to_ascii_uppercase();
    let model = |prefix: &str| {
        let number = crate::system::number_after(&name, prefix)?;
        let digits = number.to_string();
        let rest = name[name.find(prefix)?..].split_once(&digits)?.1.trim_start().to_string();
        Some((number, rest))
    };
    let arc = name.contains("ARC").then(|| {
        name.split(|c: char| !c.is_ascii_alphanumeric()).find_map(|w| {
            let number = w.get(1..4).filter(|_| w.starts_with(['A', 'B']))?.parse::<u32>().ok()?;
            Some((w.starts_with('B'), number, w.ends_with('M')))
        })
    });
    let (class, mobile) = if let Some((number, rest)) = model("RTX") {
        let (ti, better) = (rest.starts_with("TI"), rest.contains("SUPER"));
        let class = match number {
            2050 | 3050 => 1,
            2060 | 2070 | 3060 if !ti => 2,
            4050 | 5050 => 2,
            2080 | 3060 | 3070 | 4060 | 5060 => 3,
            3080 | 3090 | 5070 if !(ti && number == 5070) => 4,
            4070 if !(ti && better) => 4,
            4070 | 4080 | 5070 | 5080 => 5,
            4090 | 5090 => 6,
            _ => 0,
        };
        (class, false)
    } else if name.contains("GTX") {
        (1, false)
    } else if let Some((number, rest)) = model("RX") {
        let xt = rest.contains("XT");
        let class = match number {
            400..=599 | 5300..=5799 | 6300..=6599 => 1,
            6700 if xt => 3,
            6600..=6700 | 7600..=7699 => 2,
            6701..=6799 => 3,
            6800 if !xt => 3,
            6800..=6999 | 7800..=7899 => 4,
            7700..=7799 | 9060..=9069 => 3,
            7900 if rest.contains("GRE") => 4,
            7900..=7999 => 5,
            9070 if !xt => 4,
            9070..=9099 => 5,
            _ => 0,
        };
        (class, rest.starts_with(['M', 'S']))
    } else if let Some(Some((second, number, mobile))) = arc {
        let class = match (second, number) {
            (false, 300..=399) => 1,
            (false, 500..=799) => 2,
            (true, 580..=589) => 3,
            (true, 500..=579) => 2,
            _ => 0,
        };
        (class, mobile)
    } else {
        (0, false)
    };
    match (class, laptop || mobile) {
        (0, true) => 1,
        (_, true) => (class - 1).max(1),
        _ => class,
    }
}

fn lacks_something(card: &Card) -> bool {
    card.vendor == "AMD" && (card.device_ids.iter().any(|&id| is_polaris_id(id)) || crate::system::amd_rdna1_model(&card.name))
}

pub fn own_fixes(pc: &Pc) -> Vec<&'static str> {
    card_for(pc).into_iter().flat_map(|c| c.fixes.iter().map(String::as_str)).chain(storage_fixes(pc)).collect()
}

fn storage_fixes(pc: &Pc) -> Vec<&'static str> {
    let mut out = Vec::new();
    if matches!(pc.storage, Storage::Sata | Storage::Hdd) {
        out.push("LEILA_INFLATE_CACHE");
    }
    if pc.cache_storage == Storage::Hdd {
        out.push("LEILA_DSTORAGE_CACHE_GB");
    }
    out
}

const OWNED: &[&str] = &["LEILA_INFLATE_CACHE", "LEILA_DSTORAGE_CACHE_GB", "LEILA_PACK_COPIES", "LEILA_KEEP_WORLD_LOAD", "LEILA_AMD_GLASS_PREPASS"];

pub fn resolve(pc: &Pc, cfg: &Config) -> Result<Plan, String> {
    plan_on(crate::system::screen(), pc, cfg.options.clone(), cfg.presets.clone())
}

#[cfg(test)]
pub fn plan(pc: &Pc, o: Options, saved: presets::Saved) -> Result<Plan, String> {
    plan_on((0, 0), pc, o, saved)
}

fn plan_on(screen: (u32, u32), pc: &Pc, mut o: Options, mut saved: presets::Saved) -> Result<Plan, String> {
    let c = catalog();
    let card = card_for(pc).ok_or("Pick a graphics card and its memory size.")?;
    if !c.cpu.iter().any(|p| p.id == pc.cpu) {
        return Err("Pick a processor.".into());
    }
    if !c.memory.iter().any(|m| m.gb == pc.ram) {
        return Err("Pick how much memory your PC has.".into());
    }
    if pc.low_power && !pc.laptop {
        return Err("Lower power applies to laptops only.".into());
    }
    let wish = match pc.focus {
        Focus::Balanced => Wish::Balanced,
        Focus::Performance => Wish::Smoother,
        Focus::Quality => Wish::BestPicture,
    };
    let before = presets::Undo::of(&o, &saved);
    let shared = shares_memory(pc);
    if !shared && o.resolution == "720" {
        o.resolution = "1080".into();
    }
    let preset = best::fit(&presets::Facts { screen, ..facts(pc) }, wish, &mut o, &mut saved);
    saved.undo = Some(Box::new(before));
    if o.frame_gen == "dlss" && !facts(pc).rtx_series.is_some_and(|s| s >= 4) {
        o.frame_gen = "fsr".into();
    }
    for key in OWNED {
        o.fixes.remove(*key);
    }
    for key in own_fixes(pc) {
        o.fixes.insert(key.into(), true);
    }
    o.validate()?;

    let warning = presets::too_small(preset, &facts(pc));
    let mut advice: Vec<&str> = warning.iter().map(String::as_str).collect();
    if !pc.avx2 {
        advice.push("This processor is too old to start the game.");
    }
    if pc.no_barriers || (card.vendor == "AMD" && card.device_ids.iter().any(|&id| is_polaris_id(id))) {
        advice.push("This graphics card is missing something the game needs, so it will probably not start. A newer graphics driver is worth one try.");
    } else if card.vendor == "AMD" && crate::system::amd_rdna1_model(&card.name) {
        advice.push("Radeon RX 5000 cards are missing something the game needs, so it will probably not start.");
    }
    if pc.ram < 16 {
        advice.push("The game needs 16 GB of memory. With less it may close or stutter.");
    }
    if shared {
        advice.push("Your graphics share the PC's memory, so close other programs before you play.");
    }
    if pc.laptop {
        advice.push("Plug the laptop in while you play. On battery the graphics card slows down.");
    }
    if pc.small_page_file {
        advice.push("With 16 GB of memory the game also needs the page file. Press Check this PC to see if yours is fine.");
    }
    if pc.storage == Storage::Hdd {
        advice.push("The game is on a hard disk, so expect pauses while the city loads. Move it to an SSD if you can.");
    }
    if pc.cache_storage == Storage::Hdd {
        advice.push("Leila's own folder is on a hard disk. Moving it to an SSD makes the game smoother.");
    }
    Ok(Plan { tier: preset.name, options: o, advice: advice.into_iter().map(String::from).collect(), presets: saved })
}

#[cfg(test)]
mod tests;
