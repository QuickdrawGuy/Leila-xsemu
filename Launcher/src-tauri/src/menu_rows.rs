use crate::{config::Config, controls, engine_ini, one_setting};
use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Deserialize)]
struct Row {
    key: String,
    file: String,
    choices: Vec<(String, String)>,
}

fn rows() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| serde_json::from_str(include_str!("../../src/lib/menu-rows.json")).expect("bundled menu rows"))
}

impl Row {
    fn usual(&self) -> &str {
        &self.choices[0].0
    }

    fn shown(&self, found: Option<String>) -> String {
        let found = found.filter(|v| !v.is_empty() && v != "default").unwrap_or_else(|| self.usual().into());
        self.choices.iter().find(|(v, _)| v.eq_ignore_ascii_case(&found)).map_or(found, |(v, _)| v.clone())
    }
}

const OUTPUT: &str = "sound_device";

pub fn get(cfg: &Config) -> Vec<(String, Option<String>)> {
    let settings = engine_ini::read(&cfg.data_dir()).unwrap_or_default();
    let mut out: Vec<_> = rows()
        .iter()
        .map(|row| {
            let found = match row.file.as_str() {
                "menu" => one_setting::menu_value(&cfg.data_dir(), &row.key),
                "controls" => controls::value(cfg, &row.key),
                _ => engine_ini::value_in(&settings, &row.key),
            };
            (row.key.clone(), Some(row.shown(found)))
        })
        .collect();
    out.push(("graphics_card".into(), Some(one_setting::menu_value(&cfg.data_dir(), "graphics_card").unwrap_or_default())));
    out.push((OUTPUT.into(), Some(one_setting::menu_value(&cfg.data_dir(), OUTPUT).unwrap_or_default())));
    out.extend(["frame_warp", "ray_reconstruction", "foveation"].map(|key| (key.to_owned(), engine_ini::value_in(&settings, key))));
    out
}

pub fn set(cfg: &Config, key: &str, value: &str) -> Option<Result<(), String>> {
    if key == "frame_warp" {
        let known = matches!(value, "native" | "off");
        return Some(if known { engine_ini::write(&cfg.data_dir(), &[("picture", "frame_warp", value.into())]) } else { Err(format!("{value} is not a value of {key}")) });
    }
    if key == "graphics_card" {
        let known = value.is_empty() || crate::system::cards().iter().any(|(id, _)| id == value);
        return Some(if known { one_setting::set_menu_value(&cfg.data_dir(), key, value) } else { Err("This graphics card is not in the PC any more.".into()) });
    }
    if key == OUTPUT {
        let kept = one_setting::menu_value(&cfg.data_dir(), OUTPUT);
        let known = value.is_empty() || kept.as_deref() == Some(value) || crate::sound::outputs().iter().any(|name| name == value);
        return Some(if known { one_setting::set_menu_value(&cfg.data_dir(), key, value) } else { Err("This sound output is not connected any more.".into()) });
    }
    let row = rows().iter().find(|r| r.key == key)?;
    if !row.choices.iter().any(|(v, _)| v == value) {
        return Some(Err(format!("{value} is not a value of {key}")));
    }
    let usual = value == row.usual();
    Some(match row.file.as_str() {
        "menu" => one_setting::set_menu_value(&cfg.data_dir(), key, if usual { "" } else { value }),
        "controls" => controls::set_value(cfg, key, (!usual).then_some(value)),
        section => engine_ini::write(&cfg.data_dir(), &[(if section == "untested" { "untested" } else { "picture" }, key, value.into())]),
    })
}

