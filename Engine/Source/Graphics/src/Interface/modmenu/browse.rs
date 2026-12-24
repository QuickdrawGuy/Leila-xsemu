use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::lists::{VEHICLES, WEAPONS};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum What {
    Kinds,
    Vehicles(usize),
    Weapons,
    Guns(usize),
    Spots,
}

pub(super) struct Browse {
    what: What,
    at: usize,
    before: usize,
    rested: (Option<Pick>, Instant, bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pick {
    Search,
    Open(What),
    Vehicle(usize, usize),
    Gun(usize, usize),
    Spot(usize),
}

struct Entry {
    icon: char,
    text: String,
    detail: String,
    pick: Pick,
}

const EXPLOSIVES: &str = "Explosives";
const RECENT: usize = 4;
const REST: Duration = Duration::from_millis(600);

#[derive(Default)]
pub(super) struct Kept {
    recent: Vec<(usize, usize)>,
    spots: Option<Vec<(String, [f32; 3])>>,
}

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT: Mutex<Kept> = Mutex::new(Kept { recent: Vec::new(), spots: None });
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

fn spots_file() -> PathBuf {
    music::store().with_file_name("spots.txt")
}

fn read_spots(text: &str) -> Vec<(String, [f32; 3])> {
    text.lines()
        .filter_map(|line| {
            let (at, name) = line.split_once('|')?;
            let at: Vec<f32> = at.split(' ').map_while(|n| n.parse().ok()).filter(|n: &f32| n.is_finite()).collect();
            Some((name.to_owned(), at.try_into().ok()?))
        })
        .collect()
}

fn write_spots(spots: &[(String, [f32; 3])]) -> String {
    spots.iter().map(|(name, at)| format!("{:.2} {:.2} {:.2}|{name}\n", at[0], at[1], at[2])).collect()
}

impl Kept {
    fn spots(&mut self) -> &mut Vec<(String, [f32; 3])> {
        self.spots.get_or_insert_with(|| std::fs::read_to_string(spots_file()).map(|t| read_spots(&t)).unwrap_or_default())
    }

    fn save(&mut self) {
        let text = write_spots(self.spots());
        let file = spots_file();
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, text);
    }
}

fn found(name: &str, words: &[String]) -> bool {
    let name = name.to_lowercase();
    words.iter().all(|w| name.contains(w.as_str()))
}

impl Leila {
    pub(super) fn open_list(&mut self, what: What) {
        self.search.clear();
        self.search_mode = false;
        let at = usize::from(what == What::Kinds);
        self.browse = Some(Browse { what, at, before: 0, rested: (None, Instant::now(), false) });
    }

    pub(super) fn let_go(&mut self) {
        if std::mem::take(&mut self.preloaded) {
            Self::ask(Ask::Preload(0));
        }
    }

    pub(super) fn hidden(&mut self) {
        self.let_go();
        if let Some(b) = &mut self.browse {
            b.rested.0 = None;
        }
    }

    pub(super) fn close_list(&mut self) {
        self.let_go();
        self.browse = None;
        self.search_mode = false;
        self.search.clear();
    }

    pub(super) fn save_spot(&mut self, waypoint: bool) {
        let status = Self::status();
        let (at, missing) = if waypoint { (status.waypoint, "Set a waypoint on the map first") } else { (status.position, "No player yet") };
        let said = match at {
            Some(at) => {
                let mut kept = kept();
                let name = format!("Spot {}", kept.spots().len() + 1);
                let said = format!("Saved as {name}");
                kept.spots().push((name, at));
                kept.save();
                said
            }
            None => missing.to_owned(),
        };
        self.tell(said);
    }

    fn tell(&mut self, text: String) {
        self.told = Some((text, Instant::now()));
    }

