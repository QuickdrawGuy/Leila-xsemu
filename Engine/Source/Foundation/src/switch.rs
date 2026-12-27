use std::ffi::OsStr;

pub fn on(name: &str) -> bool {
    value_on(name, std::env::var_os(name).as_deref())
}

fn value_on(name: &str, value: Option<&OsStr>) -> bool {
    match said(value) {
        Said::Unset | Said::Off => false,
        Said::On => true,
        Said::Unknown(value) => {
            tracing::warn!("{name}: {value:?} is not a switch word, read as on; use 1 or 0");
            true
        }
        Said::NonUtf8(value) => {
            tracing::warn!("{name}: {value:?} is not Unicode text, read as off; use 1 or 0");
            false
        }
    }
}

pub fn off(name: &str) -> bool {
    off_in(name, std::env::var_os(name).as_deref())
}

pub fn off_in(name: &str, value: Option<&OsStr>) -> bool {
    match said(value) {
        Said::Off => value.is_some_and(|v| !v.to_string_lossy().trim().is_empty()),
        Said::Unset | Said::On => false,
        Said::Unknown(value) => {
            tracing::warn!("{name}: {value:?} is not a switch word, left on; use 0 to turn it off");
            false
        }
        Said::NonUtf8(value) => {
            tracing::warn!("{name}: {value:?} is not Unicode text, left on; use 0 to turn it off");
            false
        }
    }
}

pub fn word<'a>(name: &str, words: &[&'a str]) -> Option<&'a str> {
    word_in(name, std::env::var_os(name).as_deref(), words)
}

pub fn word_in<'a>(name: &str, value: Option<&OsStr>, words: &[&'a str]) -> Option<&'a str> {
    let raw = value?;
    let lossy = raw.to_string_lossy();
    let said = lossy.trim();
    if said.is_empty() {
        return None;
    }
    let found = words.iter().copied().find(|w| w.eq_ignore_ascii_case(said));
    if found.is_none() {
        let list = words.join(", ");
        tracing::warn!("{name}: {raw:?} is none of {list}; ignored");
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said<'a> {
    Unset,
    Off,
    On,
    Unknown(&'a OsStr),
    NonUtf8(&'a OsStr),
}

fn unquoted_once(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(value, str::trim)
}

fn said(value: Option<&OsStr>) -> Said<'_> {
    let Some(value) = value else {
        return Said::Unset;
    };
    let Some(text) = value.to_str() else {
        return Said::NonUtf8(value);
    };
    let text = unquoted_once(text);
    if ["1", "on", "true", "yes"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word))
    {
        Said::On
    } else if text.is_empty()
        || ["0", "off", "false", "no"]
            .iter()
            .any(|word| text.eq_ignore_ascii_case(word))
    {
        Said::Off
    } else {
        Said::Unknown(value)
    }
}

#[cfg(test)]
mod tests {
    use super::{Said, off_in, said, value_on, word_in};
    use std::ffi::OsStr;