pub fn reset(cfg: &Config) -> Result<(), String> {
    let now = get(cfg);
    let changed = |key: &str, usual: &str| now.iter().any(|(k, v)| k == key && v.as_deref().is_some_and(|v| v != usual));
    for row in rows().iter().filter(|r| r.key != "language" && changed(&r.key, r.usual())) {
        set(cfg, &row.key, row.usual()).unwrap_or(Ok(()))?;
    }
    if changed("graphics_card", "") {
        set(cfg, "graphics_card", "").unwrap_or(Ok(()))?;
    }
    if changed(OUTPUT, "") {
        set(cfg, OUTPUT, "").unwrap_or(Ok(()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn written(text: &str, title: &str) -> bool {
        [format!("title=\"{title}\""), format!("title: \"{title}\""), format!("[\"{title}\""), format!("data-row=\"{title}\"")].iter().any(|w| text.contains(w))
    }

    fn sources() -> String {
        [
            include_str!("../../src/screens/Settings.tsx"),
            include_str!("../../src/lib/graphics.ts"),
            include_str!("../../src/lib/fixes.ts"),
            include_str!("../../src/i18n/en.ts"),
            include_str!("../../src/components/FrameRows.tsx"),
            include_str!("../../src/components/FrameWarpRow.tsx"),
            include_str!("../../src/components/PresetPicker.tsx"),
        ]
        .concat()
    }

    #[test]
    fn every_option_of_the_engine_has_a_row_in_the_launcher() {
        let own: BTreeMap<String, String> = serde_json::from_str(include_str!("../../src/lib/option-rows.json")).unwrap();
        let text = sources();
        let listed: BTreeSet<&str> = include_str!("../testdata/menu-options.txt").lines().map(|l| l.split_once(' ').unwrap().1).collect();
        for key in &listed {
            let here = rows().iter().any(|r| r.key == *key);
            let title = own.get(*key);
            assert!(here || title.is_some(), "{key} has no row in the launcher");
            assert!(!(here && title.is_some()), "{key} is listed twice");
            if let Some(title) = title {
                assert!(written(&text, title), "{key}: no row named {title}");
            }
        }
        for key in own.keys().map(String::as_str).chain(rows().iter().map(|r| r.key.as_str())) {
            assert!(listed.contains(key), "{key} is not an option of the engine");
        }
    }

    #[test]
    fn every_row_stands_on_a_page_that_the_launcher_draws() {
        #[derive(Deserialize)]
        struct Placed {
            card: String,
            title: String,
            hint: String,
        }
        let placed: Vec<Placed> = serde_json::from_str(include_str!("../../src/lib/menu-rows.json")).unwrap();
        let text = sources();
        let titles: BTreeSet<_> = placed.iter().map(|p| &p.title).collect();
        assert_eq!(titles.len(), placed.len());
        for p in &placed {
            assert!(text.contains(&format!("menuRows(\"{}\")", p.card)), "{}", p.card);
            assert!(!p.hint.is_empty());
        }
    }

    #[test]
    fn every_jump_leads_to_a_row() {
        let text = sources();
        let jumps = [include_str!("../../src/lib/new-rows.ts"), include_str!("../../src/components/OnNow.tsx")].concat();
        let own: Vec<String> = serde_json::from_str::<Vec<serde_json::Value>>(include_str!("../../src/lib/menu-rows.json")).unwrap().iter().map(|r| r["title"].as_str().unwrap().to_owned()).collect();
        let mut seen = 0;
        for title in jumps.split("row: \"").skip(1).map(|t| t.split('"').next().unwrap()) {
            assert!(own.iter().any(|t| t == title) || written(&text, title), "{title}");
            seen += 1;
        }
        assert!(seen > 20);
    }

    #[test]
    fn a_choice_goes_into_the_file_that_the_menu_reads_and_back() {
        let dir = std::env::temp_dir().join(format!("leila-menu-rows-{}", std::process::id()));
        let cfg = Config { install_dir: dir.clone(), ..Default::default() };
        std::fs::create_dir_all(cfg.data_dir().join("7952987A").join("saves")).unwrap();
        for row in rows() {
            let now = || get(&cfg).into_iter().find(|(k, _)| *k == row.key).unwrap().1.unwrap();
            assert_eq!(now(), row.usual(), "{}", row.key);
            for (value, _) in row.choices.iter().rev() {
                set(&cfg, &row.key, value).unwrap().unwrap();
                assert_eq!(now(), *value, "{}", row.key);
            }
            set(&cfg, &row.key, &row.choices.last().unwrap().0).unwrap().unwrap();
            assert!(set(&cfg, &row.key, "nothing like this").unwrap().is_err());
        }
        reset(&cfg).unwrap();
        for (row, (key, value)) in rows().iter().zip(get(&cfg)) {
            assert_eq!(row.key, key);
            assert_eq!(value.as_deref() == Some(row.usual()), key != "language", "{key}");
        }
        assert!(set(&cfg, "rain", "1").is_none());
        let output = || get(&cfg).into_iter().find(|(k, _)| k == OUTPUT).unwrap().1.unwrap();
        assert_eq!(output(), "");
        assert!(set(&cfg, OUTPUT, "No such output").unwrap().is_err());
        one_setting::set_menu_value(&cfg.data_dir(), OUTPUT, "Unplugged (USB)").unwrap();
        assert!(set(&cfg, OUTPUT, "Unplugged (USB)").unwrap().is_ok());
        assert_eq!(output(), "Unplugged (USB)");
        set(&cfg, OUTPUT, "").unwrap().unwrap();
        assert_eq!(output(), "");
        let menu = std::fs::read_to_string(cfg.data_dir().join("7952987A").join("menu_style.ini")).unwrap();
        assert_eq!(menu.trim(), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