    fn entries(&self, what: What) -> Vec<Entry> {
        let entry = |icon, text: String, detail: String, pick| Entry { icon, text, detail, pick };
        let vehicle = |k: usize, i: usize, detail: &str| entry('\u{e804}', VEHICLES[k].1[i].0.to_owned(), detail.to_owned(), Pick::Vehicle(k, i));
        match what {
            What::Kinds if !self.search.is_empty() => {
                let words: Vec<String> = self.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
                let hits: Vec<Entry> = VEHICLES
                    .iter()
                    .enumerate()
                    .flat_map(|(k, (_, list))| list.iter().enumerate().map(move |(i, (name, _))| (k, i, *name)))
                    .filter(|(_, _, name)| found(name, &words))
                    .map(|(k, i, _)| vehicle(k, i, VEHICLES[k].0))
                    .collect();
                let bar = entry('\u{e721}', format!("Search: {}_", self.search), format!("{} found", hits.len()), Pick::Search);
                std::iter::once(bar).chain(hits).collect()
            }
            What::Kinds => {
                let mut all = vec![entry('\u{e721}', if self.search_mode { "Search: _" } else { "Search" }.into(), String::new(), Pick::Search)];
                all.extend(kept().recent.iter().map(|&(k, i)| vehicle(k, i, "Recent")));
                all.extend(VEHICLES.iter().enumerate().map(|(k, (name, list))| {
                    entry('\u{e804}', (*name).to_owned(), format!("{} \u{4}", list.len()), Pick::Open(What::Vehicles(k)))
                }));
                all
            }
            What::Vehicles(k) => (0..VEHICLES[k].1.len()).map(|i| vehicle(k, i, "")).collect(),
            What::Weapons => WEAPONS
                .iter()
                .enumerate()
                .map(|(k, (name, list))| entry('\u{e81d}', (*name).to_owned(), format!("{} \u{4}", list.len()), Pick::Open(What::Guns(k))))
                .collect(),
            What::Guns(k) => {
                (0..WEAPONS[k].1.len()).map(|i| entry('\u{e81d}', WEAPONS[k].1[i].0.to_owned(), String::new(), Pick::Gun(k, i))).collect()
            }
            What::Spots => kept()
                .spots()
                .iter()
                .enumerate()
                .map(|(i, (name, at))| entry('\u{e707}', name.clone(), format!("{:.0}, {:.0}", at[0], at[1]), Pick::Spot(i)))
                .collect(),
        }
    }

    pub(super) fn browse_view(&mut self) -> View {
        let Some(what) = self.browse.as_ref().map(|b| b.what) else { return View::default() };
        let entries = self.entries(what);
        let mut at = 0;
        if let Some(b) = &mut self.browse {
            b.at = b.at.min(entries.len().saturating_sub(1));
            at = b.at;
            let pick = entries.get(at).map(|e| e.pick);
            if b.rested.0 != pick {
                b.rested = (pick, Instant::now(), false);
                self.let_go();
            } else if !b.rested.2 && b.rested.1.elapsed() > REST {
                b.rested.2 = true;
                if let Some(Pick::Vehicle(k, i)) = pick {
                    self.preloaded = true;
                    Self::ask(Ask::Preload(VEHICLES[k].1[i].1));
                }
            }
        }
        let shown = window(at, entries.len(), ROWS);
        let scroll = (entries.len() > ROWS).then_some((shown.start, entries.len()));
        let mut lines: Vec<aurora::Line> = shown
            .map(|n| {
                let e = &entries[n];
                let text = match &self.naming {
                    Some(typed) if n == at => format!("{typed}_"),
                    _ => plain(&e.text),
                };
                aurora::Line::Item { text, detail: e.detail.clone(), state: None, picked: n == at, icon: e.icon }
            })
            .collect();
        if lines.is_empty() {
            let text = "No saved spots yet".to_owned();
            lines.push(aurora::Line::Item { text, detail: String::new(), state: None, picked: true, icon: '\u{e707}' });
        }
        let place = |name: &str| format!("{name}   {} of {}", at + 1, entries.len());
        let help = match what {
            _ if self.naming.is_some() => "Type its name: Enter keeps it, Esc does not.".to_owned(),
            What::Kinds if self.search_mode || !self.search.is_empty() => "Type a name; Enter spawns the picked vehicle.".to_owned(),
            What::Kinds => "Pick a kind, or press / to search by name.".to_owned(),
            What::Vehicles(k) => place(VEHICLES[k].0),
            What::Weapons => "Pick a kind of weapon.".to_owned(),
            What::Guns(k) => place(WEAPONS[k].0),
            What::Spots if entries.is_empty() => "Go back and choose Save where I am.".to_owned(),
            What::Spots => "Enter: go there    →: rename    Delete: remove".to_owned(),
        };
        let keys: &[(&str, &str)] =
            if self.naming.is_some() { &[("Enter", "Keep"), ("Esc", "Cancel")] } else { &[("Enter", "Select"), ("Esc", "Back")] };
        View {
            page: self.page,
            name: "Leila".to_owned(),
            cap: "F4".to_owned(),
            subtitle: help,
            lines,
            note: self.said().map(|s| plain(&s)).unwrap_or_default(),
            keys: keys.iter().map(|&(k, w)| (k.to_owned(), w.to_owned())).collect(),
            scroll,
            ..View::default()
        }
    }

