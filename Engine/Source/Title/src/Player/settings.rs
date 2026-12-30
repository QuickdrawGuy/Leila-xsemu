pub const BLOCK_SIZE: usize = 0x6F8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    U32,
    I32,
    F32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Field { at: usize, kind: Kind },
    UpscalerScale,
    Reflex,
    AntiLag2,
    FrameWarp,
    FrameWarpStrength,
    FrameWarpLead,
    Upscaler,
    Sharpening,
    DlssNr,
    DlssNrLive { field: u8 },
    Foveation,
    FoveationWidth,
    FoveationTransition,
    FoveationEdge,
    Exposure,
    HudPlacement,
    HudScale,
    FrameGeneration,
    FrameGenerator,
    RayReconstruction,
    RawReflections,
    RtOption,
    RrPreset,
    TextureDetail,
    NvapiCvv,
    FirstPerson,
    FsrRayRegeneration,
    SmoothReflections,
    DrawScale,
    CrowdDensity,
    TrafficDensity,
    Language,
    AtStart(&'static str),
    OutputSize { width_at: usize, height_at: usize },
}

impl Target {
    pub const fn layer_default(self) -> Option<&'static str> {
        match self {
            Target::Field { .. } | Target::OutputSize { .. } => None,
            Target::Upscaler => Some("DLSS where the card has it, else FSR"),
            Target::UpscalerScale => Some("performance"),
            Target::Sharpening => Some("off"),
            Target::DlssNr => Some("off"),
            Target::DlssNrLive { field: 0 } => Some("0.09"),
            Target::DlssNrLive { field: 1 } => Some("0.26"),
            Target::DlssNrLive { field: 2 } => Some("0.16"),
            Target::DlssNrLive { field: 3 } => Some("0.18"),
            Target::DlssNrLive { field: 4 } => Some("C"),
            Target::DlssNrLive { .. } => Some("on"),
            Target::Foveation => Some("off"),
            Target::FoveationWidth | Target::FoveationTransition => Some("auto"),
            Target::FoveationEdge => Some("2x2"),
            Target::Exposure => Some("0.0 EV"),
            Target::HudPlacement => Some("centered"),
            Target::HudScale => Some("100%"),
            Target::Reflex => Some("on"),
            Target::AntiLag2 => Some("off"),
            Target::FrameWarp => Some("off"),
            Target::FrameWarpStrength => Some("1.0"),
            Target::FrameWarpLead => Some("1.0 mouse, 0.5 controller"),
            Target::FrameGeneration => Some("off"),
            Target::FrameGenerator => Some("DLSS where the card has it, else FSR"),
            Target::RayReconstruction | Target::RawReflections | Target::RtOption => Some("off"),
            Target::RrPreset => Some("F"),
            Target::TextureDetail => Some("full"),
            Target::NvapiCvv => Some("off"),
            Target::DrawScale | Target::CrowdDensity | Target::TrafficDensity => Some("100%"),
            Target::Language => Some("auto"),
            Target::FirstPerson => Some("off"),
            Target::AtStart(default) => Some(default),
            Target::FsrRayRegeneration | Target::SmoothReflections => Some("off"),
        }
    }

    pub const fn in_block(self) -> bool {
        match self {
            Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => true,
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::FrameWarp
            | Target::FrameWarpStrength
            | Target::FrameWarpLead
            | Target::Upscaler
            | Target::Sharpening
            | Target::DlssNr
            | Target::DlssNrLive { .. }
            | Target::Foveation
            | Target::FoveationWidth
            | Target::FoveationTransition
            | Target::FoveationEdge
            | Target::HudPlacement
            | Target::HudScale
            | Target::Exposure
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::RayReconstruction
            | Target::RawReflections
            | Target::RtOption
            | Target::RrPreset
            | Target::TextureDetail
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::FsrRayRegeneration
            | Target::SmoothReflections
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::AtStart(_)
            | Target::Language => false,
        }
    }
}

pub const fn size(width: u32, height: u32) -> f64 {
    (width as u64 * 65536 + height as u64) as f64
}

