use std::sync::Mutex;

use leila_game::settings::{SETTINGS, Setting, When, renamed_key};
use leila_gpu::flip::{Took, settings_took, take_settings};

use super::{Pick, State, file, menu, parse};

struct Pair {
    option: usize,
    sides: [Pick; 2],
    given: [Option<String>; 2],
}

struct Plan {
    pairs: Vec<Pair>,
    side: usize,
    made: usize,
}

static PLAN: Mutex<Option<Plan>> = Mutex::new(None);

fn sides(def: &Setting, text: &str) -> Result<[Pick; 2], String> {
    let mut fits = text
        .match_indices('/')
        .filter_map(|(at, _)| Some([parse(def, text[..at].trim())?, parse(def, text[at + 1..].trim())?]));
    match (fits.next(), fits.next()) {
        (None, _) => Err(format!("`{text}` is not two of its values with a / between ({})", file::values(def))),
        (Some(_), Some(_)) => Err(format!("`{text}` can be read in more than one way")),
        (Some([a, b]), None) if a == b => Err(format!("`{text}` is the same value twice")),
        (Some(sides), None) => Ok(sides),
    }
}

fn pair(s: &State, text: &str) -> Result<Pair, String> {
    let (key, values) = text.split_once('=').ok_or("not `key=a/b`")?;
    let key = key.trim();
    let key = renamed_key(key).unwrap_or(key);
    let option = s.opts.iter().position(|o| o.def.key == key).ok_or("no such setting")?;
    let opt = &s.opts[option];
    let sides = sides(opt.def, values.trim())?;
    if opt.env.is_some() {
        return Err(format!("{} fixes it", opt.def.env.unwrap_or_default()));
    }
    if super::lod_option(opt.def.key) && sides.contains(&None) {
        return Err("the title may keep the last number with `default`, name two numbers".to_owned());
    }
    match opt.when(s.live) {
        When::Now => Ok(Pair { option, sides, given: [None, None] }),
        When::Reset => Err("it takes the title's frame reset, compare two runs".to_owned()),
        When::Start(why) => Err(format!("it takes effect at the next start ({why}), compare two runs")),
    }
}

fn read(s: &State, text: &str) -> (Vec<Pair>, Vec<String>) {
    let (mut pairs, mut refused) = (Vec::<Pair>::new(), Vec::new());
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match pair(s, part) {
            Ok(p) if pairs.iter().any(|q| q.option == p.option) => refused.push(format!("{part}: named twice")),
            Ok(p) => pairs.push(p),
            Err(why) => refused.push(format!("{part}: {why}")),
        }
    }
    (pairs, refused)
}

fn plan(s: &State) -> Plan {
    let text = std::env::var("LEILA_FLIP_SETTINGS").unwrap_or_default();
    let (pairs, refused) = read(s, &text);
    for why in refused {
        tracing::warn!("LEILA_FLIP_SETTINGS: not switched: {why}");
    }
    let side = |i: usize| {
        let all: Vec<String> =
            pairs.iter().map(|p| format!("{}={}", s.opts[p.option].def.key, s.opts[p.option].text(p.sides[i]))).collect();
        all.join(", ")
    };
    if pairs.is_empty() {
        tracing::warn!("LEILA_FLIP_SETTINGS: nothing to switch");
    } else {
        tracing::info!("flip settings (LEILA_FLIP): [settings] has {}; every other stretch {}", side(1), side(0));
    }
    Plan { pairs, side: 0, made: 0 }
}

fn give(s: &mut State, plan: &mut Plan, side: usize) {
    plan.side = side;
    for p in &mut plan.pairs {
        menu::give(s, p.option, p.sides[side]);
        let opt = &s.opts[p.option];
        if !opt.def.target.in_block() {
            p.given[side] = Some(opt.text(p.sides[side]));
        }
    }
}

pub(super) fn queue(s: &mut State) -> bool {
    if !s.applied {
        return false;
    }
    let Some(second) = take_settings() else { return false };
    let mut held = PLAN.lock().unwrap_or_else(|e| e.into_inner());
    let plan = held.get_or_insert_with(|| plan(s));
    if plan.pairs.is_empty() {
        settings_took(Took::Refused);
        return false;
    }
    give(s, plan, usize::from(second));
    true
}

fn note(plan: &mut Plan, values: &[String]) -> Vec<&'static str> {
    let mut same = Vec::new();
    for p in &mut plan.pairs {
        let key = SETTINGS[p.option].key;
        let now = values.iter().find_map(|v| v.strip_prefix(key)?.strip_prefix('='));
        let known = p.given.iter().all(Option::is_some);
        if let Some(now) = now {
            p.given[plan.side] = Some(now.to_owned());
        }
        if !known && p.given[0].is_some() && p.given[0] == p.given[1] {
            same.push(key);
        }
    }
    same
}

