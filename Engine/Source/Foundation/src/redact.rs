use std::borrow::Cow;
use std::io::{self, Write};

fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    let sep = ['/', '\\'];
    for (i, _) in input.match_indices(sep) {
        if i < copied {
            continue;
        }
        if in_word(&input[..i]) || input[..i].ends_with(['_', '-', '.', '/', '\\']) {
            continue;
        }
        if input[i..].starts_with("//")
            && (input[..i].ends_with("http:") || input[..i].ends_with("https:"))
        {
            continue;
        }
        let path = input[i..].trim_start_matches(sep);
        let Some(end) = path.find(sep) else { continue };
        let root = &path[..end];
        if !root.eq_ignore_ascii_case("Users") && !root.eq_ignore_ascii_case("home") {
            continue;
        }
        let rest = path[end..].trim_start_matches(sep);
        let user = rest
            .split(['/', '\\', '"', '\r', '\n', '\t', '\0', '\x1b'])
            .next()
            .unwrap_or_default();
        let user = user.split_once(": ").map_or(user, |(name, _)| name);
        if user.is_empty() || matches!(user, "." | ".." | "<user>") {
            continue;
        }
        let start = input.len() - rest.len();
        out.push_str(&input[copied..start]);
        out.push_str("<user>");
        copied = start + user.len();
    }
    out.push_str(&input[copied..]);
    out
}

#[cfg(test)]
mod redaction_tests {
    use super::sanitize_text;

    #[test]
    fn masks_profile_components_without_relying_on_the_process_username() {
        for (input, expected) in [
            (r"D:\uSeRs\Example Name\logs", r"D:\uSeRs\<user>\logs"),
            (r"C:/Users/Tést-user\cache", r"C:/Users/<user>\cache"),
            (r"Z:\home\host-user\game", r"Z:\home\<user>\game"),
            (
                r#"{"path":"C:\\Users\\Example\\file"}"#,
                r#"{"path":"C:\\Users\\<user>\\file"}"#,
            ),
            (
                "a=/home/x/a b=/home/y/b",
                "a=/home/<user>/a b=/home/<user>/b",
            ),
            ("\"/home/Example Name\"\r\nnext", "\"/home/<user>\"\r\nnext"),
        ] {
            assert_eq!(sanitize_text(input), expected);
            assert_eq!(sanitize_text(expected), expected);
        }
    }

    #[test]
    fn preserves_unrelated_diagnostics() {
        assert_eq!(
            sanitize_text(r"C:\Users\Example Name: access denied"),
            r"C:\Users\<user>: access denied"
        );
        assert_eq!(
            sanitize_text("https://users/example/log"),
            "https://users/example/log"
        );
        let input = r"data/users/mesh /home/../lib D:\UsersBackup\file C:\Users\";
        assert_eq!(sanitize_text(input), input);
    }
}

fn in_word(before: &str) -> bool {
    let colour = || {
        before
            .strip_suffix('m')
            .is_some_and(|b| b.trim_end_matches(|c: char| c.is_ascii_digit() || c == ';').ends_with("\x1b["))
    };
    before.ends_with(char::is_alphanumeric) && !colour()
}

fn profile_components(profile: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = profile
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    (parts.len() >= 2).then_some(parts)
}

fn component_end(text: &str, component: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    let mut end = 0;
    for wanted in component.chars() {
        let (at, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        end = at + found.len_utf8();
    }
    Some(end)
}

fn ends_component(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.') => chars.next().is_none_or(char::is_whitespace),
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | '\\' | '"' | '\'' | '\0' | ':' | ',' | ';' | ')' | ']' | '}' | '<' | '>' | '|' | '?' | '*' | '\x1b'
                )
        }
    }
}

fn redact_profile(input: &str, profile: &str) -> String {
    let Some(parts) = profile_components(profile) else {
        return input.to_owned();
    };
    let sep = ['/', '\\'];
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    for (start, _) in input.char_indices() {
        if start < copied {
            continue;
        }
        if in_word(&input[..start]) {
            continue;
        }
        let mut at = start;
        let mut name = start;
        let mut matched = true;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                let after = input[at..].trim_start_matches(sep);
                if after.len() == input.len() - at {
                    matched = false;
                    break;
                }
                at = input.len() - after.len();
            }
            name = at;
            match component_end(&input[at..], part) {
                Some(len) => at += len,
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if matched && ends_component(&input[at..]) {
            out.push_str(&input[copied..name]);
            out.push_str("<user>");
            copied = at;
        }
    }
    out.push_str(&input[copied..]);
    out
}

fn own_profile() -> Option<&'static str> {
    static PROFILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROFILE
        .get_or_init(|| std::env::var("USERPROFILE").ok().filter(|p| !p.trim().is_empty()))
        .as_deref()
}

fn redact(input: &str, profile: Option<&str>) -> String {
    match profile {
        Some(profile) => sanitize_text(&redact_profile(input, profile)),
        None => sanitize_text(input),
    }
}

pub fn text(input: &str) -> Cow<'_, str> {
    if input.contains(['/', '\\']) {
        Cow::Owned(redact(input, own_profile()))
    } else {
        Cow::Borrowed(input)
    }
}

pub struct Redacted<W>(pub W);

