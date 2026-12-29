use leila_game::settings::{Page, SETTINGS, Setting, When};

pub(super) struct File {
    lines: Vec<String>,
}

pub(super) struct Entry<'a> {
    pub(super) line: usize,
    pub(super) key: &'a str,
    pub(super) value: &'a str,
}

fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

fn inline_comment(line: &str) -> Option<&str> {
    let (_, value) = line.split_once('=')?;
    let at = value.find([';', '#'])?;
    Some(value[at..].trim_end())
}

pub(super) fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

impl File {
    pub(super) fn parse(text: &str) -> File {
        File {
            lines: text
                .trim_start_matches('\u{FEFF}')
                .lines()
                .map(|l| match entry(l).and_then(|(k, _)| leila_game::settings::renamed_key(k).map(|new| (k, new))) {
                    Some((old, new)) => l.replacen(old, new, 1),
                    None => l.to_owned(),
                })
                .collect(),
        }
    }

    pub(super) fn strays(&self) -> impl Iterator<Item = usize> + '_ {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            let t = l.trim();
            let plain = t.is_empty()
                || t.starts_with([';', '#'])
                || (t.starts_with('[') && t.ends_with(']'));
            (!plain && entry(l).is_none()).then_some(i + 1)
        })
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Entry<'_>> {
        self.lines.iter().enumerate().filter_map(|(i, l)| {
            entry(l).map(|(key, value)| Entry {
                line: i + 1,
                key,
                value,
            })
        })
    }

    pub(super) fn set(&mut self, key: &str, value: &str, page: Page) {
        let line = format!("{key} = {value}");
        if let Some(i) = self
            .lines
            .iter()
            .rposition(|l| entry(l).is_some_and(|(k, _)| k == key))
        {
            self.lines[i] = match inline_comment(&self.lines[i]) {
                Some(comment) => format!("{line} {comment}"),
                None => line,
            };
            return;
        }
        let header = format!("[{}]", section(page));
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    pub(super) fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }
}

pub(super) fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers
            .windows(2)
            .all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

pub(super) fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

pub(super) fn when_localized(when: When) -> String {
    match when {
        When::Now => leila_core::i18n::text("menu.effect.now").to_owned(),
        When::Reset => leila_core::i18n::text("menu.effect.reset").to_owned(),
        When::Start(leila_game::settings::ONCE) => leila_core::i18n::text("look.console.next").to_owned(),
        When::Start(why) => leila_core::i18n::format("menu.effect.start", &[&localize_start_reason(why)]),
    }
}

fn localize_start_reason(why: &str) -> &str {
    let key = match why {
        "the title makes its window and back buffers at this size once, at start" => "setting.start_reason.resolution",
        "no hook of the condition of the settings manager's update" => "setting.start_reason.no_update_hook",
        "none of DLSS, FSR, DittoSR or XeSS is there, or no hook of the title's frame reset" => {
            "setting.start_reason.no_upscaler_or_reset"
        }
        super::NO_ROOM => "setting.start_reason.no_room",
        "the title's reflections are set up once, at the start" => "setting.start_reason.raw_reflections",
        _ => return why,
    };
    leila_core::i18n::text(key)
}