pub(super) fn report(values: &[String], changed: bool) {
    let mut held = PLAN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(plan) = held.as_mut() else { return };
    for key in note(plan, values) {
        tracing::warn!("LEILA_FLIP_SETTINGS: {key} is the same for the title with both values: it compares nothing");
    }
    let ours = plan.pairs.iter().any(|p| !SETTINGS[p.option].target.in_block());
    let took = if changed || ours || plan.made == 0 { Took::Given } else { Took::NoChange };
    plan.made += 1;
    settings_took(took);
    let now: Vec<String> = plan
        .pairs
        .iter()
        .map(|p| format!("{}={}", SETTINGS[p.option].key, p.given[plan.side].as_deref().unwrap_or("as before")))
        .collect();
    tracing::info!(
        "flip settings (LEILA_FLIP): the {} values handed over: {}{}",
        ["first", "second"][plan.side],
        now.join(", "),
        if changed { "" } else { " (the title took no change)" }
    );
}

#[cfg(test)]
mod tests {
    use super::super::Opt;
    use super::*;

    fn state(live: bool) -> State {
        State {
            path: std::env::temp_dir().join("leila-flip-none").join("settings.ini"),
            file: file::File::parse("[untested]\nwater_quality = high\n"),
            opts: SETTINGS
                .iter()
                .map(|def| Opt { def, wanted: None, running: None, queued: None, kept: false, title: None, env: None, host: None })
                .collect(),
            menu: Default::default(),
            manager: None,
            live,
            applied: true,
        }
    }

    fn at(key: &str) -> usize {
        SETTINGS.iter().position(|d| d.key == key).unwrap()
    }

    #[test]
    fn two_values_are_read_whatever_slashes_they_have() {
        let def = &SETTINGS[at("water_quality")];
        assert_eq!(sides(def, "high/default"), Ok([Some(2), None]));
        assert_eq!(sides(def, "Low / 3"), Ok([Some(0), Some(3)]));
        let scale = &SETTINGS[at("scaling_mode")];
        assert_eq!(sides(scale, "1/2/2/3"), Ok([Some(1), Some(2)]));
        assert_eq!(sides(scale, "default/1/2"), Ok([None, Some(1)]));
        assert!(sides(scale, "1/2/3").is_err(), "1 and 2/3, or 1/2 and 3");
        for wrong in ["high", "high/", "high/best", "high/high", "high/2", ""] {
            assert!(sides(def, wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn only_what_takes_effect_at_once_is_switched() {
        let mut s = state(true);
        s.opts[at("rt_dynamic_shadows")].env = Some(("on".to_owned(), 1.0));
        let text = "grass_lod=0.5/default, lod_scale=1/2, mirror_quality=medium/high, resolution=default/1920x1080, \
                    rt_dynamic_shadows=off/on, no_such=1/2, grass_lod, grass_lod=1/2,";
        let (pairs, refused) = read(&s, text);
        let keys: Vec<_> = pairs.iter().map(|p| SETTINGS[p.option].key).collect();
        assert_eq!(keys, ["grass_lod", "object_detail_distance"]);
        assert_eq!(refused.len(), 6, "{refused:?}");
        let (pairs, refused) = read(&s, "object_detail_distance=0.5/default");
        assert_eq!((pairs.len(), refused.len()), (0, 1));
        let (pairs, refused) = read(&state(false), "grass_lod=0.5/default");
        assert_eq!((pairs.len(), refused.len()), (0, 1));
    }

    #[test]
    fn the_values_are_queued_and_the_file_stays() {
        let mut s = state(true);
        let water = at("water_quality");
        let (pairs, _) = read(&s, "water_quality=high/default");
        let mut plan = Plan { pairs, side: 0, made: 0 };
        let before = s.file.text();
        for (side, pick) in [(1, None), (0, Some(2))] {
            give(&mut s, &mut plan, side);
            assert_eq!(s.opts[water].queued, Some(pick));
        }
        assert_eq!((s.opts[water].wanted, s.file.text(), s.path.exists()), (None, before, false));
    }

    #[test]
    fn distance_people_and_vehicles_can_be_switched() {
        let _alone = crate::population::ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let text = "draw_scale=50%/default, crowd_density=50%/100%, traffic_density=default/0%";
        let mut s = state(true);
        let (pairs, refused) = read(&s, text);
        assert_eq!((pairs.len(), refused), (3, Vec::new()));
        let mut plan = Plan { pairs, side: 0, made: 0 };
        give(&mut s, &mut plan, 1);
        assert_eq!(s.opts[at("draw_scale")].queued, Some(None));
        assert_eq!((s.opts[at("crowd_density")].running, s.opts[at("traffic_density")].running), (Some(5), Some(0)));
        assert!(note(&mut plan, &["draw_scale=100%".to_owned()]).is_empty());
        assert_eq!(plan.pairs[0].given[1].as_deref(), Some("100%"));
        give(&mut s, &mut plan, 0);
        menu::give(&mut s, at("crowd_density"), None);
        assert_eq!(read(&state(false), text).0.len(), 2);
    }

    #[test]
    fn a_setting_the_title_holds_at_one_value_is_found_once() {
        let (pairs, _) = read(&state(true), "alpha_transmission=high/default,grass_lod=0.5/1");
        let mut plan = Plan { pairs, side: 0, made: 0 };
        let values = |light: &str, grass: &str| [format!("alpha_transmission={light}"), format!("grass_lod={grass}")];
        assert!(note(&mut plan, &values("medium", "0.5")).is_empty());
        plan.side = 1;
        assert_eq!(note(&mut plan, &values("medium", "1")), ["alpha_transmission"]);
        assert!(note(&mut plan, &values("medium", "1")).is_empty());
    }
}
