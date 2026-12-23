use crate::{config::Options, system::Specs};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Fix {
    switch: String,
    title: String,
    description: String,
    cost: String,
    cards: String,
    note: Option<String>,
    vendor: Option<String>,
    #[serde(default)]
    experimental: bool,
    #[serde(default)]
    manual_only: bool,
    default: bool,
    on: String,
    off: Option<String>,
}

fn parse(data: &str) -> Option<Vec<Fix>> {
    let list: Vec<Fix> = serde_json::from_str(data).ok()?;
    let mut keys = HashSet::new();
    if list.is_empty() || list.len() > 128 {
        return None;
    }
    for fix in &list {
        let key = fix.switch.strip_prefix("LEILA_")?;
        if crate::switches::fixed(&fix.switch)
            || key.is_empty() || key.len() > 64 || !keys.insert(&fix.switch)
            || !key.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            || [ "_DIR", "_PATH", "_DLL", "_FILE", "_EXE", "_HOME", "_NAME" ].iter().any(|s| key.contains(s))
            || [&fix.title, &fix.description, &fix.cost, &fix.cards].iter().any(|s| s.trim().is_empty())
            || fix.off.as_ref() == Some(&fix.on)
        {
            return None;
        }
        for value in std::iter::once(&fix.on).chain(&fix.off) {
            if value.is_empty() || value.len() > 32 || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return None;
            }
        }
    }
    if !["LEILA_DS_TRIGGERS", "LEILA_FG_HUDLESS"].iter()
        .all(|key| list.iter().any(|f| f.switch == *key)) {
        return None;
    }
    Some(list)
}

pub fn catalog() -> &'static [Fix] {
    static DATA: OnceLock<Vec<Fix>> = OnceLock::new();
    DATA.get_or_init(|| {
        parse(include_str!("../fixes.json")).expect("bundled fixes list")
    })
}

pub fn known(switch: &str) -> bool {
    catalog().iter().any(|fix| fix.switch == switch)
}

impl Fix {
    #[cfg(test)]
    pub fn switch(&self) -> &str {
        &self.switch
    }

    fn applies(&self, specs: &Specs) -> bool {
        self.vendor.as_ref().is_none_or(|v| specs.gpu.as_ref().is_some_and(|g| g.vendor == *v))
    }

    fn recommended(&self) -> bool {
        self.default && !self.manual_only
    }

    fn enabled(&self, o: &Options) -> bool {
        match self.switch.as_str() {
            "LEILA_DS_TRIGGERS" => o.triggers == "1",
            "LEILA_FG_HUDLESS" => o.hudless,
            _ => o.fixes.get(&self.switch).copied().unwrap_or_else(|| self.recommended()),
        }
    }

    fn value(&self, o: &Options) -> Option<&str> {
        if self.switch == "LEILA_DS_TRIGGERS" && o.triggers == "0" {
            return Some("0");
        }
        match (self.enabled(o), self.default) {
            (true, false) => Some(&self.on),
            (false, true) => self.off.as_deref(),
            _ => None,
        }
    }
}

pub fn reset(o: &mut Options) {
    o.fixes.clear();
    for fix in catalog() {
        let on = fix.recommended();
        match fix.switch.as_str() {
            "LEILA_DS_TRIGGERS" => o.triggers = if on { "1" } else { "auto" }.into(),
            "LEILA_FG_HUDLESS" => o.hudless = on,
            _ => {}
        }
    }
}