pub(super) fn default_text() -> String {
    let mut out = String::from(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F1) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    out.push_str(
        "\n; Layer settings read at startup.\n\
         [layer]\n\
         \n\
         ; Pipeline cache folder. Where compiled pipelines (the driver's blobs) and the lists of the title's\n\
         ; pipelines are kept, in place of the `pipelines` folder of the cache. A path with `;` or `#` in it\n\
         ; cannot be written here (the variable takes any).\n\
         ; Values: default, a folder's path. Takes effect at the next start. LEILA_PIPELINE_CACHE_DIR wins over it.\n\
         pipeline_cache_dir = default\n\
         \n\
         ; Keep warmed graphics pipelines resident in system RAM. Enable only on PCs with 64 GB\n\
         ; or more of installed system RAM and sufficient commit headroom.\n\
         ; Values: default (off), off, on. Takes effect at the next start. LEILA_KEEP_GRAPHICS_PIPELINES wins.\n\
         keep_graphics_pipelines = default\n\
         \n\
         ; Run as on a GPU without inline ray tracing (DXR tier 1.1): every ray of the title's\n\
         ; walks misses (no ray-traced shadow, GI or reflection hit), and the title's ray-traced\n\
         ; settings default low with sun shadow maps high. Set this or LEILA_RT=0 on a GPU below\n\
         ; DXR tier 1.1 (GTX 16 series, DXR tier 0.0 cards with LEILA_ALLOW_NO_RT). Values:\n\
         ; default, off, on. Takes effect at the next start. LEILA_RT=0 or LEILA_ALLOW_NO_RT=1 wins.\n\
         ray_tracing = default\n\
         \n\
         ; Streaming budget in MB: memory for streamed textures and geometry (the title's own when\n\
         ; default). A value also fits in menu_style.ini beside this file, set in the F1 menu, which\n\
         ; wins over this key; --stream-budget wins over both. Takes effect at the next start.\n\
         ; Values: default, a number of MB (1 to 1048576).\n\
         stream_budget = default\n\
         \n\
         ; Card memory budget in MB: the lower of this and the system's budget holds (the system's\n\
         ; when default). menu_style.ini's card_budget wins over this key; --card-budget wins over both.\n\
         ; Values: default, a number of MB (1 to 1048576). Takes effect at the next start.\n\
         card_budget = default\n\
         \n\
         ; Tier preset: values for the options above left at default. A value chosen above or a\n\
         ; LEILA_* variable wins over it. Takes effect at the next start. LEILA_PRESET wins over it.\n\
         ; Values: default (off), low-end-30, high-end-60-pt.\n\
         preset = default\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_line() {
        let file = File::parse("\u{FEFF}upscaler = fsr ; comment\n[picture]\nreflex = on\n");
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "fsr"), ("reflex", "on")]);
        assert_eq!(file.strays().count(), 0);

        let commented = File::parse("\u{FEFF}; The settings\n[picture]\n");
        assert_eq!(commented.strays().count(), 0);
    }

    #[test]
    fn an_old_key_is_read_and_saved_as_the_current_one() {
        let mut file = File::parse("[untested]\ntex_lod_scale_buildings = 0.75 ; mine\nlod_scale = 2\n");
        let keys: Vec<(String, String)> = file.entries().map(|e| (e.key.to_owned(), e.value.to_owned())).collect();
        assert_eq!(keys[0], ("texture_distance_buildings".to_owned(), "0.75".to_owned()));
        assert_eq!(keys[1], ("object_detail_distance".to_owned(), "2".to_owned()));
        file.set("texture_distance_buildings", "1", Page::Untested);
        assert_eq!(
            file.text(),
            "[untested]\ntexture_distance_buildings = 1 ; mine\nobject_detail_distance = 2\n"
        );
    }

    #[test]
    fn a_value_changed_from_the_menu_keeps_its_lines_comment() {
        let mut file = File::parse("[picture]\nupscaler = fsr ; best on my card\nreflex = on # boost stutters\nsharpening = 0.5\n");
        file.set("upscaler", "dlss", Page::Picture);
        file.set("reflex", "off", Page::Picture);
        file.set("sharpening", "0.2", Page::Picture);
        assert_eq!(
            file.text(),
            "[picture]\nupscaler = dlss ; best on my card\nreflex = off # boost stutters\nsharpening = 0.2\n"
        );
        let entries: Vec<(&str, &str)> = file.entries().map(|e| (e.key, e.value)).collect();
        assert_eq!(entries, [("upscaler", "dlss"), ("reflex", "off"), ("sharpening", "0.2")]);
    }
}
