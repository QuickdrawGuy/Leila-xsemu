use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10, DXGI_OUTPUT_DESC1,
    IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn fixes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_HDR_FIXES"))
}

pub fn hdr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_HDR").is_ok_and(|v| asked_on(&v))
            || std::env::var("DARNER_HDR").is_ok_and(|v| asked_on(&v))
    })
}

fn asked_on(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

#[cfg(test)]
mod tests {
    use super::{OutputCandidate, asked_on, is_primary_rect, metadata, pick_output};

    #[test]
    fn hdr_is_asked_for_by_1_or_a_switch_on_word() {
        for v in ["1", "1 ", " 1", "\t1\r\n", "on", "ON", " on ", "true", "TRUE", " true ", "yes", "YES"] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in ["", "0", " 0 ", "10", "2", "off", "OFF", "false", "no", "garbage"] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }

    fn out(attached: bool, primary: bool, hdr: bool) -> OutputCandidate {
        OutputCandidate { attached, primary, hdr, max_luminance: 0.0 }
    }

    #[test]
    fn pick_output_prefers_attached_primary_hdr_then_any_hdr_then_attached_sdr() {
        assert_eq!(pick_output(&[out(true, true, false), out(true, false, true)]), Some(1));
        assert_eq!(pick_output(&[out(true, false, true), out(true, true, true)]), Some(1));
        assert_eq!(pick_output(&[out(false, false, true), out(true, false, true)]), Some(1));
        assert_eq!(pick_output(&[out(true, false, true), out(true, false, true)]), Some(0));
        assert_eq!(
            pick_output(&[out(false, false, false), out(true, false, false), out(true, true, false)]),
            Some(2),
        );
        assert_eq!(pick_output(&[out(false, false, true)]), Some(0));
        assert_eq!(pick_output(&[]), None);
    }

    #[test]
    fn primary_rect_requires_origin_and_positive_extent() {
        assert!(is_primary_rect(0, 0, 2560, 1440));
        assert!(!is_primary_rect(0, 0, 0, 0));
        assert!(!is_primary_rect(0, 0, 2560, 0));
        assert!(!is_primary_rect(2560, 0, 5120, 1440));
        assert!(!is_primary_rect(-1920, 0, 0, 1080));
    }

    #[test]
    fn metadata_is_bt2020_d65_at_the_display_peak() {
        let m = metadata([0.005, 1000.0, 600.0]);
        assert_eq!(m.RedPrimary, [35400, 14600]);
        assert_eq!(m.WhitePoint, [15635, 16450]);
        assert_eq!((m.MaxMasteringLuminance, m.MinMasteringLuminance), (1000, 50));
        assert_eq!((m.MaxContentLightLevel, m.MaxFrameAverageLightLevel), (1000, 600));
    }

    #[test]
    fn an_hdr_output_with_the_higher_peak_is_preferred() {
        let out = |hdr: bool, max_luminance: f32| OutputCandidate {
            attached: true,
            primary: true,
            hdr,
            max_luminance,
        };
        assert_eq!(pick_output(&[out(false, 400.0)]), Some(0));
        assert_eq!(pick_output(&[out(true, 1000.0)]), Some(0));
        assert_eq!(pick_output(&[out(true, 1000.0), out(false, 4000.0)]), Some(0));
        assert_eq!(pick_output(&[out(false, 400.0), out(true, 400.0)]), Some(1));
        assert_eq!(pick_output(&[out(false, 250.0), out(false, 400.0)]), Some(1));
        assert_eq!(pick_output(&[out(false, 400.0), out(false, 250.0)]), Some(0));
        assert_eq!(pick_output(&[out(true, 1000.0), out(true, 1500.0)]), Some(1));
        assert_eq!(pick_output(&[out(true, 1000.0), out(true, 1000.0)]), Some(0));
    }
}

pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

pub fn paper_white() -> f32 {
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("LEILA_HDR_PAPER_WHITE")
            .or_else(|_| std::env::var("DARNER_HDR_PAPER_WHITE"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

fn is_primary_rect(left: i32, top: i32, right: i32, bottom: i32) -> bool {
    left == 0 && top == 0 && right > 0 && bottom > 0
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OutputCandidate {
    attached: bool,
    primary: bool,
    hdr: bool,
    max_luminance: f32,
}

impl OutputCandidate {
    fn from_desc(desc: &DXGI_OUTPUT_DESC1) -> Self {
        let attached = desc.AttachedToDesktop.as_bool();
        let r = desc.DesktopCoordinates;
        Self {
            attached,
            primary: attached && is_primary_rect(r.left, r.top, r.right, r.bottom),
            hdr: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            max_luminance: desc.MaxLuminance,
        }
    }

    fn rank(self) -> (bool, bool, bool) {
        (self.hdr, self.attached, self.primary)
    }

    fn preferred_over(self, other: Self) -> bool {
        let (rank, other_rank) = (self.rank(), other.rank());
        rank > other_rank || (rank == other_rank && self.max_luminance > other.max_luminance)
    }
}

fn pick_output(candidates: &[OutputCandidate]) -> Option<usize> {
    let mut best: Option<(usize, OutputCandidate)> = None;
    for (idx, &candidate) in candidates.iter().enumerate() {
        if best.is_none_or(|(_, best_candidate)| candidate.preferred_over(best_candidate)) {
            best = Some((idx, candidate));
        }
    }
    best.map(|(idx, _)| idx)
}

fn output_name(desc: &DXGI_OUTPUT_DESC1) -> String {
    let end = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len());
    String::from_utf16_lossy(&desc.DeviceName[..end])
}

fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    let descs = unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut descs = Vec::new();
        for adapter_idx in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(adapter_idx) else {
                break;
            };
            for output_idx in 0.. {
                let Ok(output) = adapter.EnumOutputs(output_idx) else {
                    break;
                };
                if let Some(desc) = output.cast::<IDXGIOutput6>().ok().and_then(|o6| o6.GetDesc1().ok()) {
                    descs.push(desc);
                }
            }
        }
        descs
    };
    let candidates: Vec<OutputCandidate> = descs.iter().map(OutputCandidate::from_desc).collect();
    pick_output(&candidates).map(|idx| descs[idx])
}

fn metadata([min, max, max_full]: [f32; 3]) -> DXGI_HDR_METADATA_HDR10 {
    let xy = |x: f64, y: f64| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
    let nits = |n: f32| n.clamp(0.0, 10000.0).round() as u16;
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: xy(0.708, 0.292),
        GreenPrimary: xy(0.170, 0.797),
        BluePrimary: xy(0.131, 0.046),
        WhitePoint: xy(0.3127, 0.3290),
        MaxMasteringLuminance: max.clamp(0.0, 10000.0).round() as u32,
        MinMasteringLuminance: (min.clamp(0.0, 1.0) * 10000.0).round() as u32,
        MaxContentLightLevel: nits(max),
        MaxFrameAverageLightLevel: nits(max_full),
    }
}