impl<W: Write> Write for Redacted<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match std::str::from_utf8(bytes) {
            Ok(line) => self.0.write_all(text(line).as_bytes())?,
            Err(_) => self.0.write_all(bytes)?,
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {
        ::std::println!("{}", $crate::redact::text(&::std::format!($($arg)*)))
    };
}

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn a_log_line_is_redacted_whole_and_counted_as_given() {
        let line = "\x1b[3mpath\x1b[0m\x1b[2m=\x1b[0mC:\\Users\\Example Name\\x \x1b[3mdir\x1b[0m=\x1b[0m/home/example\x1b[0m\n";
        let mut out = Redacted(Vec::new());
        assert_eq!(out.write(line.as_bytes()).unwrap(), line.len());
        assert_eq!(
            String::from_utf8(out.0).unwrap(),
            "\x1b[3mpath\x1b[0m\x1b[2m=\x1b[0mC:\\Users\\<user>\\x \x1b[3mdir\x1b[0m=\x1b[0m/home/<user>\x1b[0m\n"
        );
    }

    #[test]
    fn a_profile_after_a_colour_sequence_is_found() {
        assert_eq!(
            redact("\x1b[0mD:\\Profiles\\Alice\x1b[0m", Some(r"D:\Profiles\Alice")),
            "\x1b[0mD:\\Profiles\\<user>\x1b[0m"
        );
        assert!(in_word("form"));
        assert!(!in_word("\x1b[1;31m"));
    }

    #[test]
    fn text_without_a_path_is_passed_on_as_it_is() {
        assert!(matches!(text("frame 12: 54.5 ms"), Cow::Borrowed("frame 12: 54.5 ms")));
        let mut out = Redacted(Vec::new());
        out.write_all(&[0xFF, b'/', 0xFE]).unwrap();
        assert_eq!(out.0, [0xFF, b'/', 0xFE]);
    }
}

#[cfg(test)]
mod profile_redaction_tests {
    use super::{redact, redact_profile};

    #[test]
    fn a_profile_outside_users_is_redacted_by_its_exact_path() {
        let profile = r"D:\Profiles\Alice";
        for (input, expected) in [
            (r"cache D:\Profiles\Alice\AppData\Local\leila", r"cache D:\Profiles\<user>\AppData\Local\leila"),
            (r"d:/profiles/ALICE/x", r"d:/profiles/<user>/x"),
            (r#"{"path":"D:\\Profiles\\Alice\\file"}"#, r#"{"path":"D:\\Profiles\\<user>\\file"}"#),
            ("folder=D:\\Profiles\\Alice\r\nnext", "folder=D:\\Profiles\\<user>\r\nnext"),
            (r"D:\Profiles\Alice: access denied", r"D:\Profiles\<user>: access denied"),
            (r"D:\Profiles\Alice", r"D:\Profiles\<user>"),
            (r"a D:\Profiles\Alice\x b D:/Profiles/Alice/y", r"a D:\Profiles\<user>\x b D:/Profiles/<user>/y"),
            (r"left D:\Profiles\Alice.", r"left D:\Profiles\<user>."),
        ] {
            assert_eq!(redact_profile(input, profile), expected);
            assert_eq!(redact_profile(expected, profile), expected);
            assert_eq!(redact(input, Some(profile)), expected);
        }
    }

    #[test]
    fn a_longer_name_that_starts_alike_is_left_alone() {
        let profile = r"D:\Profiles\Alice";
        for input in [
            r"D:\Profiles\Alice2\file",
            r"D:\Profiles\Alice.bak\file",
            r"D:\Profiles\Alice_old",
            r"D:\Profiles\Alicia\file",
            r"XD:\Profiles\Alice\file",
            r"D:\Profiles2\Alice\file",
            r"D:\Profiles",
            r"Alice opened D:\Profiles",
            "",
        ] {
            assert_eq!(redact_profile(input, profile), input, "{input}");
        }
    }

    #[test]
    fn short_and_unicode_names_and_other_drives_are_redacted() {
        assert_eq!(redact_profile(r"E:\P\A\log", r"E:\P\A"), r"E:\P\<user>\log");
        assert_eq!(redact_profile(r"E:\P\AB\log", r"E:\P\A"), r"E:\P\AB\log");
        assert_eq!(
            redact_profile(r"x:\хранилище\ЖЕНЯ\play.log", r"X:\Хранилище\Женя"),
            r"x:\хранилище\<user>\play.log"
        );
        assert_eq!(
            redact_profile(r"\\server\share\Tést-user\cache", r"\\server\share\Tést-user"),
            r"\\server\share\<user>\cache"
        );
    }

    #[test]
    fn a_profile_with_no_folder_above_it_redacts_nothing() {
        for profile in ["", "Alice", r"D:\", "/"] {
            assert_eq!(redact_profile(r"D:\ Alice D:\Alice", profile), r"D:\ Alice D:\Alice");
        }
    }

    #[test]
    fn the_exact_path_and_the_common_folders_are_both_redacted() {
        let line = r"C:\Users\Bob\x and D:\Profiles\Alice\y";
        assert_eq!(
            redact(line, Some(r"D:\Profiles\Alice")),
            r"C:\Users\<user>\x and D:\Profiles\<user>\y"
        );
        assert_eq!(redact(line, None), r"C:\Users\<user>\x and D:\Profiles\Alice\y");
        assert_eq!(
            redact(r"C:\Users\Alice\x", Some(r"C:\Users\Alice")),
            r"C:\Users\<user>\x"
        );
    }
}
