use crate::config::Options;
use std::path::{Path, PathBuf};

fn float(v: f32) -> String {
    format!("{v:.6}")
}

fn flag(v: bool) -> String {
    if v { "true".into() } else { "false".into() }
}

pub fn values(o: &Options) -> Vec<(&'static str, String)> {
    let g = &o.graphics;
    let (ui_w, ui_h) = match (o.console.as_str(), o.resolution.as_str()) {
        ("series-x", "4k") => (3840, 2160),
        ("series-x", _) => (2560, 1440),
        _ => (1920, 1080),
    };
    let (water_x, water_y) = match g.water_reflections.as_str() {
        "lowest" => (128, 64),
        "low" => (256, 128),
        "high" => (1024, 512),
        _ => (512, 256),
    };
    vec![
        ("video/uiResolution/width", ui_w.to_string()),
        ("video/uiResolution/height", ui_h.to_string()),
        ("graphics/hdr", flag(false)),
        ("graphics/gamma", g.gamma.min(30).to_string()),
        ("advancedGraphics/lodScale", float(g.detail_distance)),
        ("advancedGraphics/grassLod", float(g.grass)),
        ("advancedGraphics/smallCullThreshold", float(g.small_objects)),
        ("advancedGraphics/decorationResolutionShift", g.decorations.min(3).to_string()),
        ("advancedGraphics/manualMipBias", float(g.texture_sharpness)),
        ("advancedGraphics/volumetricsRaymarchResolutionUnclamped", flag(g.fog == "high")),
        ("advancedGraphics/rtDynamicShadows", flag(false)),
        ("advancedGraphics/shadowLongShadows", flag(g.long_shadows)),
        ("advancedGraphics/shadowParticleShadows", flag(g.particle_shadows)),
        ("advancedGraphics/shadowAlphaTintedShadows", flag(g.tinted_shadows)),
        ("advancedGraphics/ssroSampleCount", g.ambient_occlusion.clamp(1, 4).to_string()),
        ("advancedGraphics/waterReflectionResX", water_x.to_string()),
        ("advancedGraphics/waterReflectionResY", water_y.to_string()),
        ("advancedGraphics/waterReflectionSSR", flag(g.screen_reflections)),
        ("advancedGraphics/motionBlur", flag(g.motion_blur)),
        ("advancedGraphics/motionBlurScale", float(g.motion_blur_strength)),
        ("advancedGraphics/sharpenEnabled", flag(g.sharpen)),
        ("advancedGraphics/sharpenIntensity", float(g.sharpen_strength)),
        ("advancedGraphics/fsrSharpen", float(g.fsr_sharpness)),
        ("advancedGraphics/treeTessellationEnabled", flag(g.tree_tessellation)),
        ("advancedGraphics/damageModelsEnabled", flag(g.damage_models)),
        ("advancedGraphics/texLodScale_Global", float(if o.preset == "max" { 2.0 } else { 1.0 })),
        ("advancedGraphics/lensFlaresScreenResDivExponent", if o.preset == "max" { "3" } else { "2" }.to_string()),
    ]
}

fn find_tag(xml: &str, from: usize, to: usize, tag: &str) -> Option<(usize, usize)> {
    let open_a = format!("<{tag}>");
    let open_b = format!("<{tag} ");
    let hay = &xml[from..to];
    let start = [hay.find(&open_a), hay.find(&open_b)].into_iter().flatten().min()? + from;
    let close = format!("</{tag}>");
    let end = xml[start..to].find(&close)? + start;
    Some((start, end))
}

pub fn set(xml: &mut String, path: &str, value: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let (mut from, mut to) = (0, xml.len());
    for part in &parts[..parts.len() - 1] {
        match find_tag(xml, from, to, part) {
            Some((s, e)) => (from, to) = (s, e),
            None => return false,
        }
    }
    let leaf = parts[parts.len() - 1];
    let pattern = format!("<{leaf} value=\"");
    let Some(at) = xml[from..to].find(&pattern) else { return false };
    let start = from + at + pattern.len();
    let Some(len) = xml[start..to].find('"') else { return false };
    xml.replace_range(start..start + len, value);
    true
}

pub fn files(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(titles) = std::fs::read_dir(data_dir) else { return Vec::new() };
    titles
        .flatten()
        .map(|t| t.path().join("storage").join("settings").join("settings.xml"))
        .filter(|p| p.is_file())
        .collect()
}

pub fn apply(data_dir: &Path, o: &Options) -> Result<usize, String> {
    let mut written = 0;
    for file in files(data_dir) {
        let mut xml = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let backup = file.with_extension("xml.original");
        if !backup.exists() {
            let _ = std::fs::write(&backup, &xml);
        }
        for (path, value) in values(o) {
            if set(&mut xml, path, &value) {
                written += 1;
            }
        }
        std::fs::write(&file, xml).map_err(|e| e.to_string())?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_nested_values() {
        let mut xml = String::from(
            "<root><video><uiResolution><width value=\"3840\"/><height value=\"2160\"/></uiResolution></video><advancedGraphics><lodScale value=\"1.000000\"/></advancedGraphics></root>",
        );
        assert!(set(&mut xml, "video/uiResolution/width", "1920"));
        assert!(set(&mut xml, "advancedGraphics/lodScale", "0.700000"));
        assert!(!set(&mut xml, "advancedGraphics/missing", "1"));
        assert!(xml.contains("<width value=\"1920\"/>"));
        assert!(xml.contains("<height value=\"2160\"/>"));
        assert!(xml.contains("<lodScale value=\"0.700000\"/>"));
    }
}