    fn said_str(value: &str) -> Said<'_> {
        said(Some(OsStr::new(value)))
    }

    #[test]
    fn unset_is_unset() {
        assert_eq!(said(None), Said::Unset);
    }

    #[test]
    fn off_words() {
        for value in [
            "0", "", "off", "OFF", "false", "No", " 0", "0 ", "0\r", " off ",
        ] {
            assert_eq!(
                said_str(value),
                Said::Off,
                "{value:?} should be an off word"
            );
        }
    }

    #[test]
    fn on_words() {
        for value in ["1", "on", "yes", "TRUE", " 1 "] {
            assert_eq!(said_str(value), Said::On, "{value:?} should be an on word");
        }
    }

    #[test]
    fn other_values_are_unknown() {
        for value in ["2", "00", "offline", "disabled", "\"0", "0\"", "\""] {
            assert_eq!(
                said_str(value),
                Said::Unknown(OsStr::new(value)),
                "{value:?} should not be a switch word"
            );
        }
    }

    #[test]
    fn one_pair_of_surrounding_double_quotes_is_ignored() {
        for value in ["\"0\"", "\"off\"", " \"0\" ", "\" 0 \"", "\"\"", "\"NO\""] {
            assert_eq!(
                said_str(value),
                Said::Off,
                "{value:?} should be an off word once its quotes are gone"
            );
        }
        for value in ["\"1\"", "\"yes\"", " \"1\" "] {
            assert_eq!(
                said_str(value),
                Said::On,
                "{value:?} should be an on word once its quotes are gone"
            );
        }
        assert_eq!(said_str("\"\"0\"\""), Said::Unknown(OsStr::new("\"\"0\"\"")));
        assert_eq!(said_str("\"garbage\""), Said::Unknown(OsStr::new("\"garbage\"")));
        assert!(
            !value_on("LEILA_TEST", Some(OsStr::new("\"0\""))),
            "\"0\" (quoted) reads as off, not as an unknown word read as on"
        );
    }

    #[test]
    fn on_reads_unset_and_off_words_as_off_and_anything_else_as_on() {
        let on = |value: Option<&str>| value_on("LEILA_TEST", value.map(OsStr::new));
        assert!(!on(None), "unset");
        assert!(!on(Some("0")), "\"0\", the documented off");
        assert!(!on(Some("")), "empty");
        assert!(on(Some("1")), "\"1\"");
        assert!(on(Some("garbage")), "an unknown word reads as on");
    }

    #[cfg(unix)]
    #[test]
    fn on_reads_a_value_that_is_not_utf8_as_off() {
        use std::os::unix::ffi::OsStrExt;
        for bytes in [&b"0\xFF"[..], b"\xFF", b"0\xFF1"] {
            let value = OsStr::from_bytes(bytes);
            assert_eq!(
                said(Some(value)),
                Said::NonUtf8(value),
                "{bytes:?} is not text, so it is no switch word"
            );
            assert!(
                !value_on("LEILA_TEST", Some(value)),
                "{bytes:?} reads as off, not as an unknown word read as on"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn on_reads_a_value_that_is_not_utf16_text_as_off() {
        use std::os::windows::ffi::OsStringExt;
        for wide in [&[0x30, 0xD800][..], &[0xD800][..], &[0x30, 0xD800, 0x31][..]] {
            let value = std::ffi::OsString::from_wide(wide);
            assert!(
                matches!(said(Some(&value)), Said::NonUtf8(v) if v == value.as_os_str()),
                "{wide:?} is not text, so it is no switch word"
            );
            assert!(
                !value_on("LEILA_TEST", Some(&value)),
                "{wide:?} reads as off, not as an unknown word read as on"
            );
        }
    }

    #[test]
    fn off_reads_the_off_words_whatever_their_case_and_spaces() {
        let off = |value: &str| off_in("LEILA_TEST", Some(OsStr::new(value)));
        for value in ["0", "off", "OFF", "Off", "false", "FALSE", "no", "No", " 0", "0 ", "0\r", " off ", "\tfalse\n", "\"0\""] {
            assert!(off(value), "{value:?} should turn the switch off");
        }
        for value in ["", "  ", "1", "on", "ON", "true", "Yes", " 1 ", "2", "00", "offline", "disabled", "\"2\""] {
            assert!(!off(value), "{value:?} should leave the switch on");
        }
        assert!(!off_in("LEILA_TEST", None), "unset leaves the switch on");
    }

    const WORDS: &[&str] = &["fast", "title", "free"];

    fn word_str(value: &str) -> Option<&'static str> {
        word_in("LEILA_TEST", Some(OsStr::new(value)), WORDS)
    }

    #[test]
    fn word_unset_and_empty_are_none() {
        assert_eq!(word_in("LEILA_TEST", None, WORDS), None, "unset");
        for value in ["", " ", "\r\n"] {
            assert_eq!(word_str(value), None, "{value:?} reads as unset");
        }
    }

    #[test]
    fn word_finds_each_listed_word_whatever_its_case_and_padding() {
        for (value, word) in [
            ("fast", "fast"),
            ("title", "title"),
            ("free", "free"),
            ("FREE", "free"),
            ("FAST", "fast"),
            ("Title", "title"),
            (" free ", "free"),
            ("free\r", "free"),
        ] {
            assert_eq!(word_str(value), Some(word), "{value:?} should be {word:?}");
        }
    }

    #[test]
    fn word_reads_other_values_as_unset() {
        for value in ["fre", "freely", "fast title", "\"free\"", "1", "0"] {
            assert_eq!(word_str(value), None, "{value:?} should not be a word");
        }
    }

    #[cfg(unix)]
    #[test]
    fn word_reads_a_value_that_is_not_utf8_as_unset() {
        use std::os::unix::ffi::OsStrExt;
        let value = OsStr::from_bytes(b"fre\xffe");
        assert_eq!(word_in("LEILA_TEST", Some(value), WORDS), None);
    }

    #[cfg(windows)]
    #[test]
    fn word_reads_a_value_that_is_not_utf16_text_as_unset() {
        use std::os::windows::ffi::OsStringExt;
        let value = std::ffi::OsString::from_wide(&[0x66, 0x72, 0xD800, 0x65, 0x65]);
        assert_eq!(word_in("LEILA_TEST", Some(&value), WORDS), None);
    }

    #[test]
    fn word_with_no_words_reads_everything_as_unset() {
        assert_eq!(word_in("LEILA_TEST", Some(OsStr::new("fast")), &[]), None);
    }
}