pub fn primary_output_size() -> Option<(u32, u32)> {
    let size = |d: &DXGI_OUTPUT_DESC1| {
        let r = d.DesktopCoordinates;
        let (w, h) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
        (w > 0 && h > 0).then_some((w, h))
    };
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut first = None;
        let mut adapter_index = 0;
        loop {
            let Ok(adapter) = factory.EnumAdapters1(adapter_index) else { break };
            adapter_index += 1;
            let mut output_index = 0;
            loop {
                let Ok(output) = adapter.EnumOutputs(output_index) else { break };
                output_index += 1;
                let Ok(output6) = output.cast::<IDXGIOutput6>() else { continue };
                let Ok(desc) = output6.GetDesc1() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Some(s) = size(&desc) else { continue };
                let r = desc.DesktopCoordinates;
                if r.left <= 0 && r.top <= 0 && r.right > 0 && r.bottom > 0 {
                    return Some(s);
                }
                first.get_or_insert(s);
            }
        }
        first
    }
}

pub fn display_info() -> Option<[f32; 3]> {
    static INFO: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        let name = output_name(&d);
        tracing::info!(
            output = %name,
            attached = d.AttachedToDesktop.as_bool(),
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                output = %name,
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let override_max = std::env::var("LEILA_HDR_MAX_NITS")
            .or_else(|_| std::env::var("DARNER_HDR_MAX_NITS"))
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() {
            d.MinLuminance
        } else {
            0.001
        };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() {
            d.MaxLuminance
        } else {
            1000.0
        };
        let mut max_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() {
            d.MaxFullFrameLuminance
        } else {
            max
        };
        if let Some(m) = override_max {
            max = m;
            max_full = max_full.min(m);
        }
        Some([min, max, max_full])
    })
}

pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let want_hdr = display_info().is_some() && format == DXGI_FORMAT_R10G10B10A2_UNORM;
    let cs = if want_hdr {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    };
    let ok = unsafe { swap_chain.SetColorSpace1(cs) }.is_ok();
    HDR_ACTIVE.store(want_hdr && ok, Ordering::Relaxed);
    if want_hdr {
        if ok {
            if let (Some(info), Ok(sc4)) = (display_info(), swap_chain.cast::<IDXGISwapChain4>()) {
                let m = metadata(info);
                let set = unsafe {
                    let bytes = std::slice::from_raw_parts(
                        std::ptr::from_ref(&m).cast::<u8>(),
                        std::mem::size_of_val(&m),
                    );
                    sc4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes))
                };
                if let Err(e) = set {
                    tracing::debug!(error = %e, "swap chain: HDR10 metadata not set");
                }
            }
            tracing::info!(paper_white = paper_white(), "swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active");
        } else {
            tracing::warn!("swap chain: SetColorSpace1(HDR10) failed; presenting SDR");
        }
    }
}