pub fn size_of(v: f64) -> (u32, u32) {
    let n = v as u64;
    ((n >> 16) as u32, (n & 0xFFFF) as u32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Now,
    Reset,
    Start(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Picture,
    Untested,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    pub text: &'static str,
    pub value: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Setting {
    pub key: &'static str,
    pub page: Page,
    pub label: &'static str,
    pub about: &'static str,
    pub target: Target,
    pub choices: &'static [Choice],
    pub when: When,
    pub env: Option<&'static str>,
}

const fn c(text: &'static str, value: f64) -> Choice {
    Choice { text, value }
}

const SWITCH: &[Choice] = &[c("off", 0.0), c("on", 1.0)];
const UNIT: &[Choice] = &[
    c("0.00", 0.00), c("0.01", 0.01), c("0.02", 0.02), c("0.03", 0.03), c("0.04", 0.04), c("0.05", 0.05), c("0.06", 0.06), c("0.07", 0.07),
    c("0.08", 0.08), c("0.09", 0.09), c("0.10", 0.10), c("0.11", 0.11), c("0.12", 0.12), c("0.13", 0.13), c("0.14", 0.14), c("0.15", 0.15),
    c("0.16", 0.16), c("0.17", 0.17), c("0.18", 0.18), c("0.19", 0.19), c("0.20", 0.20), c("0.21", 0.21), c("0.22", 0.22), c("0.23", 0.23),
    c("0.24", 0.24), c("0.25", 0.25), c("0.26", 0.26), c("0.27", 0.27), c("0.28", 0.28), c("0.29", 0.29), c("0.30", 0.30), c("0.31", 0.31),
    c("0.32", 0.32), c("0.33", 0.33), c("0.34", 0.34), c("0.35", 0.35), c("0.36", 0.36), c("0.37", 0.37), c("0.38", 0.38), c("0.39", 0.39),
    c("0.40", 0.40), c("0.41", 0.41), c("0.42", 0.42), c("0.43", 0.43), c("0.44", 0.44), c("0.45", 0.45), c("0.46", 0.46), c("0.47", 0.47),
    c("0.48", 0.48), c("0.49", 0.49), c("0.50", 0.50), c("0.51", 0.51), c("0.52", 0.52), c("0.53", 0.53), c("0.54", 0.54), c("0.55", 0.55),
    c("0.56", 0.56), c("0.57", 0.57), c("0.58", 0.58), c("0.59", 0.59), c("0.60", 0.60), c("0.61", 0.61), c("0.62", 0.62), c("0.63", 0.63),
    c("0.64", 0.64), c("0.65", 0.65), c("0.66", 0.66), c("0.67", 0.67), c("0.68", 0.68), c("0.69", 0.69), c("0.70", 0.70), c("0.71", 0.71),
    c("0.72", 0.72), c("0.73", 0.73), c("0.74", 0.74), c("0.75", 0.75), c("0.76", 0.76), c("0.77", 0.77), c("0.78", 0.78), c("0.79", 0.79),
    c("0.80", 0.80), c("0.81", 0.81), c("0.82", 0.82), c("0.83", 0.83), c("0.84", 0.84), c("0.85", 0.85), c("0.86", 0.86), c("0.87", 0.87),
    c("0.88", 0.88), c("0.89", 0.89), c("0.90", 0.90), c("0.91", 0.91), c("0.92", 0.92), c("0.93", 0.93), c("0.94", 0.94), c("0.95", 0.95),
    c("0.96", 0.96), c("0.97", 0.97), c("0.98", 0.98), c("0.99", 0.99), c("1.00", 1.00),
];
const QUALITY: &[Choice] = &[c("low", 0.0), c("medium", 1.0), c("high", 2.0), c("ultra", 3.0)];

const DENSITY: &[Choice] = &[
    c("0%", 0.0), c("25%", 0.25), c("40%", 0.4), c("50%", 0.5), c("75%", 0.75), c("100%", 1.0), c("125%", 1.25), c("150%", 1.5),
];

const fn field(at: usize, kind: Kind) -> Target {
    Target::Field { at, kind }
}

const fn untested(
    key: &'static str,
    label: &'static str,
    about: &'static str,
    at: usize,
    kind: Kind,
    choices: &'static [Choice],
    when: When,
) -> Setting {
    Setting { key, page: Page::Untested, label, about, target: field(at, kind), choices, when, env: None }
}

const fn rt_option(key: &'static str, label: &'static str, about: &'static str, env: &'static str) -> Setting {
    Setting {
        key, label, about, page: Page::Picture, target: Target::RtOption,
        choices: SWITCH, when: When::Start("RT quality is selected before rendering"), env: Some(env),
    }
}

pub const RENAMED_KEYS: &[(&str, &str)] = &[
    ("lod_scale", "object_detail_distance"),
    ("tex_lod_scale_global", "texture_distance_all"),
    ("tex_lod_scale_mat_high", "texture_distance_high_mat"),
    ("tex_lod_scale_mat_med", "texture_distance_medium_mat"),
    ("tex_lod_scale_mat_low", "texture_distance_low_mat"),
    ("tex_lod_scale_buildings", "texture_distance_buildings"),
    ("tex_lod_scale_objects", "texture_distance_objects"),
    ("tex_lod_scale_hd", "texture_distance_hd_models"),
    ("tex_lod_scale_orphan_hd", "texture_distance_lone_hd"),
    ("tex_lod_scale_lod", "texture_distance_distant"),
    ("tex_lod_scale_slod1", "texture_distance_far_1"),
    ("tex_lod_scale_slod2", "texture_distance_far_2"),
    ("tex_lod_scale_slod3", "texture_distance_far_3"),
    ("tex_lod_scale_slod4", "texture_distance_far_4"),
    ("max_tex_upgrades_per_frame", "texture_upgrades_a_frame"),
    ("decoration_resolution_shift", "decoration_texture_shift"),
    ("manual_mip_bias", "texture_level_bias"),
    ("ped_max_texture_quality", "people_texture_limit"),
    ("ped_prop_max_texture_quality", "people_props_texture_limit"),
    ("vehicle_max_texture_quality", "vehicle_texture_limit"),
    ("weapon_max_texture_quality", "weapon_texture_limit"),
];

pub fn renamed_key(key: &str) -> Option<&'static str> {
    RENAMED_KEYS.iter().find(|(old, _)| *old == key).map(|&(_, new)| new)
}

pub const ONCE: &str = "it is read once, when the game starts";

pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "language",
        page: Page::Picture,
        label: "Language",
        about: "Display language for the menu, performance overlay and advisor. Takes effect immediately.",
        target: Target::Language,
        choices: &[
            c("en", 0.0),
            c("de", 1.0),
            c("fr", 2.0),
            c("pl", 3.0),
            c("tr", 4.0),
            c("zh-CN", 5.0),
            c("zh-TW", 6.0),
            c("es", 7.0),
            c("pt-BR", 8.0),
            c("ru", 9.0),
            c("it", 10.0),
            c("pt-PT", 11.0),
        ],
        when: When::Now,
        env: Some("LEILA_LANGUAGE"),
    },
    Setting {
        key: "game_language",
        page: Page::Picture,
        label: "Game language",
        about: "The language the title is told when it asks Windows for the user's; default is Windows' own.",
        target: Target::AtStart("auto"),
        choices: &[
            c("en-US", 0.0),
            c("de-DE", 1.0),
            c("fr-FR", 2.0),
            c("es-ES", 3.0),
            c("es-MX", 4.0),
            c("it-IT", 5.0),
            c("pt-BR", 6.0),
            c("pl-PL", 7.0),
            c("ru-RU", 8.0),
            c("ja-JP", 9.0),
            c("ko-KR", 10.0),
            c("zh-CN", 11.0),
            c("zh-TW", 12.0),
        ],
        when: When::Start(ONCE),
        env: Some("LEILA_GAME_LANGUAGE"),
    },
    Setting {
        key: "resolution",
        page: Page::Picture,
        label: "Resolution",
        about: "Output size the title renders at: its window, its back buffers and the targets sized from the output (the render size is a part of it).",
        target: Target::OutputSize { width_at: 0x654, height_at: 0x658 },
        choices: &[
            c("3840x2160", size(3840, 2160)),
            c("5120x1440", size(5120, 1440)),
            c("3440x1440", size(3440, 1440)),
            c("3840x1600", size(3840, 1600)),
            c("3840x1200", size(3840, 1200)),
            c("3840x1080", size(3840, 1080)),
            c("2560x1440", size(2560, 1440)),
            c("2560x1080", size(2560, 1080)),
            c("1920x1080", size(1920, 1080)),
            c("1920x800", size(1920, 800)),
            c("1664x936", size(1664, 936)),
            c("1280x720", size(1280, 720)),
        ],
        when: When::Start("the title makes its window and back buffers at this size once, at start"),
        env: Some("LEILA_RESOLUTION"),
    },
    Setting {
        key: "frame_rate",
        page: Page::Picture,
        label: "Frame rate limit",
        about: "Frames a second the title aims for: the frame interval it asks for and the least step of its game clock. The console's are 30, 40 and 60; above 60 the title is asked for a shorter interval (the log's \"frame interval: asked by the title\" shows what it took), and the layer's frame cap still holds the shown frames under the refresh.",
        target: field(0x660, Kind::U32),
        choices: &[
            c("20", 20.0),
            c("30", 30.0),
            c("40", 40.0),
            c("45", 45.0),
            c("60", 60.0),
            c("72", 72.0),
            c("90", 90.0),
            c("100", 100.0),
            c("120", 120.0),
            c("144", 144.0),
            c("165", 165.0),
            c("180", 180.0),
            c("240", 240.0),
            c("300", 300.0),
            c("no limit", 1000.0),
        ],
        when: When::Now,
        env: Some("LEILA_FRAME_RATE"),
    },
    Setting {
        key: "upscaler",
        page: Page::Picture,
        label: "Upscaler",
        about: "What upscales the picture: NVIDIA DLSS, AMD FSR (FSR 4 on the AMD cards that have it, else FSR 3.1), DittoSR (its folder dittosr beside leila.exe, or LEILA_DITTOSR_PATH) or Intel XeSS (xess\\ beside leila.exe, or LEILA_XESS_PATH; any D3D12 SM 6.4 card), in place of the title's own, which renders at two thirds of the output size (off).",
        target: Target::Upscaler,
        choices: &[c("off", 0.0), c("dlss", 1.0), c("fsr", 2.0), c("dittosr", 3.0), c("xess", 4.0)],
        when: When::Reset,
        env: Some("LEILA_UPSCALER"),
    },
    Setting {
        key: "upscaler_mode",
        page: Page::Picture,
        label: "Upscaler mode",
        about: "Render size while DLSS, FSR, DittoSR or XeSS upscales, each side as a part of the output's: native 1 (anti-aliasing alone), ultra quality 0.77, console 0.72, quality 0.667, balanced 0.58, performance 0.5, ultra performance 0.333, to the nearest multiple of 16 pixels.",
        target: Target::UpscalerScale,
        choices: &[
            c("native", 1.0),
            c("ultra quality", 0.77),
            c("console", 0.72),
            c("quality", 2.0 / 3.0),
            c("balanced", 0.58),
            c("performance", 0.5),
            c("ultra performance", 1.0 / 3.0),
        ],
        when: When::Reset,
        env: Some("LEILA_UPSCALER_SCALE"),
    },
    Setting {
        key: "upscaler_sharpening",
        page: Page::Picture,
        label: "Upscaler sharpening",
        about: "Sharpening of the upscaled picture: FSR's own under FSR, NVIDIA Image Scaling's under DLSS and XeSS, none with the title's own upscaler. DittoSR sharpens by its own dittosr.ini (sharpness). The title's own sharpening never runs with an upscaler.",
        target: Target::Sharpening,
        choices: &[
            c("off", 0.0),
            c("0.1", 0.1),
            c("0.2", 0.2),
            c("0.3", 0.3),
            c("0.4", 0.4),
            c("0.5", 0.5),
            c("0.6", 0.6),
            c("0.7", 0.7),
            c("0.8", 0.8),
            c("0.9", 0.9),
            c("1", 1.0),
        ],
        when: When::Now,
        env: Some("LEILA_SHARPENING"),
    },
    Setting {
        key: "dlss_nr",
        page: Page::Picture,
        label: "DLSS 5 (neural rendering)",
        about: "NVIDIA DLSS 5's 3D-Guided Neural Rendering (DLSS-NR) after DLSS or DLAA: the model re-lights and re-shades the upscaled picture from its colour, motion vectors and depth (changes the picture by design; the selectable high-end alternative mode). Needs DLSS or DLAA as the upscaler and NVIDIA's model nvngx_dlssnr.dll (RTX Remix 1.6, or the FP16 build for older RTX cards) in the DLSS model folder; GeForce RTX 50 by NVIDIA's word. Off by default.",
        target: Target::DlssNr,
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_DLSS_NR"),
    },
    Setting {
        key: "dlss_nr_intensity",
        page: Page::Picture,
        label: "DLSS 5 intensity",
        about: "How much of the model's picture shows over the upscaled one (changes at once where DLSS 5 runs).",
        target: Target::DlssNrLive { field: 0 },
        choices: UNIT,
        when: When::Now,
        env: Some("LEILA_DLSS_NR_INTENSITY"),
    },
    Setting {
        key: "dlss_nr_structure",
        page: Page::Picture,
        label: "DLSS 5 structure",
        about: "Surface detail and material structure the model adds (changes at once).",
        target: Target::DlssNrLive { field: 1 },
        choices: UNIT,
        when: When::Now,
        env: Some("LEILA_DLSS_NR_STRUCTURE"),
    },
    Setting {
        key: "dlss_nr_tone",
        page: Page::Picture,
        label: "DLSS 5 tone",
        about: "How much the model changes local lighting and tone (changes at once).",
        target: Target::DlssNrLive { field: 2 },
        choices: UNIT,
        when: When::Now,
        env: Some("LEILA_DLSS_NR_TONE"),
    },
    Setting {
        key: "dlss_nr_skin",
        page: Page::Picture,
        label: "DLSS 5 characters",
        about: "Structure strength on the characters the model finds, with the auto mask on (changes at once).",
        target: Target::DlssNrLive { field: 3 },
        choices: UNIT,
        when: When::Now,
        env: Some("LEILA_DLSS_NR_SKIN"),
    },
    Setting {
        key: "dlss_nr_model",
        page: Page::Picture,
        label: "DLSS 5 look",
        about: "NVIDIA's three looks (changes at once).",
        target: Target::DlssNrLive { field: 4 },
        choices: &[c("a", 0.0), c("b", 1.0), c("c", 2.0)],
        when: When::Now,
        env: Some("LEILA_DLSS_NR_MODEL"),
    },
    Setting {
        key: "dlss_nr_automask",
        page: Page::Picture,
        label: "DLSS 5 auto mask",
        about: "The model finds characters itself and treats them apart (changes at once).",
        target: Target::DlssNrLive { field: 5 },
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_DLSS_NR_AUTOMASK"),
    },
    Setting {
        key: "smooth_reflections",
        page: Page::Picture,
        label: "Smoother reflections",
        about: "Less grain in reflections on wet roads and other smooth ground while you move. Costs a little speed. Not used with Ray Reconstruction. Off by default.",
        target: Target::SmoothReflections,
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_SMOOTH_REFLECTIONS"),
    },
    Setting {
        key: "fsr_ray_regeneration",
        page: Page::Picture,
        label: "AMD FSR Ray Regeneration",
        about: "AMD's machine-learning denoiser on the title's ray-traced reflections, in place of the noise its own filter leaves (not on glass and car paint). AMD Radeon RX 9000 (RDNA 4) only, with amd_fidelityfx_denoiser_dx12.dll beside the FidelityFX loader. Off by default.",
        target: Target::FsrRayRegeneration,
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_FSR_RAY_REGEN"),
    },
    Setting {
        key: "foveation",
        page: Page::Picture,
        label: "Foveated rendering",
        about: "The left and right edges of the picture are shaded at a coarser rate (variable rate shading): the middle stays as it is, the edges get softer, and the card does less work. Shown on outputs wider than 16:9. Needs DLSS, FSR, DittoSR or XeSS of ours and a card with Tier 2 variable rate shading (NVIDIA RTX 20 / GTX 16 and newer, AMD RX 6000 and newer, Intel Arc).",
        target: Target::Foveation,
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_FOVEATION"),
    },
    Setting {
        key: "foveation_width",
        page: Page::Picture,
        label: "Foveated rendering: sharp width",
        about: "Part of the picture's width in the middle that keeps full shading. Auto: 0.63 at 21:9, 0.42 at 32:9.",
        target: Target::FoveationWidth,
        choices: &[c("0.40", 0.4), c("0.50", 0.5), c("0.60", 0.6), c("0.70", 0.7), c("0.80", 0.8)],
        when: When::Now,
        env: Some("LEILA_FOVEATION_WIDTH"),
    },
    Setting {
        key: "foveation_transition",
        page: Page::Picture,
        label: "Foveated rendering: transition",
        about: "How gradually the edges get softer: the part of the picture's width on each side of the sharp middle over which the shading steps down (2x1, then 2x2, then 4x2, as far as the edge setting allows) to the edges' rate, each step blended in over a few tiles. 0: a hard edge. With 2x1 edges it stays at full rate.",
        target: Target::FoveationTransition,
        choices: &[c("0.05", 0.05), c("0.10", 0.1), c("0.15", 0.15), c("0.20", 0.2)],
        when: When::Now,
        env: Some("LEILA_FOVEATION_TRANSITION"),
    },
    Setting {
        key: "foveation_edge",
        page: Page::Picture,
        label: "Foveated rendering: edge shading",
        about: "The coarsest shading rate, at the edges; the transition steps down to it: 2x1 halves it across only (least visible), 2x2 halves it both ways, 4x2 quarters it across and halves it down.",
        target: Target::FoveationEdge,
        choices: &[c("2x1", 0.0), c("2x2", 1.0), c("4x2", 2.0)],
        when: When::Now,
        env: Some("LEILA_FOVEATION_EDGE"),
    },
    Setting {
        key: "hud_placement",
        page: Page::Picture,
        label: "HUD placement",
        about: "Experimental radar placement on native ultrawide output.",
        target: Target::HudPlacement,
        choices: &[c("centered", 0.0), c("screen edges", 1.0)],
        when: When::Now,
        env: Some("LEILA_HUD_PLACEMENT"),
    },
    Setting {
        key: "hud_scale",
        page: Page::Picture,
        label: "HUD scale",
        about: "Experimental radar size, anchored at the bottom left.",
        target: Target::HudScale,
        choices: &[c("50%", 0.5), c("75%", 0.75), c("100%", 1.0), c("125%", 1.25), c("150%", 1.5)],
        when: When::Now,
        env: Some("LEILA_HUD_SCALE"),
    },
    Setting {
        key: "exposure",
        page: Page::Picture,
        label: "Exposure (EV)",
        about: "Live brightness offset in EV for the finished picture (-2.0 to +2.0 EV). Works immediately without restarting.",
        target: Target::Exposure,
        choices: &[
            c("-2.0", -2.0),
            c("-1.5", -1.5),
            c("-1.0", -1.0),
            c("-0.75", -0.75),
            c("-0.5", -0.5),
            c("-0.25", -0.25),
            c("0.0", 0.0),
            c("+0.25", 0.25),
            c("+0.5", 0.5),
            c("+0.75", 0.75),
            c("+1.0", 1.0),
            c("+1.5", 1.5),
            c("+2.0", 2.0),
        ],
        when: When::Now,
        env: Some("LEILA_EXPOSURE"),
    },
    Setting {
        key: "frame_generation",
        page: Page::Picture,
        label: "Frame generation",
        about: "Pictures generated between the title's frames: one to five to each (2x to 6x; FSR and DittoSR make one, XeSS one on cards that are not Intel's). Needs DLSS, FSR, DittoSR or XeSS upscaling.",
        target: Target::FrameGeneration,
        choices: &[c("off", 0.0), c("2x", 1.0), c("3x", 2.0), c("4x", 3.0), c("5x", 4.0), c("6x", 5.0)],
        when: When::Now,
        env: Some("LEILA_FRAME_GENERATION"),
    },
    Setting {
        key: "frame_generator",
        page: Page::Picture,
        label: "Frame generation by",
        about: "What generates the pictures between the title's frames: NVIDIA DLSS frame generation, AMD FSR's, MVFG, the layer's own (any card, up to 6x), DittoSR's (its ini's frame_gen=1) or Intel XeSS's. Each works with each upscaler.",
        target: Target::FrameGenerator,
        choices: &[c("dlss", 1.0), c("fsr", 2.0), c("mvfg", 3.0), c("ditto", 4.0), c("xess", 5.0)],
        when: When::Now,
        env: Some("LEILA_FRAME_GENERATOR"),
    },
    Setting {
        choices: &[c("off", 0.0), c("Path-traced-like", 1.0)],
        ..rt_option("rt_quality", "Higher ray tracing quality",
            "Experimental DLSS RR preset (RR model, reflection guides, 75% RT sampling). Sun shadows ultra; local and distant-light shadows stay the title's. Explicit choices override preset defaults. Requires DLSS and a restart.",
            "LEILA_RT_QUALITY")
    },
    rt_option("rr_short_history", "RR reflection history to 1",
        "Limit both title reflection histories to one frame. Requires Ray Reconstruction at launch.",
        "LEILA_RR_SHORT_HISTORY"),
    rt_option("rr_skip_spatial", "RR skip reflection blur",
        "Experimental. Disable the title's reflection spatial filter. May cost frame time or lose reflection guides. Requires RR at launch.",
        "LEILA_RR_SKIP_SPATIAL"),
    rt_option("rr_title_reactive", "RR reactive mask",
        "Use the title's reactive mask for effects, if available. Removes the brightness-based history bias.",
        "LEILA_RR_TITLE_REACTIVE"),
    rt_option("rr_hit_distance", "RR reflection distance",
        "Give Ray Reconstruction the current reflection hit distance and camera for specular reprojection.",
        "LEILA_RR_HIT_DISTANCE"),
    Setting {
        key: "rr_preset",
        page: Page::Picture,
        label: "Ray Reconstruction model",
        about: "NVIDIA RR only. F selects RR2. D and E are earlier transformers. SDK lets the driver choose.",
        target: Target::RrPreset,
        choices: &[c("SDK", 0.0), c("D", 4.0), c("E", 5.0), c("F", 6.0)],
        when: When::Start("NGX selects the model at feature creation"),
        env: Some("LEILA_RR_PRESET"),
    },
    Setting {
        choices: &[c("off", 0.0), c("75%", 75.0), c("native", 100.0)],
        ..rt_option("rt_sample_grid", "RT sampling resolution",
            "Raise the DLSS render scale to at least 75% or native. More pixels for reflections and shadows. Requires RR.",
            "LEILA_RT_SAMPLE_GRID")
    },
    Setting {
        key: "ray_reconstruction",
        page: Page::Picture,
        label: "DLSS Ray Reconstruction",
        about: "Use DLSS Ray Reconstruction on the title's HDR lighting. Requires nvngx_dlssd.dll.",
        target: Target::RayReconstruction,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Now,
        env: Some("LEILA_RAY_RECONSTRUCTION"),
    },
    Setting {
        key: "raw_reflections",
        page: Page::Picture,
        label: "Full-detail reflections (max ray tracing)",
        about: "Sharper reflections, but the game runs clearly slower and uses more graphics memory. Best on cards with 10 GB or more. Needs DLSS, and turns on Ray Reconstruction too.",
        target: Target::RawReflections,
        choices: SWITCH,
        when: When::Start("the title's reflections are set up once, at the start"),
        env: Some("LEILA_RR_RAW"),
    },
    Setting {
        key: "reflex",
        page: Page::Picture,
        label: "NVIDIA Reflex",
        about: "The driver starts each frame's game tick as late as the card can take the frame, so what the pad does shows sooner. Boost also holds the card at its highest clock. NVIDIA cards.",
        target: Target::Reflex,
        choices: &[c("off", 0.0), c("on", 1.0), c("boost", 2.0)],
        when: When::Now,
        env: Some("LEILA_REFLEX"),
    },
    Setting {
        key: "antilag2",
        page: Page::Picture,
        label: "AMD Anti-Lag 2",
        about: "The driver starts each frame's game tick as late as the card can take the frame, so what the pad does shows sooner. AMD cards. Off by itself while frame generation runs.",
        target: Target::AntiLag2,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Now,
        env: Some("LEILA_ANTILAG2"),
    },
    Setting {
        key: "frame_warp",
        page: Page::Picture,
        label: "NVIDIA Reflex 2 (Frame Warp), experimental",
        about: "Moves the camera just before the picture shows, so turning feels quicker. Edges can bend a little. On uses a file from NVIDIA and needs a restart. Native is Leila's own way and works on every card.",
        target: Target::FrameWarp,
        choices: &[c("off", 0.0), c("on", 1.0), c("native", 2.0)],
        when: When::Now,
        env: Some("LEILA_FRAME_WARP"),
    },
    Setting {
        key: "frame_warp_strength",
        page: Page::Picture,
        label: "Frame warp strength",
        about: "Scale the final camera correction in either warp mode. Zero displays the original picture.",
        target: Target::FrameWarpStrength,
        choices: &[c("0.0", 0.0), c("0.1", 0.1), c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1.0", 1.0)],
        when: When::Now,
        env: Some("LEILA_FRAME_WARP_STRENGTH"),
    },
    Setting {
        key: "frame_warp_lead",
        page: Page::Picture,
        label: "Frame warp lead",
        about: "Use this fraction of late input. The default is 1.0 for direct mouse input and 0.5 for controllers.",
        target: Target::FrameWarpLead,
        choices: &[c("0.0", 0.0), c("0.1", 0.1), c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1.0", 1.0)],
        when: When::Now,
        env: Some("LEILA_FRAME_WARP_LEAD"),
    },
    Setting {
        key: "texture_detail",
        page: Page::Picture,
        label: "Texture detail",
        about: "Streamed textures one or two levels coarser than the title asks for, at every distance: each level down takes about three quarters off the nearest textures' memory on the card. For a card whose memory fills (the VRAM row of the panel). Auto starts with full detail, goes one or two levels lower when the card's memory is almost full, and goes back up when there is enough room again. Full up close leaves the nearest textures whole and asks for the rest one level coarser.",
        target: Target::TextureDetail,
        choices: &[c("full", 0.0), c("full up close", 4.0), c("1 level down", 1.0), c("2 levels down", 2.0), c("auto", 3.0)],
        when: When::Now,
        env: Some("LEILA_TEXTURE_DETAIL"),
    },
    Setting {
        key: "nvapi_cvv",
        page: Page::Picture,
        label: "NVAPI CPU-Visible VRAM (CVV)",
        about: "Opt-in NVIDIA NVAPI CPU-visible VRAM for NVIDIA GPUs with Resizable BAR / expanded BAR1 (> 256 MiB) when D3D12 GPU_UPLOAD is unavailable (e.g. RTX 20 Turing or Windows 10 / pre-24H2 RTX 30/40/50). Off by default; takes effect on next start.",
        target: Target::NvapiCvv,
        choices: &[c("off", 0.0), c("on", 1.0)],
        when: When::Start("host GPU upload buffers are chosen once at device startup"),
        env: Some("LEILA_CVV"),
    },
    Setting {
        key: "first_person",
        page: Page::Picture,
        label: "First-person view",
        about: "The view from the character's eyes, on foot and driving (the title has it, no control of its reaches it). F7 switches it too. Game build 1.0.2.1 only.",
        target: Target::FirstPerson,
        choices: SWITCH,
        when: When::Now,
        env: Some("LEILA_FIRST_PERSON"),
    },
    Setting {
        key: "turn_fix",
        page: Page::Picture,
        label: "Cleaner fast camera turns",
        about: "Takes out the title's limit on the camera's turn between two frames, so the motion vectors of fast turns are right, which can reduce smearing. Game build 1.0.2.1 only.",
        target: Target::AtStart("off"),
        choices: SWITCH,
        when: When::Start(ONCE),
        env: Some("LEILA_TURN_FIX"),
    },
    Setting {
        key: "no_letterbox",
        page: Page::Picture,
        label: "No black bars in cutscenes",
        about: "Takes out the title's black bars in cutscenes; things outside the usual picture may show at the edges. The opening movie keeps them. Game build 1.0.2.1 only.",
        target: Target::AtStart("off"),
        choices: SWITCH,
        when: When::Start(ONCE),
        env: Some("LEILA_NO_LETTERBOX"),
    },
    Setting {
        key: "scaling_mode",
        page: Page::Picture,
        label: "Render scale (title's)",
        about: "The title's own render size as a part of the output size; while DLSS, FSR, DittoSR or XeSS upscales its size is used instead.",
        target: field(0x594, Kind::I32),
        choices: &[
            c("1/1", 0.0),
            c("1/2", 1.0),
            c("2/3", 2.0),
            c("3/4", 3.0),
            c("4/5", 4.0),
            c("5/6", 5.0),
            c("7/8", 6.0),
            c("9/10", 7.0),
            c("11/12", 8.0),
            c("14/15", 9.0),
            c("29/30", 10.0),
        ],
        when: When::Reset,
        env: None,
    },
    Setting {
        key: "taa",
        page: Page::Picture,
        label: "Temporal anti-aliasing",
        about: "The title's temporal anti-aliasing: 0 turns it off, above 0 on. Under DLSS, FSR, DittoSR and XeSS the title already runs its FidelityFX path instead of its own TAA2 pass, so leave it at default (the title's own value).",
        target: field(0x4CC, Kind::I32),
        choices: &[c("0", 0.0), c("1", 1.0), c("2", 2.0)],
        when: When::Reset,
        env: None,
    },
    Setting {
        key: "motion_blur",
        page: Page::Picture,
        label: "Motion blur",
        about: "The title's motion blur.",
        target: field(0x56C, Kind::Bool),
        choices: SWITCH,
        when: When::Reset,
        env: None,
    },
    Setting {
        key: "motion_blur_limit",
        page: Page::Picture,
        label: "Motion blur limit",
        about: "Longest blur, the limit of the motion blur's length (the title's default is 16).",
        target: field(0x570, Kind::F32),
        choices: &[c("4", 4.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("24", 24.0), c("32", 32.0)],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "motion_blur_scale",
        page: Page::Picture,
        label: "Motion blur scale",
        about: "Strength of the motion blur, a factor on its length (the title's default is 1).",
        target: field(0x574, Kind::F32),
        choices: &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0)],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "gamma",
        page: Page::Picture,
        label: "Gamma",
        about: "The picture's gamma, 2.4 at the title's default of 15 (gamma x 0.0533 + 1.6).",
        target: field(0x490, Kind::U32),
        choices: &[
            c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("5", 5.0), c("6", 6.0), c("7", 7.0),
            c("8", 8.0), c("9", 9.0), c("10", 10.0), c("11", 11.0), c("12", 12.0), c("13", 13.0), c("14", 14.0),
            c("15", 15.0), c("16", 16.0), c("17", 17.0), c("18", 18.0), c("19", 19.0), c("20", 20.0), c("21", 21.0),
            c("22", 22.0), c("23", 23.0), c("24", 24.0), c("25", 25.0), c("26", 26.0), c("27", 27.0), c("28", 28.0),
            c("29", 29.0), c("30", 30.0),
        ],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "sync_interval",
        page: Page::Picture,
        label: "Sync interval",
        about: "Display refreshes a frame; it sets the frame rate only while the frame-rate cap is 0.",
        target: field(0x664, Kind::U32),
        choices: &[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0)],
        when: When::Reset,
        env: None,
    },
    Setting {
        key: "draw_scale",
        page: Page::Untested,
        label: "Draw distance",
        about: "How far away objects and grass are shown in full detail. Lower is lighter on your PC, but things in the distance look simpler, appear later, and the smallest ones are left out.",
        target: Target::DrawScale,
        choices: &[c("50%", 0.5), c("60%", 0.6), c("70%", 0.7), c("80%", 0.8), c("90%", 0.9), c("100%", 1.0)],
        when: When::Now,
        env: None,
    },
    Setting {
        key: "crowd_density",
        page: Page::Untested,
        label: "People on the streets",
        about: "How many people walk around. 100% is the game's own number. Lower is lighter on your PC, but the streets look emptier. Missions keep their people.",
        target: Target::CrowdDensity,
        choices: DENSITY,
        when: When::Now,
        env: None,
    },
    Setting {
        key: "traffic_density",
        page: Page::Untested,
        label: "Cars on the road",
        about: "How many cars drive around. 100% is the game's own number. Lower is lighter on your PC, but the roads look emptier. Parked cars and cars in missions stay.",
        target: Target::TrafficDensity,
        choices: DENSITY,
        when: When::Now,
        env: None,
    },
    untested("desired_fps", "Desired frame rate", "A frame rate the title keeps beside the cap; no reader of it was found.", 0x49c, Kind::U32, &[c("30", 30.0), c("40", 40.0), c("60", 60.0)], When::Now),
    untested("directional_shadow_quality", "Sun shadow quality", "Quality of the sun's shadows.", 0x4a0, Kind::I32, QUALITY, When::Reset),
    untested("global_illumination_quality", "Global illumination quality", "Quality of the global illumination.", 0x4a8, Kind::I32, QUALITY, When::Reset),
    untested("graphics_quality_preset", "Graphics quality preset", "The title's graphics preset number; no reader of it was found.", 0x4ac, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("lighting_quality", "Lighting quality", "Quality of the lighting.", 0x4b4, Kind::I32, QUALITY, When::Now),
    untested("local_shadow_quality", "Local shadow quality", "Quality of the shadows of local lights.", 0x4b8, Kind::I32, QUALITY, When::Reset),
    untested("mirror_quality", "Mirror quality", "Quality of mirror reflections.", 0x4bc, Kind::I32, QUALITY, When::Reset),
    untested("particle_quality", "Particle quality", "Quality of particles.", 0x4c0, Kind::I32, QUALITY, When::Now),
    untested("reflection_quality", "Reflection quality", "Quality of reflections.", 0x4c4, Kind::I32, QUALITY, When::Reset),
    untested("subsurface_scatter_quality", "Subsurface scattering", "Quality of subsurface scattering (skin and the like).", 0x4c8, Kind::I32, QUALITY, When::Reset),
    untested("tessellation", "Tessellation", "Tessellation level.", 0x4d0, Kind::I32, QUALITY, When::Now),
    untested("texture_quality", "Texture quality", "Texture quality; no reader of it was found.", 0x4d4, Kind::I32, QUALITY, When::Now),
    untested("volumetrics_quality", "Volumetrics quality", "Quality of volumetric effects (fog, light shafts).", 0x4d8, Kind::I32, QUALITY, When::Now),
    untested("water_quality", "Water quality", "Quality of water.", 0x4dc, Kind::I32, QUALITY, When::Now),
    untested("async_compute_enabled", "Game's async compute switch", "Lets the title run work on its asynchronous compute queue.", 0x4f0, Kind::Bool, SWITCH, When::Now),
    untested("alpha_transmission", "Light through thin surfaces", "Quality of light through thin surfaces (leaves, cloth).", 0x4f4, Kind::I32, QUALITY, When::Now),
    untested("bvh_quality", "Ray-tracing structure quality", "Quality of the ray-tracing structures.", 0x4f8, Kind::I32, QUALITY, When::Now),
    untested("damage_models_enabled", "Damage models", "Damage models of vehicles and objects.", 0x4fc, Kind::Bool, SWITCH, When::Now),
    untested("decal_quality", "Decal quality", "Quality of decals.", 0x500, Kind::I32, QUALITY, When::Now),
    untested("decoration_texture_shift", "Decoration texture shift", "Resolution of decoration textures, as a power-of-two shift down.", 0x504, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Reset),
    untested("deepsurface_quality", "Deep surface quality", "Quality of deep surfaces (snow, mud, sand that deforms).", 0x508, Kind::I32, QUALITY, When::Reset),
    untested("directional_screen_space_shadow_quality", "Sun screen-space shadows", "Quality of the sun's screen-space shadows.", 0x50c, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("fur_display_quality", "Fur display quality", "Quality of fur.", 0x514, Kind::I32, QUALITY, When::Now),
    untested("grass_lod", "Grass detail distance", "Distance scale of grass detail.", 0x518, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("hair_gpu_memory_budget", "Hair memory budget", "Memory budget of hair on the card.", 0x51c, Kind::I32, QUALITY, When::Now),
    untested("hair_simulation_quality", "Hair simulation quality", "Quality of the hair simulation.", 0x520, Kind::I32, QUALITY, When::Now),
    untested("object_detail_distance", "Object detail distance", "Distance scale of object detail.", 0x524, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_all", "Texture distance, all", "Texture detail distance scale, all textures.", 0x528, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_high_mat", "Texture distance, high mat.", "Texture detail distance scale, high-detail materials.", 0x52c, Kind::F32, &[c("0.0625", 0.0625), c("0.125", 0.125), c("0.1875", 0.1875), c("0.25", 0.25), c("0.375", 0.375), c("0.5", 0.5), c("1", 1.0)], When::Now),
    untested("texture_distance_medium_mat", "Texture distance, medium mat.", "Texture detail distance scale, medium-detail materials.", 0x530, Kind::F32, &[c("0.125", 0.125), c("0.25", 0.25), c("0.375", 0.375), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("2", 2.0)], When::Now),
    untested("texture_distance_low_mat", "Texture distance, low mat.", "Texture detail distance scale, low-detail materials.", 0x534, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_buildings", "Texture distance, buildings", "Texture detail distance scale, buildings.", 0x538, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_objects", "Texture distance, objects", "Texture detail distance scale, objects.", 0x53c, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_hd_models", "Texture distance, HD models", "Texture detail distance scale, high-detail models.", 0x540, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_lone_hd", "Texture distance, lone HD", "Texture detail distance scale, high-detail models without a parent.", 0x544, Kind::F32, &[c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_distance_distant", "Texture distance, distant", "Texture detail distance scale, distant models.", 0x548, Kind::F32, &[c("0.5", 0.5), c("1", 1.0), c("1.5", 1.5), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("8", 8.0)], When::Now),
    untested("texture_distance_far_1", "Texture distance, far 1", "Texture detail distance scale, far models, level 1.", 0x54c, Kind::F32, &[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("6", 6.0), c("8", 8.0), c("16", 16.0)], When::Now),
    untested("texture_distance_far_2", "Texture distance, far 2", "Texture detail distance scale, far models, level 2.", 0x550, Kind::F32, &[c("2", 2.0), c("4", 4.0), c("6", 6.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("32", 32.0)], When::Now),
    untested("texture_distance_far_3", "Texture distance, far 3", "Texture detail distance scale, far models, level 3.", 0x554, Kind::F32, &[c("4", 4.0), c("8", 8.0), c("12", 12.0), c("16", 16.0), c("24", 24.0), c("32", 32.0), c("64", 64.0)], When::Now),
    untested("texture_distance_far_4", "Texture distance, far 4", "Texture detail distance scale, far models, level 4.", 0x558, Kind::F32, &[c("8", 8.0), c("16", 16.0), c("24", 24.0), c("32", 32.0), c("48", 48.0), c("64", 64.0), c("128", 128.0)], When::Now),
    untested("small_cull_threshold", "Small object cull size", "Size under which small objects are not drawn.", 0x55c, Kind::F32, &[c("0", 0.0), c("0.5", 0.5), c("1", 1.0), c("2", 2.0), c("4", 4.0)], When::Now),
    untested("texture_upgrades_a_frame", "Texture upgrades a frame", "Texture detail upgrades the streamer makes a frame at most.", 0x560, Kind::I32, &[c("1", 1.0), c("2", 2.0), c("5", 5.0), c("10", 10.0), c("20", 20.0), c("40", 40.0)], When::Now),
    untested("texture_streaming_quality", "Texture streaming quality", "Quality of texture streaming.", 0x564, Kind::I32, QUALITY, When::Now),
    untested("lens_flares_screen_res_div_exponent", "Lens flare resolution shift", "Resolution of lens flares, as a power-of-two division of the screen.", 0x568, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0)], When::Now),
    untested("people_texture_limit", "People texture limit", "Highest texture quality of people.", 0x57c, Kind::I32, QUALITY, When::Now),
    untested("people_props_texture_limit", "People props texture limit", "Highest texture quality of people's props.", 0x580, Kind::I32, QUALITY, When::Now),
    untested("pom_quality", "Parallax occlusion quality", "Quality of parallax occlusion mapping.", 0x584, Kind::I32, QUALITY, When::Now),
    Setting { env: Some("LEILA_RT_DIRECTIONAL_SHADOWS"), ..untested("rt_directional_shadows", "Ray-traced sun shadows", "Ray-traced shadows of the sun.", 0x588, Kind::I32, QUALITY, When::Now) },
    Setting { env: Some("LEILA_RT_LOCAL_SHADOWS"), ..untested("rt_local_shadows", "Ray-traced local shadows", "Ray-traced shadows of local lights.", 0x58c, Kind::I32, QUALITY, When::Start(ONCE)) },
    Setting { env: Some("LEILA_RT_LOD_LIGHT_SHADOWS"), ..untested("rt_lod_light_shadows", "Ray-traced distant lights", "Ray-traced shadows of distant lights.", 0x590, Kind::Bool, SWITCH, When::Now) },
    Setting { env: Some("LEILA_RT_DYNAMIC_SHADOWS"), ..untested("rt_dynamic_shadows", "Ray-traced moving shadows", "Ray-traced shadows of moving objects.", 0x591, Kind::Bool, SWITCH, When::Now) },
    untested("shadow_alpha_shadow_quality", "See-through shadow quality", "Quality of shadows of see-through surfaces.", 0x59c, Kind::I32, QUALITY, When::Now),
    untested("shadow_alpha_tinted_shadows", "Tinted see-through shadows", "Tinted shadows of see-through surfaces.", 0x5a0, Kind::Bool, SWITCH, When::Now),
    untested("shadow_grass_shadows", "Grass shadows", "Quality of grass shadows.", 0x5a4, Kind::I32, QUALITY, When::Now),
    untested("shadow_long_shadows", "Long shadows", "Long shadows.", 0x5a8, Kind::Bool, SWITCH, When::Now),
    untested("shadow_particle_shadows", "Particle shadows", "Shadows of particles.", 0x5a9, Kind::Bool, SWITCH, When::Now),
    untested("shadow_soft_shadows", "Soft shadows", "Soft shadows.", 0x5ac, Kind::I32, QUALITY, When::Reset),
    untested("sharpen_intensity", "Sharpening strength (adv.)", "A second sharpening strength, of the advanced part; no reader of it was found.", 0x5b4, Kind::F32, &[c("0", 0.0), c("0.25", 0.25), c("0.5", 0.5), c("0.75", 0.75), c("1", 1.0), c("1.25", 1.25), c("1.5", 1.5), c("2", 2.0)], When::Now),
    untested("ssro_sample_count", "Screen-space samples", "Samples of the screen-space reflection and occlusion.", 0x5b8, Kind::I32, &[c("1", 1.0), c("2", 2.0), c("4", 4.0), c("8", 8.0)], When::Now),
    untested("transfer_queues_enabled", "Transfer queues", "Lets the title use its transfer queues.", 0x5c4, Kind::Bool, SWITCH, When::Now),
    untested("tree_quality", "Tree quality", "Quality of trees.", 0x5c8, Kind::I32, QUALITY, When::Now),
    untested("tree_tessellation_enabled", "Tree tessellation", "Tessellation of trees.", 0x5cc, Kind::Bool, SWITCH, When::Now),
    untested("imposter_quality", "Imposter quality", "Quality of imposters (flat stand-ins for distant objects).", 0x5d0, Kind::I32, QUALITY, When::Now),
    untested("vehicle_lod_bias", "Vehicle detail bias", "Detail bias of vehicles.", 0x5d4, Kind::F32, &[c("-1", -1.0), c("-0.5", -0.5), c("0", 0.0), c("0.5", 0.5), c("1", 1.0)], When::Now),
    untested("vehicle_texture_limit", "Vehicle texture limit", "Highest texture quality of vehicles.", 0x5d8, Kind::I32, QUALITY, When::Now),
    untested("vehicle_hd_count", "High-detail vehicles", "Vehicles in high detail at once.", 0x5dc, Kind::I32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0), c("4", 4.0), c("6", 6.0), c("8", 8.0)], When::Now),
    untested("volumetrics_lighting_quality", "Volumetric lighting quality", "Quality of the lighting of volumetric effects.", 0x5e0, Kind::I32, QUALITY, When::Reset),
    untested("volumetrics_raymarch_resolution_unclamped", "Volumetric full resolution", "Ray marching of volumetric effects at an unclamped resolution.", 0x5e8, Kind::Bool, SWITCH, When::Reset),
    untested("water_lighting_quality", "Water lighting quality", "Quality of the lighting of water.", 0x5ec, Kind::I32, QUALITY, When::Reset),
    untested("water_reflection_res_x", "Water reflection width", "Width of the water reflection.", 0x5f0, Kind::I32, &[c("256", 256.0), c("512", 512.0), c("1024", 1024.0), c("2048", 2048.0)], When::Now),
    untested("water_reflection_res_y", "Water reflection height", "Height of the water reflection.", 0x5f4, Kind::I32, &[c("128", 128.0), c("256", 256.0), c("512", 512.0), c("1024", 1024.0)], When::Now),
    untested("water_reflection_ssr", "Water screen-space reflection", "Screen-space reflections on water.", 0x5f8, Kind::Bool, SWITCH, When::Now),
    untested("water_simulation_quality", "Water simulation quality", "Quality of the water simulation.", 0x604, Kind::I32, QUALITY, When::Reset),
    untested("water_surface_wave_sim_quality", "Water wave simulation", "Quality of the water surface wave simulation.", 0x608, Kind::I32, QUALITY, When::Now),
    untested("water_tessellation_quality", "Water tessellation", "Tessellation of water.", 0x60c, Kind::I32, QUALITY, When::Now),
    untested("weapon_texture_limit", "Weapon texture limit", "Highest texture quality of weapons.", 0x610, Kind::I32, QUALITY, When::Now),
    untested("world_height_shadow_quality", "Height-map shadow quality", "Quality of the world height-map shadows.", 0x614, Kind::F32, &[c("0", 0.0), c("1", 1.0), c("2", 2.0), c("3", 3.0)], When::Now),
    untested("map_msaa", "Map multisampling", "Multisampling of the map.", 0x618, Kind::Bool, SWITCH, When::Now),
    untested("vrs_enabled", "Variable-rate shading", "Variable-rate shading.", 0x619, Kind::Bool, SWITCH, When::Now),
    untested("timecycle_quality", "Time-of-day quality", "Quality of the time-of-day effects.", 0x61c, Kind::I32, QUALITY, When::Now),
    untested("texture_level_bias", "Texture level bias", "Texture level bias added by hand (below 0 sharper, above 0 blurrier).", 0x620, Kind::F32, &[c("-2", -2.0), c("-1", -1.0), c("-0.5", -0.5), c("0", 0.0), c("0.5", 0.5), c("1", 1.0)], When::Now),
];

#[cfg(test)]
mod renamed_tests {
    use super::{RENAMED_KEYS, SETTINGS, renamed_key};

    #[test]
    fn a_renamed_key_leads_to_an_option_and_its_old_key_is_no_option() {
        for &(old, new) in RENAMED_KEYS {
            assert!(SETTINGS.iter().any(|s| s.key == new), "{new} is no option");
            assert!(SETTINGS.iter().all(|s| s.key != old), "{old} is still an option");
            assert_eq!(renamed_key(old), Some(new));
        }
        assert_eq!(renamed_key("texture_distance_all"), None);
    }

    #[test]
    fn ray_traced_lamp_shadows_wait_for_the_next_start() {
        let setting = SETTINGS.iter().find(|s| s.key == "rt_local_shadows").unwrap();
        assert!(matches!(setting.when, super::When::Start(_)));
    }

    #[test]
    fn a_texture_distance_key_spells_its_label() {
        for s in SETTINGS.iter().filter(|s| s.label.starts_with("Texture distance, ")) {
            let tail: String = s.label["Texture distance, ".len()..]
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
                .collect();
            let tail = tail.trim_matches('_');
            assert_eq!(s.key, format!("texture_distance_{tail}"), "{}", s.label);
        }
    }
}