    fn choose(&mut self, pick: Pick) {
        match pick {
            Pick::Search => self.search_mode = true,
            Pick::Open(what) => {
                self.search.clear();
                self.search_mode = false;
                if let Some(b) = &mut self.browse {
                    (b.before, b.what, b.at) = (b.at, what, 0);
                }
            }
            Pick::Vehicle(k, i) => {
                if let Some(b) = &mut self.browse {
                    b.rested = (Some(pick), Instant::now(), true);
                }
                Self::ask(Ask::Spawn { hash: VEHICLES[k].1[i].1, inside: self.spawn_inside, unlocked: self.spawn_unlocked });
                let recent = &mut kept().recent;
                if !recent.contains(&(k, i)) {
                    recent.insert(0, (k, i));
                    recent.truncate(RECENT);
                    if let Some(b) = self.browse.as_mut().filter(|b| matches!(b.what, What::Vehicles(_))) {
                        b.before = (b.before + 1).min(VEHICLES.len() + RECENT);
                    }
                }
            }
            Pick::Gun(k, i) => {
                let most = if WEAPONS[k].0 == EXPLOSIVES { 99 } else { 999 };
                Self::ask(Ask::GiveWeapon(WEAPONS[k].1[i].1, most));
            }
            Pick::Spot(i) => {
                if let Some((_, at)) = kept().spots().get(i) {
                    Self::ask(Ask::Teleport(*at));
                }
            }
        }
    }

    fn name_spot(&mut self, vk: u16, at: usize) {
        let Some(typed) = &mut self.naming else { return };
        match vk & !SHIFTED {
            VK_RETURN => {
                let typed = std::mem::take(typed);
                self.naming = None;
                let mut kept = kept();
                if let Some(spot) = kept.spots().get_mut(at).filter(|_| !typed.trim().is_empty()) {
                    spot.0 = typed.trim().to_owned();
                    kept.save();
                }
            }
            VK_ESCAPE => self.naming = None,
            VK_BACK => {
                typed.pop();
            }
            _ if typed.len() >= 40 => {}
            _ => typed.extend(typed_char(vk)),
        }
    }

    pub(super) fn browse_press(&mut self, vk: u16) -> Shown {
        let Some((what, at)) = self.browse.as_ref().map(|b| (b.what, b.at)) else { return Shown::Same };
        if self.naming.is_some() {
            self.name_spot(vk, at);
            return Shown::Same;
        }
        let searching = !self.search.is_empty();
        if what == What::Kinds {
            let typed = typed_char(vk).filter(|_| self.search.len() < 40);
            if vk == 0xBF {
                self.search_mode = true;
                return Shown::Same;
            }
            match vk {
                _ if typed.is_some() => self.search.extend(typed),
                VK_BACK if searching => {
                    self.search.pop();
                }
                VK_ESCAPE | VK_DELETE if searching || self.search_mode => {
                    self.search.clear();
                    self.search_mode = false;
                }
                _ => return self.browse_move(vk, what, at),
            }
            if let Some(b) = &mut self.browse {
                b.at = 1;
            }
            return Shown::Same;
        }
        self.browse_move(vk, what, at)
    }

    fn browse_move(&mut self, vk: u16, what: What, at: usize) -> Shown {
        let entries = self.entries(what);
        let len = entries.len().max(1);
        let pick = entries.get(at).map(|e| e.pick);
        let mut to = at;
        match vk {
            VK_UP => to = (at + len - 1) % len,
            VK_DOWN => to = (at + 1) % len,
            VK_PRIOR => to = at.saturating_sub(ROWS - 1),
            VK_NEXT => to = (at + ROWS - 1).min(len - 1),
            VK_RETURN => {
                if let Some(pick) = pick {
                    self.choose(pick);
                }
                return Shown::Same;
            }
            VK_RIGHT => {
                match pick {
                    Some(Pick::Spot(i)) => self.naming = kept().spots().get(i).map(|s| s.0.clone()),
                    Some(open @ Pick::Open(_)) => self.choose(open),
                    _ => {}
                }
                return Shown::Same;
            }
            VK_DELETE => {
                if let Some(Pick::Spot(i)) = pick {
                    let mut kept = kept();
                    kept.spots().remove(i);
                    kept.save();
                }
            }
            VK_ESCAPE | VK_BACK | VK_LEFT => {
                let parent = match what {
                    What::Vehicles(_) => What::Kinds,
                    What::Guns(_) => What::Weapons,
                    _ => {
                        self.close_list();
                        return Shown::Same;
                    }
                };
                if let Some(b) = &mut self.browse {
                    (b.what, b.at) = (parent, b.before);
                }
                return Shown::Same;
            }
            _ => {}
        }
        if let Some(b) = &mut self.browse {
            b.at = to;
        }
        Shown::Same
    }

