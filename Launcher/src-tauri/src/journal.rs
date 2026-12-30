use std::io::Write;
use std::path::{Path, PathBuf};

const NAME: &str = "launcher.log";
const SIZE_MAX: u64 = 256 << 10;
const LINE_MAX: usize = 600;

pub(crate) fn time(secs: u64) -> String {
    let (y, m, d) = crate::share::civil((secs / 86_400) as i64);
    let rest = secs % 86_400;
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rest / 3600, rest / 60 % 60, rest % 60)
}

fn without_names(text: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| h.len() > 3) else { return text.to_string() };
    let (lower, wanted) = (text.to_ascii_lowercase(), home.to_ascii_lowercase());
    let mut out = String::new();
    let mut from = 0;
    while let Some(found) = lower[from..].find(&wanted) {
        out.push_str(&text[from..from + found]);
        out.push_str("[home]");
        from += found + wanted.len();
    }
    out.push_str(&text[from..]);
    out
}

fn trim(path: &Path) {
    if std::fs::metadata(path).map_or(0, |m| m.len()) <= SIZE_MAX {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else { return };
    let half = &bytes[bytes.len() - SIZE_MAX as usize / 2..];
    let start = half.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
    let _ = std::fs::write(path, &half[start..]);
}

pub fn note(logs: &Path, text: &str) {
    if std::fs::create_dir_all(logs).is_err() {
        return;
    }
    let path: PathBuf = logs.join(NAME);
    trim(&path);
    let home = std::env::var("USERPROFILE").ok();
    let line: String = without_names(text, home.as_deref()).replace(['\r', '\n'], " ").chars().take(LINE_MAX).collect();
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}  {line}", time(secs));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_dated_short_and_without_the_home_folder() {
        let dir = std::env::temp_dir().join(format!("leila-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        note(&dir, "start failed\nsecond line");
        note(&dir, &"x".repeat(5000));
        let text = std::fs::read_to_string(dir.join(NAME)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" UTC  start failed second line") && lines[0].starts_with("20"));
        assert!(lines[1].len() < LINE_MAX + 40);
        assert_eq!(without_names(r"C:\Users\Someone\AppData: denied, c:\users\someone\x", Some(r"C:\Users\Someone")), r"[home]\AppData: denied, [home]\x");
        assert_eq!(without_names("nothing here", None), "nothing here");

        std::fs::write(dir.join(NAME), "an old line\n".repeat(30_000)).unwrap();
        note(&dir, "newest");
        let text = std::fs::read_to_string(dir.join(NAME)).unwrap();
        assert!((text.len() as u64) < SIZE_MAX && text.starts_with("an old line\n") && text.trim_end().ends_with("newest"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn times_are_readable() {
        assert_eq!(time(1_700_000_000), "2023-11-14 22:13:20 UTC");
    }
}
