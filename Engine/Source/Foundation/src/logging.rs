use std::io::Write;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,leila=debug"
} else {
    "info"
};

fn cap_for(explicit_leila_log: bool) -> LevelFilter {
    if explicit_leila_log {
        LevelFilter::TRACE
    } else {
        CAP
    }
}

pub fn init() {
    let (filter, explicit) = filter(std::env::var("LEILA_LOG").ok(), std::env::var("RUST_LOG").ok());
    let _ = tracing_subscriber::registry()
        .with(cap_for(explicit))
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(|| crate::redact::Redacted(std::io::stderr())),
        )
        .try_init();
}

fn filter(leila: Option<String>, rust: Option<String>) -> (EnvFilter, bool) {
    filter_to(leila, rust, &mut std::io::stderr())
}

fn filter_to(leila: Option<String>, rust: Option<String>, warn: &mut impl Write) -> (EnvFilter, bool) {
    let Some((source, v)) = [("LEILA_LOG", leila), ("RUST_LOG", rust)]
        .into_iter()
        .filter_map(|(source, value)| normalize_filter_value(&value?).map(|v| (source, v)))
        .next()
    else {
        return (EnvFilter::new(DEFAULT), false);
    };
    let parsed = if v.split(',').any(is_invalid_bare_numeric_level) {
        Err("invalid bare numeric level".to_owned())
    } else {
        EnvFilter::try_new(&v).map_err(|error| error.to_string())
    };
    match parsed {
        Ok(filter) => (filter, source == "LEILA_LOG"),
        Err(error) => {
            let shown = truncated_filter_value(&v);
            let _ = writeln!(
                warn,
                "leila: {source} value {shown:?} could not be parsed ({error}); using the default filter"
            );
            (EnvFilter::new(DEFAULT), false)
        }
    }
}

fn normalize_filter_value(value: &str) -> Option<String> {
    let chunks: Vec<String> = value
        .split(',')
        .map(|chunk| {
            let chunk = chunk.trim();
            if chunk.contains('[') {
                chunk.to_owned()
            } else if let Some(eq) = chunk.find('=') {
                let (target, level) = chunk.split_at(eq);
                format!("{}={}", target.trim_end(), level[1..].trim_start())
            } else {
                chunk.to_owned()
            }
        })
        .filter(|chunk| !chunk.is_empty())
        .collect();
    (!chunks.is_empty()).then(|| chunks.join(","))
}

fn is_invalid_bare_numeric_level(chunk: &str) -> bool {
    let digits = chunk.strip_prefix('-').unwrap_or(chunk);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if chunk.starts_with('-') {
        return true;
    }
    let digits = digits.trim_start_matches('0');
    match digits.as_bytes() {
        [] => false,
        [digit] => *digit > b'5',
        _ => true,
    }
}

fn truncated_filter_value(value: &str) -> String {
    const MAX_CHARS: usize = 200;
    if value.chars().count() <= MAX_CHARS {
        value.to_owned()
    } else {
        let truncated: String = value.chars().take(MAX_CHARS).collect();
        format!("{truncated}…")
    }
}

#[cfg(test)]
mod tests {
    use super::{CAP, DEFAULT, cap_for, filter_to};
    use tracing_subscriber::filter::LevelFilter;

    fn read(leila: Option<&str>, rust: Option<&str>) -> (String, String) {
        let mut buf = Vec::new();
        let (f, _) = filter_to(leila.map(str::to_owned), rust.map(str::to_owned), &mut buf);
        (f.to_string(), String::from_utf8(buf).expect("UTF-8 warning"))
    }

    #[test]
    fn an_empty_value_is_as_unset() {
        assert_eq!(read(Some(""), None).0, DEFAULT);
        assert_eq!(read(Some("  "), None).0, DEFAULT);
        assert_eq!(read(Some(""), Some("warn")).0, "warn");
        let off = filter_to(Some(String::new()), None, &mut std::io::sink()).0.max_level_hint();
        assert_ne!(
            off,
            Some(LevelFilter::OFF),
            "an empty LEILA_LOG must not silence every line"
        );
    }

    #[test]
    fn the_spaces_cmd_keeps_are_not_part_of_the_filter() {
        assert_eq!(read(Some("info "), None).0, "info");
        assert_eq!(
            read(Some("leila_loader=trace,info "), None).0,
            "leila_loader=trace,info"
        );
        assert_eq!(read(None, Some(" debug\r")).0, "debug");
    }

