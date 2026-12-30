use super::catalog::{Entry, Origin};
use super::package::Piece;
use super::place::Area;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

const FILE: &str = "state.json";
const SPARE: &str = "state.last.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Slot {
    pub container: String,
    #[serde(default)]
    pub from: String,
    pub name: String,
    pub place: String,
    pub date: u64,
    pub print: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub entry: Entry,
    pub origin: Origin,
    pub date: u64,
    pub on: bool,
    #[serde(default)]
    pub pieces: Vec<Piece>,
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub picks: Vec<String>,
    #[serde(default)]
    pub print: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placed {
    pub to: String,
    pub from: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub time: Option<u64>,
    pub owners: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub version: u32,
    pub checked: u64,
    pub liked: BTreeSet<String>,
    pub items: BTreeMap<String, Installed>,
    pub build: String,
    pub placed: BTreeMap<String, Placed>,
    pub vise: BTreeMap<String, Placed>,
    pub all_off: bool,
    #[serde(skip)]
    pub note: Option<String>,
}

fn read(path: &Path) -> Result<Option<Option<State>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).ok())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Leila could not read its Workshop list. {e}")),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let part = path.with_extension("json.part");
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(part, path).map_err(|e| e.to_string())
}

fn own_only(mut state: State) -> State {
    for i in state.items.values_mut() {
        i.slots.retain(|s| !super::own::is_profile(&s.container));
    }
    state
}

impl State {
    pub fn placed_in(&self, area: Area) -> &BTreeMap<String, Placed> {
        if area == Area::Vise { &self.vise } else { &self.placed }
    }

    pub fn placed_mut(&mut self, area: Area) -> &mut BTreeMap<String, Placed> {
        if area == Area::Vise { &mut self.vise } else { &mut self.placed }
    }

    pub fn load(root: &Path) -> Result<State, String> {
        let file = root.join(FILE);
        let broken = match read(&file)? {
            Some(Some(state)) => return Ok(own_only(state)),
            Some(None) => true,
            None => false,
        };
        if broken {
            let aside = root.join(format!("state.damaged-{}.json", crate::share::stamp()));
            std::fs::rename(&file, aside).map_err(|e| format!("Leila's Workshop list is damaged and could not be set aside. {e}"))?;
        }
        let spare = read(&root.join(SPARE))?;
        let lost = broken && !matches!(spare, Some(Some(_))) || matches!(spare, Some(None));
        let mut state = spare.flatten().map(own_only).unwrap_or_default();
        if lost {
            state.note = Some("Leila's list of what you added was damaged. Your files are still where they were, but you may have to add things here again.".into());
        }
        Ok(state)
    }

    pub fn save(&self, root: &Path) -> Result<(), String> {
        std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let mut state = self.clone();
        state.version = 1;
        let bytes = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        write(&root.join(FILE), &bytes)?;
        let _ = write(&root.join(SPARE), &bytes);
        Ok(())
    }
}
