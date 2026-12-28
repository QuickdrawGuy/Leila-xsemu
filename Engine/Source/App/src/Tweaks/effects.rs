const LETTERBOX: (usize, &[u8]) = (0x191_4942, &[0xc5, 0xe8, 0x59, 0xc0]);
const LETTERBOX_BEFORE: (usize, &[u8]) = (0x191_4932, &[0xc5, 0xfb, 0x10, 0x15, 0x92, 0xcd, 0xfa, 0x07]);
const LETTERBOX_AFTER: (usize, &[u8]) = (0x191_4946, &[0xc5, 0xf8, 0x13, 0x05, 0x8a, 0xcd, 0xfa, 0x07]);

const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

fn matches(base: usize, size: usize, at: usize, bytes: &[u8]) -> bool {
    if at.checked_add(bytes.len()).is_none_or(|end| end > size) {
        return false;
    }
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes }
}

fn no_letterbox(value: Option<&str>, output: Option<(u32, u32)>) -> bool {
    match value.map(str::trim) {
        Some("1" | "on") => true,
        Some("auto") => output.is_some_and(|(w, h)| h > 0 && f64::from(w) / f64::from(h) > 16.0 / 9.0 * 1.01),
        _ => false,
    }
}

pub fn install(blake3_hex: &str, base: usize, size: usize) {
    let asked = leila_hle::settings::start_text("no_letterbox");
    if !no_letterbox(asked.as_deref(), leila_hle::settings::requested_resolution()) {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(BUILD) {
        tracing::warn!("letterbox: not this build's image; the cinematic bars stay");
        return;
    }
    if ![LETTERBOX, LETTERBOX_BEFORE, LETTERBOX_AFTER].iter().all(|&(at, bytes)| matches(base, size, at, bytes)) {
        tracing::warn!("letterbox: the title's bytes are not the ones expected (another build?); the cinematic bars stay");
        return;
    }
    let at = base + LETTERBOX.0 + 2;
    match unsafe { leila_loader::patch(at, &[0x59, 0xc0], &[0x57, 0xc2]) } {
        Ok(()) => tracing::info!("letterbox: no cinematic black bars (LEILA_NO_LETTERBOX)"),
        Err(e) => tracing::warn!("letterbox: title+{:#x} not patched: {e}", at - base),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_letterbox_values_are_opt_in_and_auto_follows_the_aspect() {
        assert!(!no_letterbox(None, Some((3440, 1440))));
        assert!(!no_letterbox(Some("0"), Some((3440, 1440))));
        assert!(!no_letterbox(Some("off"), Some((3440, 1440))));
        assert!(no_letterbox(Some("1"), None));
        assert!(no_letterbox(Some(" on "), None));
        assert!(no_letterbox(Some("auto"), Some((3440, 1440))));
        assert!(no_letterbox(Some("auto"), Some((5120, 1440))));
        assert!(!no_letterbox(Some("auto"), Some((3840, 2160))));
        assert!(!no_letterbox(Some("auto"), None));
    }

    #[test]
    fn other_bytes_are_left_alone() {
        let image = vec![0xccu8; LETTERBOX.0 + 0x100];
        let base = image.as_ptr() as usize;
        assert!(!matches(base, image.len(), LETTERBOX.0, LETTERBOX.1));
        assert!(!matches(base, 16, LETTERBOX.0, LETTERBOX.1));
    }
}