    #[test]
    fn spaces_after_commas_do_not_panic_or_discard_a_directive() {
        let (filter, warning) = read(Some("info, leila=debug"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
        assert_eq!(filter, "leila=debug,info");
        let (filter, warning) = read(Some("info, é=info"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
        assert_eq!(filter, "é=info,info");
    }

    #[test]
    fn spaces_around_equals_are_not_part_of_the_filter() {
        for (value, want) in [
            ("leila =trace", "leila=trace"),
            ("leila= trace", "leila=trace"),
            ("leila = trace", "leila=trace"),
            ("leila=trace ,info", "leila=trace,info"),
        ] {
            let (filter, warning) = read(Some(value), None);
            assert!(warning.is_empty(), "{value:?} warned: {warning}");
            assert_eq!(filter, want, "{value:?}");
        }
    }

    #[test]
    fn a_comma_only_value_is_as_unset() {
        for value in [",", ",,", " , "] {
            let (filter, warning) = read(Some(value), None);
            assert_eq!(filter, DEFAULT, "{value:?}");
            assert!(warning.is_empty(), "{value:?} warned: {warning}");
        }
        assert_eq!(read(Some(","), Some("warn")).0, "warn");
        assert_eq!(read(Some("info,"), None).0, "info");
        let off = filter_to(Some(",".into()), None, &mut std::io::sink()).0.max_level_hint();
        assert_ne!(
            off,
            Some(LevelFilter::OFF),
            "a comma-only LEILA_LOG must not silence every line"
        );
    }

    #[test]
    fn bare_numeric_levels_outside_0_to_5_warn_and_fall_back_to_default() {
        for value in ["6", "99", "-1", "info,6"] {
            let (filter, warning) = read(Some(value), None);
            assert_eq!(filter, DEFAULT, "{value:?}");
            assert!(warning.contains("default filter"), "{value:?}: {warning}");
        }
        assert_eq!(read(Some("5"), None).0, "trace");
        assert_eq!(read(Some("0"), None).0, "off");
    }

    #[test]
    fn an_unparseable_value_warns_and_falls_back_to_default() {
        let (filter, warning) = read(Some("leila_gpu=trac"), None);
        assert_eq!(filter, DEFAULT);
        assert!(warning.contains("\"leila_gpu=trac\""), "{warning}");
        assert!(warning.contains("default filter"), "{warning}");
        assert!(warning.contains("LEILA_LOG"), "{warning}");
        let (_, warning) = read(None, Some("leila_gpu=trac"));
        assert!(warning.contains("RUST_LOG"), "{warning}");
    }

    #[test]
    fn the_warning_survives_a_broken_stderr() {
        struct Broken;
        impl std::io::Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (f, _) = filter_to(Some("leila_gpu=trac".into()), None, &mut Broken);
        assert_eq!(f.to_string(), DEFAULT);
    }

    #[test]
    fn an_explicit_leila_log_can_ask_for_trace_in_a_release_build() {
        assert_eq!(cap_for(true), LevelFilter::TRACE);
        assert_eq!(cap_for(false), CAP);
        let expected = if cfg!(feature = "diagnostics") {
            LevelFilter::TRACE
        } else {
            LevelFilter::INFO
        };
        assert_eq!(CAP, expected, "the default cap is info in a release build");
    }

    #[test]
    fn an_explicit_valid_leila_log_lifts_the_cap_but_rust_log_or_invalid_does_not() {
        let parts = |leila: Option<&str>, rust: Option<&str>| {
            filter_to(
                leila.map(str::to_owned),
                rust.map(str::to_owned),
                &mut std::io::sink(),
            )
        };
        assert!(parts(Some("info,leila_gpu::pipeline=trace"), None).1);
        assert!(!parts(None, Some("trace")).1, "RUST_LOG alone stays capped");
        assert!(!parts(Some(""), Some("trace")).1, "an empty LEILA_LOG is unset");
        assert!(!parts(Some(","), None).1, "a comma-only LEILA_LOG is unset");
        assert!(!parts(Some("leila_gpu=trac"), None).1, "an invalid LEILA_LOG falls back to the default");
    }
}