    pub(super) fn browse_click(&mut self, hit: Option<plum::Hit>) -> Shown {
        match hit {
            Some(plum::Hit::Key(key)) => self.press(key, true),
            Some(_) if self.naming.is_some() => Shown::Same,
            Some(plum::Hit::Page(page)) => {
                self.enter(page);
                Shown::Same
            }
            Some(plum::Hit::Row(i, _)) => {
                let Some((what, at)) = self.browse.as_ref().map(|b| (b.what, b.at)) else { return Shown::Same };
                let entries = self.entries(what);
                let i = window(at, entries.len(), ROWS).start + i;
                if let Some(pick) = entries.get(i).map(|e| e.pick) {
                    if let Some(b) = &mut self.browse {
                        b.at = i;
                    }
                    self.choose(pick);
                }
                Shown::Same
            }
            None => Shown::Same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(menu: &mut Leila) -> Vec<String> {
        menu.view().lines.into_iter().map(|aurora::Line::Item { text, .. }| text).collect()
    }

    #[test]
    fn the_lists_are_whole() {
        assert_eq!(VEHICLES.iter().map(|k| k.1.len()).sum::<usize>(), 333);
        assert_eq!(WEAPONS.iter().map(|k| k.1.len()).sum::<usize>(), 106);
        assert!(WEAPONS.iter().any(|k| k.0 == EXPLOSIVES));
        assert!(VEHICLES.iter().all(|k| !k.1.is_empty()) && WEAPONS.iter().all(|k| !k.1.is_empty()));
    }

    #[test]
    fn vehicles_are_found_by_kind_and_by_name() {
        let mut menu = Leila::new();
        menu.enter(super::super::VEHICLES);
        menu.press(VK_RETURN, true);
        assert_eq!(shown(&mut menu)[..2], ["Search", "Cars"]);
        menu.press(VK_RETURN, true);
        assert_eq!(shown(&mut menu)[0], "Akane");
        menu.press(VK_ESCAPE, true);
        menu.press(0xBF, true);
        for c in *b"QUEEN" {
            menu.press(u16::from(c), true);
        }
        assert_eq!(menu.page, super::super::VEHICLES, "Q and E are typed while searching");
        assert!(shown(&mut menu)[0].starts_with("Search: queen"));
        menu.press(VK_ESCAPE, true);
        assert_eq!(shown(&mut menu)[0], "Search");
        assert!(matches!(menu.press(VK_ESCAPE, true), Shown::Same));
        assert!(menu.browse.is_none());
        assert!(matches!(menu.press(VK_ESCAPE, true), Shown::Closed));
    }

    #[test]
    fn only_a_vehicle_looked_at_for_a_while_is_loaded() {
        let mut menu = Leila::new();
        menu.enter(super::super::VEHICLES);
        menu.press(VK_RETURN, true);
        menu.press(VK_RETURN, true);
        let rest = |menu: &mut Leila| {
            menu.view();
            if let Some(b) = &mut menu.browse {
                b.rested.1 -= REST * 2;
            }
            menu.view();
        };
        menu.view();
        assert!(!menu.preloaded, "just looked at");
        rest(&mut menu);
        assert!(menu.preloaded);
        menu.hidden();
        assert!(!menu.preloaded, "the menu was closed");
        rest(&mut menu);
        assert!(menu.preloaded, "shown again");
        menu.press(VK_DOWN, true);
        menu.view();
        assert!(!menu.preloaded, "passed by: let go");
        rest(&mut menu);
        assert!(menu.preloaded);
        menu.press(VK_ESCAPE, true);
        menu.view();
        assert!(!menu.preloaded, "the list was left");
    }

    #[test]
    fn a_long_list_moves_past_its_ends() {
        let mut menu = Leila::new();
        menu.enter(super::super::WEAPONS);
        menu.press(VK_RETURN, true);
        menu.press(VK_UP, true);
        let view = menu.view();
        assert!(matches!(&view.lines[ROWS - 1], aurora::Line::Item { picked: true, text, .. } if text == "Equipment"));
        menu.press(VK_DOWN, true);
        assert_eq!(menu.browse.as_ref().unwrap().at, 0);
    }

    #[test]
    fn spots_keep_their_names_and_places() {
        let spots = vec![("Home".to_owned(), [1.5f32, -20.25, 3.0]), ("A | B".to_owned(), [0.0, 0.0, 9000.0])];
        assert_eq!(read_spots(&write_spots(&spots)), spots);
        assert!(read_spots("bad\n1 2|short\nx y z|words\n").is_empty());
    }
}
