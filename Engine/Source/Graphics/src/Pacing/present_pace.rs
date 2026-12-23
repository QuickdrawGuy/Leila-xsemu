use std::sync::OnceLock;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LEILA_PRESENT_PACE").ok();
        let on = parse_enabled(raw.as_deref());
        if raw.is_some() && raw.as_deref().map(str::trim).is_some_and(|v| !v.is_empty()) && !on && !is_off(raw.as_deref()) {
            tracing::warn!(asked = raw.as_deref(), "LEILA_PRESENT_PACE: not a switch word; read as off");
        }
        if on {
            tracing::info!("present pacing on (LEILA_PRESENT_PACE): plain presents wait for the prior frame's flight");
        }
        on
    })
}

fn is_off(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        None | Some("" | "0" | "off" | "false" | "no")
    )
}

fn parse_enabled(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

pub(crate) fn step(on: bool, excluded: bool, flown: u64, prev: u64) -> (u64, u64) {
    if !on || excluded || flown == 0 {
        return (0, 0);
    }
    (prev, flown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_parsing_is_off_by_default() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("nonsense")] {
            assert!(!parse_enabled(off), "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " ON ", "True"] {
            assert!(parse_enabled(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn pacing_waits_for_the_prior_present_flight_and_clears_on_skips() {
        assert_eq!(step(false, false, 7, 5), (0, 0));
        assert_eq!(step(true, true, 7, 5), (0, 0));
        assert_eq!(step(true, false, 0, 5), (0, 0));
        assert_eq!(step(true, false, 7, 0), (0, 7));
        assert_eq!(step(true, false, 9, 7), (7, 9));
        assert_eq!(step(true, true, 11, 9), (0, 0));
    }
}