pub fn switches(o: &Options, specs: &Specs) -> Vec<(String, String)> {
    catalog().iter()
        .filter(|f| f.applies(specs))
        .filter_map(|f| Some((f.switch.clone(), f.value(o)?.to_owned())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, launch, system::Gpu};
    use std::collections::HashMap;

    fn pc() -> Specs {
        Specs { cpu: String::new(), cores: 8, threads: 8, avx2: true, avx512: false, avx2_half: false,
            ram_mb: 16384, os: String::new(), os_build: 26100,
            gpu: Some(Gpu { name: "RTX 3070".into(), vendor: "NVIDIA".into(), vram_mb: 8192, device_id: 0, shared_mb: 0, integrated: false }),
            hybrid: false, on_battery: false, battery_saver: false, page_file: None,
            platform: Default::default() }
    }

    #[test]
    fn the_flicker_fix_does_both_parts() {
        let mut cfg = Config::default();
        let plain = launch::environment(&cfg, &pc());
        assert!(!plain.iter().any(|(k, _)| k == "LEILA_DOF"));
        cfg.options.fixes.insert("LEILA_DOF".into(), true);
        let mut fixed = launch::environment(&cfg, &pc());
        let gone: Vec<_> = plain.iter().filter(|e| !fixed.contains(e)).map(|(k, _)| k.as_str()).collect();
        assert_eq!(gone.len(), crate::switches::FLICKER_FIX_OFF.len());
        assert!(gone.iter().all(|k| crate::switches::FLICKER_FIX_OFF.contains(k)));
        fixed.retain(|e| !plain.contains(e));
        assert_eq!(fixed, [("LEILA_DOF".to_string(), "0".to_string())]);
    }

    #[test]
    fn the_safe_picture_leaves_out_the_untested_switches() {
        let mut cfg = Config::default();
        cfg.options.fixes.insert("LEILA_SAFE_PICTURE".into(), true);
        let env = |s: &Specs| launch::environment(&cfg, s).into_iter().collect::<HashMap<_, _>>();
        let mut radeon = pc();
        radeon.gpu = Some(Gpu { name: "AMD Radeon RX 9070 XT".into(), vendor: "AMD".into(), ..pc().gpu.unwrap() });
        let amd = env(&radeon);
        assert!(!amd.contains_key("LEILA_FAST_FP") && !amd.contains_key("LEILA_ASYNC_COMPUTE") && !amd.contains_key("LEILA_SAFE_PICTURE"));
        assert_eq!(amd["LEILA_HEAP_HOLD"], "1");
        assert!(!env(&pc()).contains_key("LEILA_FAST_FP"));
        assert_eq!(amd["LEILA_SHADER_REPLACE"], "0");
        for key in crate::switches::SAFE_PICTURE_OFF {
            assert_eq!(amd.contains_key(*key), crate::switches::RADEON_WATER_NEEDS.contains(key), "{key}");
            assert!(!env(&pc()).contains_key(*key), "{key}");
        }
        for key in crate::switches::WATER_FIX {
            assert_eq!(amd[*key], "1", "{key}");
        }
        assert_eq!(env(&pc())["LEILA_SHADER_REPLACE"], "0");
        cfg.options.fixes.remove("LEILA_SAFE_PICTURE");
        let plain = launch::environment(&cfg, &radeon);
        assert!(!plain.iter().any(|(k, _)| k == "LEILA_SHADER_REPLACE" || k == "LEILA_WATER_CLEAR"));
        cfg.options.fixes.insert("LEILA_WATER_UNWRITTEN".into(), true);
        let water = launch::environment(&cfg, &pc());
        for key in crate::switches::WATER_FIX {
            assert_eq!(water.iter().filter(|(k, v)| k == key && v == "1").count(), 1, "{key}");
        }
    }

    fn sent(cfg: &Config, pc: &Specs) -> HashMap<String, String> {
        launch::switches(cfg, pc).into_iter().collect()
    }

    #[test]
    fn untouched_fixes_send_nothing() {
        let e = sent(&Config::default(), &pc());
        for fix in catalog() {
            assert!(!e.contains_key(fix.switch()), "{}", fix.switch());
            assert!(!crate::switches::fixed(fix.switch()));
        }
    }

    #[test]
    fn every_changed_fix_reaches_the_engine() {
        let mut nv = pc();
        for vendor in ["NVIDIA", "AMD"] {
            nv.gpu.as_mut().unwrap().vendor = vendor.into();
            for fix in catalog() {
                let mut cfg = Config::default();
                let on = !fix.recommended();
                match fix.switch() {
                    "LEILA_DS_TRIGGERS" => cfg.options.triggers = "1".into(),
                    "LEILA_FG_HUDLESS" => cfg.options.hudless = on,
                    key => { cfg.options.fixes.insert(key.into(), on); }
                }
                let want = if on { Some(&fix.on) } else { fix.off.as_ref() }.filter(|_| fix.applies(&nv));
                assert_eq!(sent(&cfg, &nv).get(fix.switch()), want, "{}", fix.switch());
            }
        }
    }

    #[test]
    fn unknown_fixes_are_ignored_and_reset_keeps_the_rest() {
        let mut cfg = Config::default();
        cfg.options.fixes.insert("LEILA_NOT_A_REAL_FIX".into(), true);
        cfg.options.fixes.insert("LEILA_AUDIO_LOCK".into(), false);
        let e = sent(&cfg, &pc());
        assert!(!e.contains_key("LEILA_NOT_A_REAL_FIX") && !e.contains_key("LEILA_AUDIO_LOCK"));
        cfg.options.triggers = "1".into();
        cfg.options.hudless = false;
        cfg.options.resolution = "1440".into();
        reset(&mut cfg.options);
        assert!(cfg.options.fixes.is_empty() && cfg.options.hudless);
        assert_eq!((cfg.options.triggers.as_str(), cfg.options.resolution.as_str()), ("auto", "1440"));
        cfg.options.triggers = "0".into();
        assert_eq!(sent(&cfg, &pc())["LEILA_DS_TRIGGERS"], "0");
    }

    #[test]
    fn a_list_cannot_name_folders_or_measured_switches() {
        for bad in ["LEILA_DATA_DIR", "LEILA_AUDIO_LOCK"] {
            assert!(parse(&include_str!("../fixes.json").replace("LEILA_FIX_SHORELINE", bad)).is_none());
        }
    }
}
