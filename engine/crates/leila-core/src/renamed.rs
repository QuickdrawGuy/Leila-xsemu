use std::path::{Path, PathBuf};

const OLD_PREFIX: &str = "VICTORY_";
const NEW_PREFIX: &str = "LEILA_";
const OLD_NAME: &str = "victory";
const NEW_NAME: &str = "leila";
const HOME_NAME: &str = "leila-engine";

pub fn new_names(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    for line in text.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        match line[indent..].strip_prefix(OLD_PREFIX) {
            Some(rest) => {
                out.push_str(&line[..indent]);
                out.push_str(NEW_PREFIX);
                out.push_str(rest);
            }
            None => out.push_str(line),
        }
    }
    out
}

pub fn carry_over() {
    carry_over_with(true);
}

pub fn carry_over_with(move_folder: bool) {
    let old: Vec<(String, std::ffi::OsString)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let rest = k.to_str()?.strip_prefix(OLD_PREFIX)?.to_owned();
            Some((format!("{NEW_PREFIX}{rest}"), v))
        })
        .collect();
    for (name, value) in old {
        if std::env::var_os(&name).is_none() {
            unsafe { std::env::set_var(name, value) };
        }
    }
    let home = match crate::config::home_override() {
        Some(home) => home,
        None => {
            let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return };
            if !move_folder {
                return;
            }
            base.join(HOME_NAME)
        }
    };
    carry_settings(&home);
}

fn carry_settings(home: &Path) {
    let old = home.join(format!("{OLD_NAME}-settings.txt"));
    let new = home.join(format!("{NEW_NAME}-settings.txt"));
    if new.exists() {
        return;
    }
    if let Ok(text) = std::fs::read_to_string(&old) {
        let _ = std::fs::write(&new, new_names(&text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_setting_names_become_the_new_ones() {
        let text = "VICTORY_MENU_RES=1440\r\n  VICTORY_TEX_PARK=1\n# VICTORY_NOTE\nOTHER=VICTORY_X\nLEILA_A=2";
        assert_eq!(
            new_names(text),
            "LEILA_MENU_RES=1440\r\n  LEILA_TEX_PARK=1\n# VICTORY_NOTE\nOTHER=VICTORY_X\nLEILA_A=2"
        );
    }

    #[test]
    fn an_old_settings_file_is_copied_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("victory-settings.txt");
        let new = dir.path().join("leila-settings.txt");
        std::fs::write(&old, "VICTORY_MENU_RES=4k\n").unwrap();
        carry_settings(dir.path());
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "LEILA_MENU_RES=4k\n");
        assert!(old.is_file());
        std::fs::write(&new, "LEILA_MENU_RES=1440\n").unwrap();
        carry_settings(dir.path());
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "LEILA_MENU_RES=1440\n");
    }
}
