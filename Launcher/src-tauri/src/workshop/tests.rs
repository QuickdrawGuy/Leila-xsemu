use super::catalog::{address, parse, sha, BASE, RELEASES};
use super::package::{path_ok, pieces, unpack, Mark};
use super::*;
use crate::{saves, share};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::sync::atomic::AtomicU32;

const USER: &str = "00000000-0000-0000-0000-00007952987a";
const SLOT: &str = "SARC0002~f3a9b2e1a0576930";
const OTHER_SLOT: &str = "SARC0001~f3a9b5e1a0576e49";
const PLAYER: &str = "Player~f3a9b5e1a0570000";
const SETTINGS: &str = "Settings~f3a9b5e1a0570001";
const T: u64 = 1_700_000_000;

struct Fake {
    options: RefCell<Options>,
    fails: bool,
}

impl Fake {
    fn new() -> Fake {
        Fake { options: RefCell::new(Options::default()), fails: false }
    }
}

impl Choices for Fake {
    fn now(&self) -> Options {
        self.options.borrow().clone()
    }

    fn set(&self, next: Options) -> Result<(), String> {
        if self.fails {
            return Err("full".into());
        }
        *self.options.borrow_mut() = next;
        Ok(())
    }
}

struct Pc {
    dir: PathBuf,
    shop: Shop,
    fake: Fake,
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|_| "(none)".into())
}

fn zipped(path: &Path, files: &[(&str, &[u8])]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default().last_modified_time(share::zip_time(T));
    for (name, bytes) in files {
        z.start_file(*name, o).unwrap();
        z.write_all(bytes).unwrap();
    }
    z.finish().unwrap();
}

impl Pc {
    fn new(name: &str) -> Pc {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("leila-workshop-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let install = dir.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let cfg = Config { install_dir: install.clone(), ..Config::default() };
        let mut shop = Shop::of(&cfg);
        shop.others = vec![install.join("engines/mods"), dir.join("local/mods")];
        shop.build = "one".into();
        shop.mods = shop.mods_of("one");
        Pc { dir, shop, fake: Fake::new() }
    }

    fn engine(&mut self, build: &str) {
        self.shop.build = build.into();
        self.shop.mods = self.shop.mods_of(build);
    }

    fn state(&self) -> State {
        State::load(&self.shop.root).unwrap()
    }

    fn list(&self, items: &[serde_json::Value]) {
        put(&self.shop.root.join("try/catalog.json"), serde_json::json!({ "version": 1, "items": items }).to_string().as_bytes());
    }

    fn offer(&self, id: &str, kind: &str, version: &str, files: &[(&str, &[u8])]) -> serde_json::Value {
        let file = format!("{id}-{version}.zip");
        let path = self.shop.root.join("try").join(&file);
        zipped(&path, files);
        let size = std::fs::metadata(&path).unwrap().len();
        serde_json::json!({ "id": id, "kind": kind, "name": id.to_uppercase(), "file": file, "size": size, "sha256": sha(&path).unwrap(), "itemVersion": version })
    }

    fn install(&self, id: &str, accept: &str) -> Result<Option<Check>, String> {
        self.pick(id, accept, None)
    }

    fn pick(&self, id: &str, accept: &str, picks: Option<&[&str]>) -> Result<Option<Check>, String> {
        let mut state = self.state();
        self.shop.stage_all(&state, id, true, &mut |_, _| true)?;
        let picks: Option<Vec<String>> = picks.map(|p| p.iter().map(|c| c.to_string()).collect());
        self.shop.install(&mut state, id, accept, picks.as_deref(), &self.fake)
    }

    fn add(&self, id: &str) {
        assert!(self.install(id, "").unwrap().is_none(), "{id} has a clash");
    }

    fn asked(&self, id: &str) -> Check {
        self.install(id, "").unwrap().expect("a clash")
    }

    fn turn(&self, id: &str, on: bool, accept: &str) -> Option<Check> {
        if on {
            self.shop.stage_all(&self.state(), id, false, &mut |_, _| true).unwrap();
        }
        self.shop.turn(&mut self.state(), id, on, accept, &self.fake).unwrap()
    }

    fn remove(&self, id: &str, choice: Choice, accept: &str) -> Option<Check> {
        self.shop.remove(&mut self.state(), id, choice, accept, &self.fake).unwrap()
    }

    fn start(&self) -> Vec<String> {
        ready_to_start(&self.shop).unwrap()
    }

    fn placed(&self, file: &str) -> String {
        text(&self.shop.mods.join(file))
    }

    fn slot(&self, container: &str) -> PathBuf {
        self.shop.data.join("7952987A/saves").join(saves::XUID).join(USER).join(container)
    }

    fn save(&self, container: &str, version: u32, body: &[u8], date: u64) {
        let dir = self.slot(container).join(format!("v{version}"));
        share::write_save(&dir.join("0"), body, T + date).unwrap();
        share::write_save(&dir.join("manifest"), &manifest(), T + date).unwrap();
    }
}

fn manifest() -> Vec<u8> {
    ["name", "display", "blob"].iter().flat_map(|s| (s.len() as u32).to_le_bytes().into_iter().chain(s.bytes())).collect()
}

fn save_files(slots: &[(&str, &'static [u8])]) -> Vec<(String, Vec<u8>)> {
    let set = format!("{}/11111111-2222-3333-4444-555555555555", saves::XUID);
    slots.iter().flat_map(|(c, body)| [(format!("{set}/{c}/v3/0"), body.to_vec()), (format!("{set}/{c}/v3/manifest"), manifest())]).collect()
}

fn offer_save(pc: &Pc, id: &str, slots: &[(&str, &'static [u8])]) -> serde_json::Value {
    let files = save_files(slots);
    let files: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    pc.offer(id, "save", "1", &files)
}

fn sound(id: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "kind": "mod", "name": "A mod", "file": "files/a.zip", "size": 10, "sha256": "a".repeat(64), "itemVersion": "1" })
}

fn edited(id: &str, key: &str, value: serde_json::Value) -> serde_json::Value {
    let mut item = sound(id);
    item[key] = value;
    item
}

fn ids(items: Vec<serde_json::Value>) -> Vec<String> {
    let bytes = serde_json::json!({ "version": 1, "items": items }).to_string();
    parse(bytes.as_bytes(), BASE, RELEASES).unwrap().into_iter().map(|e| e.id).collect()
}

#[test]
fn broken_entries_are_left_out_one_by_one() {
    let mut nameless = sound("nameless");
    nameless.as_object_mut().unwrap().remove("name");
    let list = vec![
        sound("first"),
        nameless,
        edited("strange", "kind", "wallpaper".into()),
        sound("Bad Id"),
        sound("../up"),
        sound("mine-taken"),
        sound("first"),
        serde_json::json!("text"),
        edited("huge", "size", (catalog::ITEM_MAX + 1).into()),
        edited("empty", "size", 0.into()),
        edited("hash", "sha256", "abc".into()),
        edited("exe", "file", "a.exe".into()),
        edited("wrong", "file", "a.json".into()),
        edited("last", "file", format!("{RELEASES}v1/a.asi").into()),
    ];
    assert_eq!(ids(list), ["first", "last"]);
    assert!(parse(b"{", BASE, RELEASES).is_err());
    assert!(parse(br#"{"version":2,"items":[]}"#, BASE, RELEASES).unwrap_err().contains("newer Leila"));
}

#[test]
fn only_the_workshops_own_addresses_are_used() {
    let ok = |f: &str| address(BASE, RELEASES, f);
    assert_eq!(ok("files/a.zip").unwrap(), format!("{BASE}files/a.zip"));
    assert!(ok(&format!("{RELEASES}v1/a.zip")).is_some() && ok(&format!("{BASE}a.zip")).is_some());
    for bad in [
        "https://example.com/a.zip",
        "http://raw.githubusercontent.com/tshadofr/Leila-Workshop/main/a.zip",
        "https://github.com/tshadofr/Leila-Workshop/releases/download.evil/a.zip",
        "https://github.com/tshadofr/Leila-Workshop/releases/download/../../../other/a.zip",
        "../a.zip",
        "a/../../b.zip",
        "/a.zip",
        "//host/a.zip",
        "a\\b.zip",
        "C:/a.zip",
        "%2e%2e/a.zip",
        "a.zip?x=1",
        "a.zip#x",
        "",
    ] {
        assert!(ok(bad).is_none(), "{bad}");
        assert!(ids(vec![edited("one", "file", bad.into())]).is_empty(), "{bad}");
    }
    let uri = |s: &str| s.parse::<ureq::http::Uri>().unwrap();
    assert!(catalog::home(BASE, &uri("https://release-assets.githubusercontent.com/x")));
    assert!(!catalog::home(BASE, &uri("https://example.com/x")) && !catalog::home(BASE, &uri("http://github.com/x")));
    assert!(!catalog::home(BASE, &uri("https://evilgithubusercontent.com/x")));
}

#[test]
fn catalogue_texts_are_cleaned_and_bad_pictures_dropped() {
    let mut item = sound("one");
    item["name"] = "A\u{202e}\nname\u{7}".into();
    item["about"] = "First\r\nsecond\u{0}".into();
    item["use"] = "  ".into();
    item["pictures"] = serde_json::json!(["pictures/a.jpg", "https://example.com/b.png", "../c.png", "d.svg"]);
    item["game"] = serde_json::json!(["9.9"]);
    let bytes = serde_json::json!({ "version": 1, "items": [item] }).to_string();
    let e = parse(bytes.as_bytes(), BASE, RELEASES).unwrap().remove(0);
    assert_eq!((e.name.as_str(), e.about.as_str(), e.how.as_deref()), ("A name", "First\nsecond", None));
    assert_eq!(e.pictures, ["pictures/a.jpg"]);
    assert!(!catalog::game_ok(&e));
    assert_eq!([b"".as_slice(), b"f", b"fo", b"foo", b"foob"].map(catalog::base64), ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg=="]);
}

#[test]
fn unsafe_names_are_refused() {
    for bad in ["", "/a", "a//b", "../a", "a/..", "a/./b", "C:/a", "a:b", "con", "a/NUL.txt", "com1.dll", "a.", "a ", " a", "a/b /c", "a\u{1}", "a?", "a\\b", ".leila-item", "COM¹"] {
        assert!(!path_ok(bad), "{bad:?}");
    }
    assert!(!path_ok(&"a/".repeat(100)));
    for good in ["a.asi", "Mod files/data.v2/a b.ini", "настройки.ini", ".cfg"] {
        assert!(path_ok(good), "{good}");
    }
}

#[test]
fn bad_zips_are_refused_and_write_nothing_outside() {
    let pc = Pc::new("zips");
    let zip = pc.dir.join("a/b/test.zip");
    let to = pc.dir.join("a/b/out");
    for names in [&["../../evil.asi"][..], &["/evil.asi"], &["C:\\evil.asi"], &["..\\evil.asi"], &["a.ini", "A.INI"], &["a", "a/b"], &["nul.asi"], &["x./a"]] {
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, b"x".as_slice())).collect();
        zipped(&zip, &files);
        assert!(unpack(&zip, &to).is_err(), "{names:?}");
        assert!(!to.exists(), "{names:?}");
    }
    assert!(!pc.dir.join("evil.asi").exists() && !pc.dir.join("a/evil.asi").exists());

    let mut z = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
    z.add_symlink("link.asi", "C:/Windows/notepad.exe", zip::write::SimpleFileOptions::default()).unwrap();
    z.finish().unwrap();
    assert!(unpack(&zip, &to).unwrap_err().contains("link"));

    let many: Vec<String> = (0..5001).map(|i| format!("f{i}")).collect();
    let files: Vec<(&str, &[u8])> = many.iter().map(|n| (n.as_str(), b"".as_slice())).collect();
    zipped(&zip, &files);
    assert!(unpack(&zip, &to).unwrap_err().contains("too many"));
    std::fs::write(&zip, b"not a zip").unwrap();
    assert!(unpack(&zip, &to).is_err());
}

#[test]
fn system_and_leila_files_are_refused_as_mods() {
    let mark = |p: &str| Mark { path: p.into(), size: 1, sha256: "a".into() };
    for bad in ["winmm.dll", "sub/DXGI.dll", "d3d12.dll", "D3D12Core.dll", "sl.interposer.dll", "nvngx_dlss.dll", "libxess.dll", "amd_fidelityfx_dx12.dll", "leila.dll"] {
        assert!(pieces(&[mark("a.asi"), mark(bad)]).is_err(), "{bad}");
    }
    let to = |files: &[&str]| pieces(&files.iter().map(|f| mark(f)).collect::<Vec<_>>()).map(|p| p.into_iter().map(|p| p.to).collect::<Vec<_>>());
    assert_eq!(to(&["Readme.txt", "My mod/A.asi", "My mod/data/a.ini", "My mod/LICENSE", "My mod/run.exe"]).unwrap(), ["A.asi", "data/a.ini"]);
    assert_eq!(to(&["A.asi", "lib/b.dll", "__MACOSX/._A.asi"]).unwrap(), ["A.asi", "lib/b.dll"]);
    assert!(to(&["one/A.asi", "two/B.asi"]).is_err());
    assert!(to(&["readme.txt"]).is_err());
}

#[test]
fn one_click_places_a_mod_and_delete_takes_only_its_files() {
    let pc = Pc::new("click");
    pc.list(&[pc.offer("trainer", "menu", "1", &[("Trainer.asi", b"program"), ("trainer/menu.ini", b"a=1"), ("readme.txt", b"hello")])]);
    put(&pc.shop.mods.join("mine.asi"), b"mine");
    let view = pc.shop.view(&pc.state(), false, None);
    assert_eq!((view.items.len(), view.items[0].source, view.items[0].installed.is_none()), (1, Origin::Try, true));
    pc.add("trainer");
    assert_eq!((pc.placed("Trainer.asi"), pc.placed("trainer/menu.ini"), pc.placed("readme.txt")), ("program".into(), "a=1".into(), "(none)".into()));
    let view = pc.shop.view(&pc.state(), false, None);
    let have = view.items[0].installed.as_ref().unwrap();
    assert!(have.on && !have.update && !view.items[0].gone);
    assert!(!pc.shop.ready("trainer").exists());

    pc.turn("trainer", false, "");
    assert_eq!(pc.placed("Trainer.asi"), "(none)");
    assert!(!pc.shop.mods.join("trainer").exists() && pc.shop.item("trainer").join("Trainer.asi").is_file());
    pc.turn("trainer", true, "");
    assert_eq!(pc.placed("Trainer.asi"), "program");

    assert!(pc.remove("trainer", Choice::Plain, "").is_none());
    assert_eq!((pc.placed("Trainer.asi"), pc.placed("mine.asi")), ("(none)".into(), "mine".into()));
    assert!(!pc.shop.item("trainer").exists() && pc.state().items.is_empty() && pc.state().placed.is_empty());
}

#[test]
fn a_file_of_the_players_is_never_replaced_or_removed() {
    let pc = Pc::new("own");
    pc.list(&[
        pc.offer("same-place", "mod", "1", &[("Mine.asi", b"theirs")]),
        pc.offer("equal", "mod", "1", &[("MINE.asi", b"my own")]),
        pc.offer("data", "mod", "1", &[("Data.asi", b"d"), ("data/set.ini", b"theirs")]),
        pc.offer("elsewhere", "mod", "1", &[("Root.dll", b"theirs")]),
        pc.offer("local", "mod", "1", &[("local.asi", b"theirs")]),
    ]);
    put(&pc.shop.mods.join("mine.asi"), b"my own");
    put(&pc.shop.mods.join("data/set.ini"), b"my own");
    put(&pc.shop.others[0].join("root.dll"), b"my own");
    put(&pc.shop.others[1].join("Local.asi"), b"my own");
    for (id, what) in [("same-place", "Mine.asi"), ("data", "data/set.ini"), ("elsewhere", "Root.dll"), ("local", "local.asi")] {
        let check = pc.asked(id);
        let c = &check.clashes[0];
        assert_eq!((c.kind, c.blocked, c.what.as_str(), c.with_id.is_none(), c.mine.is_some()), (ClashKind::File, true, what, true, true));
        assert!(pc.install(id, &check.accept).unwrap().is_some(), "{id}: accepting does not help");
        assert!(!pc.state().items.contains_key(id));
    }
    assert_eq!(pc.placed("Data.asi"), "(none)", "nothing is placed when one file is in the way");
    pc.add("equal");
    assert!(pc.state().placed.is_empty(), "the player's equal file stays theirs");
    pc.remove("equal", Choice::Plain, "");
    assert_eq!((pc.placed("mine.asi"), pc.placed("data/set.ini")), ("my own".into(), "my own".into()));
    assert_eq!((text(&pc.shop.others[0].join("root.dll")), text(&pc.shop.others[1].join("Local.asi"))), ("my own".into(), "my own".into()));
}

#[test]
fn a_program_the_player_put_over_ours_is_theirs() {
    let pc = Pc::new("over");
    pc.list(&[pc.offer("one", "mod", "1", &[("One.asi", b"ours")])]);
    pc.add("one");
    put(&pc.shop.mods.join("One.asi"), b"the player's newer one");
    assert_eq!(pc.start().len(), 2);
    pc.turn("one", false, "");
    assert_eq!(pc.placed("One.asi"), "the player's newer one");
    pc.remove("one", Choice::Plain, "");
    assert_eq!(pc.placed("One.asi"), "the player's newer one");
}

#[test]
fn a_players_file_added_later_is_not_shadowed() {
    let pc = Pc::new("later");
    pc.list(&[pc.offer("one", "mod", "1", &[("One.asi", b"ours")])]);
    pc.add("one");
    put(&pc.shop.others[1].join("one.asi"), b"my own");
    assert!(!pc.start().is_empty());
    assert_eq!(pc.placed("One.asi"), "(none)");
    std::fs::remove_file(pc.shop.others[1].join("one.asi")).unwrap();
    assert!(pc.start().is_empty());
    assert_eq!(pc.placed("One.asi"), "ours");
}

#[test]
fn another_item_with_the_same_file_is_turned_off_only_when_accepted() {
    let pc = Pc::new("others");
    let mut said = pc.offer("said", "mod", "1", &[("Said.asi", b"s")]);
    said["clashes"] = serde_json::json!(["two"]);
    pc.list(&[pc.offer("one", "mod", "1", &[("Hook.dll", b"one")]), pc.offer("two", "mod", "1", &[("hook.DLL", b"two")]), said]);
    pc.add("one");
    let check = pc.asked("two");
    let c = &check.clashes[0];
    assert_eq!((c.kind, c.blocked, c.soft, c.with_id.as_deref(), c.with_name.as_deref()), (ClashKind::File, false, false, Some("one"), Some("ONE")));
    assert_eq!((pc.placed("Hook.dll"), pc.state().items.len()), ("one".into(), 1));
    assert!(pc.install("two", "stale").unwrap().is_some());
    assert!(pc.install("two", &check.accept).unwrap().is_none());
    assert_eq!(pc.placed("Hook.dll"), "two");
    let state = pc.state();
    assert!(!state.items["one"].on && state.items["two"].on);
    let check = pc.turn("one", true, "").unwrap();
    assert!(pc.turn("one", true, &check.accept).is_none());
    assert_eq!(pc.placed("Hook.dll"), "one");

    pc.add("said");
    let check = pc.turn("two", true, "").unwrap();
    assert_eq!(check.clashes.iter().map(|c| c.kind).collect::<Vec<_>>(), [ClashKind::File, ClashKind::Said]);
    assert!(pc.turn("two", true, &check.accept).is_none());
    let state = pc.state();
    assert!(state.items["two"].on && !state.items["said"].on && !state.items["one"].on);
}

#[test]
fn an_answer_to_an_older_warning_does_not_count() {
    let pc = Pc::new("stale");
    pc.list(&[
        pc.offer("one", "mod", "1", &[("a.dll", b"1")]),
        pc.offer("two", "mod", "1", &[("b.dll", b"1")]),
        pc.offer("both", "mod", "1", &[("a.dll", b"2"), ("b.dll", b"2")]),
    ]);
    pc.add("one");
    let first = pc.asked("both");
    pc.add("two");
    let second = pc.install("both", &first.accept).unwrap().unwrap();
    assert_eq!((first.clashes.len(), second.clashes.len()), (1, 2));
    assert_eq!(pc.placed("a.dll"), "1");
    assert!(pc.install("both", &second.accept).unwrap().is_none());
}

#[test]
fn the_same_key_is_a_soft_note_and_both_stay() {
    let pc = Pc::new("keys");
    let menu = |id: &str, key: &str| {
        let mut item = pc.offer(id, "menu", "1", &[(format!("{id}.asi").as_str(), id.as_bytes())]);
        item["key"] = key.into();
        item
    };
    pc.list(&[menu("one", "Insert"), menu("two", "ins"), menu("three", "F4")]);
    pc.add("one");
    let check = pc.asked("two");
    let c = &check.clashes[0];
    assert_eq!((check.clashes.len(), c.kind, c.soft, c.with_id.as_deref()), (1, ClashKind::Key, true, Some("one")));
    assert!(pc.install("two", &check.accept).unwrap().is_none());
    assert!(pc.state().items["one"].on && pc.state().items["two"].on);
    let c = pc.asked("three").clashes.remove(0);
    assert_eq!((c.kind, c.soft, c.with_id), (ClashKind::Key, true, None));
}

#[test]
fn equal_files_are_shared_until_the_last_one_goes() {
    let pc = Pc::new("shared");
    pc.list(&[
        pc.offer("one", "mod", "1", &[("Hook.dll", b"hook"), ("one.asi", b"1")]),
        pc.offer("two", "mod", "1", &[("hook.dll", b"hook"), ("two.asi", b"2")]),
    ]);
    pc.add("one");
    pc.add("two");
    assert_eq!(pc.state().placed["hook.dll"].owners.len(), 2);
    pc.remove("one", Choice::Plain, "");
    assert_eq!((pc.placed("Hook.dll"), pc.placed("one.asi"), pc.placed("two.asi")), ("hook".into(), "(none)".into(), "2".into()));
    pc.remove("two", Choice::Plain, "");
    assert_eq!(pc.placed("Hook.dll"), "(none)");
}

#[test]
fn settings_a_mod_changed_are_kept_through_update_delete_and_a_new_engine() {
    let mut pc = Pc::new("kept");
    let first = pc.offer("one", "mod", "1", &[("one.asi", b"v1"), ("one.ini", b"speed=1"), ("old.dat", b"old")]);
    pc.list(&[first]);
    pc.add("one");
    put(&pc.shop.mods.join("one.ini"), b"speed=9 by the player");
    assert!(pc.start().is_empty());
    assert_eq!(pc.placed("one.ini"), "speed=9 by the player");

    pc.list(&[pc.offer("one", "mod", "2", &[("one.asi", b"v2"), ("one.ini", b"speed=2")])]);
    assert!(pc.shop.view(&pc.state(), false, None).items[0].installed.as_ref().unwrap().update);
    pc.add("one");
    assert_eq!((pc.placed("one.asi"), pc.placed("one.ini"), pc.placed("old.dat")), ("v2".into(), "speed=9 by the player".into(), "(none)".into()));
    assert_eq!(pc.state().items["one"].entry.item_version, "2");
    assert!(!pc.shop.item("one.old").exists());

    pc.engine("two");
    put(&pc.shop.mods_of("one").join("made-by-mod.ini"), b"made");
    assert!(pc.start().is_empty());
    assert_eq!((pc.placed("one.asi"), pc.placed("one.ini"), pc.placed("made-by-mod.ini")), ("v2".into(), "speed=9 by the player".into(), "made".into()));
    assert!(!pc.shop.mods_of("one").join("one.asi").exists());
    assert_eq!(pc.state().build, "two");

    put(&pc.shop.mods.join("one.ini"), b"speed=10 by the player");
    pc.remove("one", Choice::Plain, "");
    assert_eq!((pc.placed("one.ini"), text(&pc.shop.kept("one").join("one.ini"))), ("(none)".into(), "speed=10 by the player".into()));
    pc.add("one");
    assert_eq!(pc.placed("one.ini"), "speed=10 by the player");
}

#[test]
fn a_new_engine_folder_is_filled_at_the_start() {
    let mut pc = Pc::new("engine");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1")]), pc.offer("off", "mod", "1", &[("off.asi", b"0")])]);
    pc.add("one");
    pc.add("off");
    pc.turn("off", false, "");
    std::fs::remove_dir_all(pc.shop.mods_of("one")).unwrap();
    pc.engine("two");
    assert!(pc.start().is_empty());
    assert_eq!((pc.placed("one.asi"), pc.placed("off.asi")), ("1".into(), "(none)".into()));
    std::fs::remove_file(pc.shop.mods.join("one.asi")).unwrap();
    assert!(pc.start().is_empty());
    assert_eq!(pc.placed("one.asi"), "1", "a file that went missing comes back");
}

#[test]
fn a_failure_half_way_undoes_itself() {
    let pc = Pc::new("undo");
    pc.list(&[
        pc.offer("one", "mod", "1", &[("shared.dll", b"one"), ("one.ini", b"1")]),
        pc.offer("two", "mod", "1", &[("a.asi", b"two"), ("shared.dll", b"two"), ("z/last.dat", b"two")]),
    ]);
    pc.add("one");
    put(&pc.shop.mods.join("one.ini"), b"changed");
    let accept = pc.asked("two").accept;
    std::fs::create_dir_all(pc.shop.mods.join("z/last.dat.leila-part")).unwrap();
    assert!(pc.install("two", &accept).is_err());
    assert_eq!((pc.placed("shared.dll"), pc.placed("one.ini"), pc.placed("a.asi")), ("one".into(), "changed".into(), "(none)".into()));
    let state = pc.state();
    assert!(state.items["one"].on && !state.items.contains_key("two"));
    assert_eq!(state.placed.keys().collect::<Vec<_>>(), ["one.ini", "shared.dll"]);
    assert!(!pc.shop.item("two").exists() && pc.shop.ready("two").exists());
    assert!(!std::fs::read_dir(&pc.shop.root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("undo-")));
    std::fs::remove_dir_all(pc.shop.mods.join("z")).unwrap();
    assert!(pc.install("two", &accept).unwrap().is_none());
    assert_eq!((pc.placed("shared.dll"), pc.placed("z/last.dat")), ("two".into(), "two".into()));
}

#[test]
fn an_update_cut_off_between_two_steps_is_put_right() {
    let pc = Pc::new("cut");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"v1")])]);
    pc.add("one");
    pc.list(&[pc.offer("one", "mod", "2", &[("one.asi", b"v2")])]);
    pc.shop.stage(&pc.state(), "one", &mut |_, _| true).unwrap();
    std::mem::forget(pc.shop.shelve("one").unwrap());
    assert_eq!(text(&pc.shop.item("one").join("one.asi")), "v2");
    assert!(pc.start().is_empty());
    assert_eq!((text(&pc.shop.item("one").join("one.asi")), pc.placed("one.asi")), ("v1".into(), "v1".into()));
    assert!(!pc.shop.item("one.old").exists());
}

#[test]
fn a_save_is_kept_safe_and_given_back() {
    let pc = Pc::new("save");
    pc.save(SLOT, 7, b"my old save", 100);
    pc.save(OTHER_SLOT, 2, b"my other save", 50);
    pc.save(PLAYER, 1, b"my profile", 50);
    pc.save(SETTINGS, 1, b"my settings", 50);
    pc.list(&[offer_save(&pc, "great", &[(SLOT, b"theirs"), (PLAYER, b"their profile"), (SETTINGS, b"their settings")])]);
    let check = pc.asked("great");
    let c = &check.clashes[0];
    assert_eq!((check.clashes.len(), c.kind, c.what.as_str(), c.mine, c.theirs), (1, ClashKind::Save, "Slot 3", Some(T + 100), Some(T)));
    assert_eq!(text(&pc.slot(SLOT).join("v7/0")), "my old save");

    assert!(pc.install("great", &check.accept).unwrap().is_none());
    assert_eq!(text(&pc.slot(SLOT).join("v3/0")), "theirs");
    assert!(!pc.slot(SLOT).join("v7").exists());
    assert_eq!(text(&pc.shop.replaced("great").join(SLOT).join("v7/0")), "my old save");
    assert_eq!((text(&pc.slot(PLAYER).join("v1/0")), text(&pc.slot(SETTINGS).join("v1/0"))), ("my profile".into(), "my settings".into()));
    assert!(!pc.slot(PLAYER).join("v3").exists() && !pc.slot(SETTINGS).join("v3").exists());
    assert_eq!(saves::backups(&pc.shop.data).len(), 1);
    assert_eq!(pc.shop.view(&pc.state(), false, None).items[0].slot.as_deref(), Some("Slot 3"));

    assert!(pc.remove("great", Choice::Plain, "").is_none());
    assert_eq!((text(&pc.slot(SLOT).join("v7/0")), text(&pc.slot(OTHER_SLOT).join("v2/0"))), ("my old save".into(), "my other save".into()));
    assert!(!pc.slot(SLOT).join("v3").exists() && !pc.shop.replaced("great").exists());
    assert_eq!(share::modified(&std::fs::metadata(pc.slot(SLOT).join("v7/manifest")).unwrap()), T + 100);
}

#[test]
fn a_save_in_an_empty_slot_needs_no_question_and_leaves_no_trace() {
    let pc = Pc::new("empty-slot");
    pc.save(OTHER_SLOT, 2, b"mine", 50);
    pc.list(&[offer_save(&pc, "great", &[(SLOT, b"theirs"), (PLAYER, b"their profile")])]);
    pc.add("great");
    assert_eq!((text(&pc.slot(SLOT).join("v3/0")), text(&pc.slot(PLAYER).join("v3/0"))), ("theirs".into(), "their profile".into()));
    pc.remove("great", Choice::Plain, "");
    assert!(!pc.slot(SLOT).exists() && pc.slot(OTHER_SLOT).join("v2/0").is_file());
}

#[test]
fn a_save_that_was_played_on_is_asked_about() {
    for choice in [Choice::Back, Choice::Keep] {
        let pc = Pc::new("played");
        pc.save(SLOT, 7, b"my old save", 100);
        pc.list(&[offer_save(&pc, "great", &[(SLOT, b"theirs")])]);
        let accept = pc.asked("great").accept;
        pc.install("great", &accept).unwrap();
        pc.save(SLOT, 4, b"played on", 900);
        let check = pc.remove("great", Choice::Plain, "").expect("a question");
        assert_eq!((check.clashes[0].kind, check.clashes[0].mine), (ClashKind::Save, Some(T + 900)));
        assert!(pc.remove("great", choice, "old").is_some());
        assert!(pc.remove("great", Choice::Plain, &check.accept).is_some(), "it has to be one of the two");
        let backups = saves::backups(&pc.shop.data).len();
        assert!(pc.remove("great", choice, &check.accept).is_none());
        assert_eq!(saves::backups(&pc.shop.data).len(), backups + 1);
        let kept = std::fs::read_dir(pc.shop.data.join("7952987A/backups")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("replaced-saves-")).count();
        if choice == Choice::Back {
            assert_eq!((text(&pc.slot(SLOT).join("v7/0")), pc.slot(SLOT).join("v4").exists(), kept), ("my old save".into(), false, 0));
        } else {
            assert_eq!((text(&pc.slot(SLOT).join("v4/0")), pc.slot(SLOT).join("v7").exists(), kept), ("played on".into(), false, 1));
        }
        assert!(!pc.state().items.contains_key("great"));
    }
}

#[test]
fn a_second_save_in_the_same_slot_still_gives_the_players_own_back() {
    let pc = Pc::new("second");
    pc.save(SLOT, 7, b"my old save", 100);
    pc.list(&[offer_save(&pc, "one", &[(SLOT, b"one")]), offer_save(&pc, "two", &[(SLOT, b"two")])]);
    pc.install("one", &pc.asked("one").accept).unwrap();
    let check = pc.asked("two");
    assert_eq!(check.clashes[0].with_id.as_deref(), Some("one"));
    assert!(pc.install("two", &check.accept).unwrap().is_none());
    assert!(!pc.state().items["one"].on);
    assert!(pc.remove("one", Choice::Plain, "").is_none());
    assert_eq!(text(&pc.slot(SLOT).join("v3/0")), "two");
    assert!(pc.remove("two", Choice::Plain, "").is_none());
    assert_eq!(text(&pc.slot(SLOT).join("v7/0")), "my old save");
}

#[test]
fn a_save_that_cannot_be_put_in_changes_nothing() {
    let pc = Pc::new("save-fails");
    pc.save(SLOT, 7, b"my old save", 100);
    pc.list(&[offer_save(&pc, "great", &[(SLOT, b"theirs")])]);
    let accept = pc.asked("great").accept;
    put(&pc.shop.data.join("7952987A/backups"), b"a file where the folder should be");
    assert!(pc.install("great", &accept).is_err());
    assert_eq!(text(&pc.slot(SLOT).join("v7/0")), "my old save");
    assert!(pc.state().items.is_empty() && !pc.shop.replaced("great").exists() && !pc.shop.item("great").exists());
    std::fs::remove_file(pc.shop.data.join("7952987A/backups")).unwrap();
    assert!(pc.install("great", &accept).unwrap().is_none());
}

fn profile(pc: &Pc, id: &str, change: impl Fn(&mut Options)) -> serde_json::Value {
    let mut options = Options::default();
    change(&mut options);
    let file = pc.dir.join("profile.json");
    share::launcher_profile(&file, false, options).unwrap();
    pc.offer(id, "preset", "1", &[("settings.json", &std::fs::read(&file).unwrap())])
}

#[test]
fn settings_are_kept_and_come_back() {
    let mut pc = Pc::new("preset");
    pc.fake.options.borrow_mut().mouse_sensitivity = 2.0;
    pc.list(&[profile(&pc, "sharp", |o| o.sharpening = 0.9), profile(&pc, "soft", |o| o.sharpening = 0.1)]);
    let sharpening = |pc: &Pc| (pc.fake.now().sharpening, pc.fake.now().mouse_sensitivity);
    let check = pc.asked("sharp");
    assert_eq!((check.clashes.len(), check.clashes[0].kind), (1, ClashKind::Settings));
    pc.fake.fails = true;
    assert!(pc.install("sharp", &check.accept).is_err());
    assert!(pc.state().items.is_empty() && !pc.shop.replaced("sharp").exists());
    pc.fake.fails = false;
    assert!(pc.install("sharp", &check.accept).unwrap().is_none());
    assert_eq!(sharpening(&pc), (0.9, 1.0));
    let check = pc.asked("soft");
    assert_eq!(check.clashes[0].with_id.as_deref(), Some("sharp"));
    pc.install("soft", &check.accept).unwrap();
    assert!(!pc.state().items["sharp"].on);
    assert!(pc.remove("soft", Choice::Plain, "").is_none());
    assert_eq!(sharpening(&pc), (0.3, 2.0));

    let check = pc.turn("sharp", true, "").unwrap();
    pc.turn("sharp", true, &check.accept);
    pc.fake.options.borrow_mut().overlay = "mini".into();
    let check = pc.remove("sharp", Choice::Plain, "").unwrap();
    assert_eq!(check.clashes[0].kind, ClashKind::Settings);
    assert!(pc.remove("sharp", Choice::Back, &check.accept).is_none());
    assert_eq!((sharpening(&pc), pc.fake.now().overlay.as_str()), ((0.3, 2.0), "off"));
}

#[test]
fn controls_are_kept_and_come_back() {
    let pc = Pc::new("controls");
    let mine = pc.shop.controls.clone();
    let pads = mine.with_file_name(launch::CONTROLLERS);
    pc.list(&[
        pc.offer("keys", "controls", "1", &[("Controls.ini", b"profile = custom\nsprint = LSHIFT\n"), ("controller-remaps.ini", b"[xbox]\na = b\n")]),
        pc.offer("wrong", "controls", "1", &[("controls.ini", b"nothing here")]),
        pc.offer("bad-pads", "controls", "1", &[("controller-remaps.ini", b"[xbox]\nnonsense = 1\n")]),
    ]);
    pc.add("keys");
    assert!(text(&mine).contains("LSHIFT") && text(&pads).contains("[xbox]"));
    assert!(pc.remove("keys", Choice::Plain, "").is_none());
    assert!(!mine.exists() && !pads.exists());

    put(&mine, b"sprint = SPACE\n");
    assert!(pc.install("wrong", &pc.asked("wrong").accept).is_err());
    assert!(pc.install("bad-pads", &pc.asked("bad-pads").accept).is_err());
    assert_eq!((text(&mine), pads.exists()), ("sprint = SPACE\n".into(), false));
    let check = pc.asked("keys");
    assert_eq!(check.clashes[0].kind, ClashKind::Controls);
    pc.install("keys", &check.accept).unwrap();
    put(&mine, b"sprint = F\n");
    let check = pc.remove("keys", Choice::Plain, "").unwrap();
    assert!(pc.remove("keys", Choice::Back, &check.accept).is_none());
    assert_eq!((text(&mine), pads.exists()), ("sprint = SPACE\n".into(), false));
}

#[test]
fn a_broken_list_is_set_aside_and_the_spare_is_used() {
    let pc = Pc::new("broken");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1")])]);
    pc.add("one");
    put(&pc.shop.root.join("state.json"), b"{ broken");
    let state = pc.state();
    assert!(state.items["one"].on && state.note.is_none());
    let aside = || std::fs::read_dir(&pc.shop.root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("state.damaged-")).count();
    assert_eq!(aside(), 1);
    put(&pc.shop.root.join("state.json"), b"{ broken");
    put(&pc.shop.root.join("state.last.json"), b"also broken");
    let state = pc.state();
    assert!(state.items.is_empty() && state.note.is_some());
    assert_eq!((aside(), pc.placed("one.asi")), (2, "1".into()));
}

#[test]
fn a_file_from_this_pc_goes_through_the_same_checks() {
    let pc = Pc::new("mine");
    let take = |path: &Path| pc.shop.take_file(&pc.state(), path);
    let mine = |id: &str| pc.shop.install(&mut pc.state(), id, "", None, &pc.fake).unwrap();
    let file = pc.dir.join("Cool Trainer.asi");
    let real = |rest: &[u8]| super::header::sample(0x8664, 4, 0x2022, 0x20B, rest);
    put(&file, &real(b"cool"));
    let id = take(&file).unwrap();
    assert_eq!(id, "mine-cool-trainer");
    assert!(mine(&id).is_none());
    assert_eq!(std::fs::read(pc.shop.mods.join("Cool Trainer.asi")).unwrap(), real(b"cool"));
    let view = pc.shop.view(&pc.state(), false, None);
    assert_eq!((view.items[0].name.as_str(), view.items[0].source, view.items[0].gone), ("Cool Trainer", Origin::Mine, false));

    let other = pc.dir.join("other/Cool Trainer.asi");
    put(&other, &real(b"another one"));
    let second = take(&other).unwrap();
    assert_eq!(second, "mine-cool-trainer-2");
    assert_eq!(mine(&second).unwrap().clashes[0].with_id.as_deref(), Some("mine-cool-trainer"));
    assert_eq!(take(&file).unwrap(), id, "the same file is the same item");
    assert!(file.is_file() && other.is_file());

    let zip = pc.dir.join("Mein Spielstand.zip");
    let files = save_files(&[(SLOT, b"theirs")]);
    zipped(&zip, &files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect::<Vec<_>>());
    let id = take(&zip).unwrap();
    assert!(mine(&id).is_none());
    assert_eq!((pc.state().items[&id].entry.kind, text(&pc.slot(SLOT).join("v3/0"))), (Kind::Save, "theirs".into()));

    for (name, inside) in [("empty.zip", "notes.txt"), ("bad.zip", "winmm.dll")] {
        let zip = pc.dir.join(name);
        zipped(&zip, &[(inside, b"x")]);
        let end = take(&zip).and_then(|id| pc.shop.install(&mut pc.state(), &id, "", None, &pc.fake).map(|_| ()));
        assert!(end.is_err(), "{name}");
    }
    assert!(take(&pc.dir.join("missing.zip")).is_err());
    let old = pc.dir.join("old.zip");
    zipped(&old, &[("old.asi", &super::header::sample(0x14C, 4, 0x2102, 0x10B, b"")), ("data/old.txt", b"x")]);
    assert_eq!(take(&old).unwrap_err(), "This mod is made for 32-bit programs and cannot run here.");
    assert!(!pc.shop.ready("mine-old").exists());
    put(&pc.dir.join("a.exe"), b"x");
    assert!(take(&pc.dir.join("a.exe")).is_err());
}

fn serve(files: BTreeMap<String, Vec<u8>>) -> (String, Arc<AtomicBool>) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/", server.local_addr().unwrap());
    let down = Arc::new(AtomicBool::new(false));
    let broken = down.clone();
    std::thread::spawn(move || {
        for stream in server.incoming().take(40) {
            let Ok(mut stream) = stream else { continue };
            let mut asked = Vec::new();
            let mut part = [0u8; 1024];
            while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut part) {
                    Ok(n) if n > 0 => asked.extend_from_slice(&part[..n]),
                    _ => break,
                }
            }
            let asked = String::from_utf8_lossy(&asked).into_owned();
            let path = asked.split(' ').nth(1).unwrap_or("/").trim_start_matches('/').to_string();
            let (status, body) = match files.get(&path) {
                _ if broken.load(Ordering::SeqCst) => ("500 Broken", Vec::new()),
                Some(body) => ("200 OK", body.clone()),
                None => ("404 Not Found", Vec::new()),
            };
            let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (base, down)
}

#[test]
fn the_list_and_the_files_come_over_the_net_and_are_checked() {
    let mut pc = Pc::new("net");
    let good = pc.offer("good", "mod", "1", &[("good.asi", b"good")]);
    let mut wrong = pc.offer("wrong", "mod", "1", &[("wrong.asi", b"wrong")]);
    wrong["sha256"] = "b".repeat(64).into();
    let mut long = pc.offer("long", "mod", "1", &[("long.asi", b"long")]);
    long["size"] = 20.into();
    let mut item = good.clone();
    item["pictures"] = serde_json::json!(["pictures/a.png", "pictures/b.png"]);
    let mut files: BTreeMap<String, Vec<u8>> = ["good-1.zip", "wrong-1.zip", "long-1.zip"].iter().map(|f| (f.to_string(), std::fs::read(pc.shop.root.join("try").join(f)).unwrap())).collect();
    std::fs::remove_dir_all(pc.shop.root.join("try")).unwrap();
    files.insert("catalog.json".into(), serde_json::json!({ "version": 1, "items": [item, wrong, long] }).to_string().into_bytes());
    files.insert("pictures/a.png".into(), b"\x89PNG\r\n\x1a\nabc".to_vec());
    files.insert("pictures/b.png".into(), b"<svg onload=1>".to_vec());
    let (base, down) = serve(files);
    pc.shop.base = base;
    assert_eq!(pc.shop.refresh(), Ok(None));
    assert_eq!(pc.shop.listing().len(), 3);
    assert!(pc.shop.picture("good", 0).unwrap().starts_with("data:image/png;base64,iVBOR"));
    assert!(pc.shop.picture("good", 1).is_err() && pc.shop.picture("good", 2).is_err() && pc.shop.picture("no", 0).is_err());

    let state = pc.state();
    assert_eq!(pc.shop.stage(&state, "good", &mut |_, _| false).unwrap_err(), crate::download::STOPPED);
    let mut seen = (0, 0);
    pc.shop.stage(&state, "good", &mut |got, total| { seen = (got, total); true }).unwrap();
    assert!(seen.0 == seen.1 && seen.0 > 0);
    pc.add("good");
    assert_eq!(pc.placed("good.asi"), "good");
    assert!(pc.install("wrong", "").unwrap_err().contains("not the file"));
    assert!(pc.install("long", "").unwrap_err().contains("larger"));
    assert_eq!(std::fs::read_dir(pc.shop.root.join("downloads")).unwrap().count(), 0);

    down.store(true, Ordering::SeqCst);
    assert!(pc.shop.refresh().is_err());
    assert_eq!(pc.shop.listing().len(), 3, "the last list stays");
    assert!(pc.shop.picture("good", 0).is_ok(), "pictures seen before stay");

    pc.shop.base = serve(BTreeMap::new()).0;
    assert_eq!(pc.shop.refresh(), Ok(None));
    let mut state = pc.state();
    state.checked = 1;
    let view = pc.shop.view(&state, false, None);
    assert!(view.empty && !view.offline);
    assert_eq!((view.items.len(), view.items[0].gone), (1, true));
}

#[test]
fn the_page_gets_the_shapes_it_expects() {
    let pc = Pc::new("shapes");
    let mut item = pc.offer("one", "menu", "1", &[("one.asi", b"1")]);
    item["use"] = "Press it".into();
    pc.list(&[item]);
    pc.add("one");
    let view = serde_json::to_value(pc.shop.view(&pc.state(), true, Some("Note".into()))).unwrap();
    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
    let set = |t: &str| t.split(' ').map(String::from).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys(&view), set("items offline empty checked note allOff mods failed"));
    let item = &view["items"][0];
    assert_eq!(keys(item), set("id kind name by text about use key slot pictures size version added changes gameOk source installed liked gone needs adds licence page failed"));
    assert_eq!(keys(&item["installed"]), set("version on update date"));
    assert_eq!((item["kind"].as_str(), item["source"].as_str(), item["use"].as_str()), (Some("menu"), Some("try"), Some("Press it")));
    pc.list(&[pc.offer("two", "mod", "1", &[("one.asi", b"2")])]);
    let check = serde_json::to_value(pc.asked("two")).unwrap();
    assert_eq!(keys(&check), set("clashes accept"));
    assert_eq!(keys(&check["clashes"][0]), set("kind soft blocked what withId withName mine theirs"));
    assert_eq!(serde_json::from_str::<Action>("\"turnOn\"").unwrap(), Action::TurnOn);
    assert_eq!(serde_json::from_str::<Choice>("\"back\"").unwrap(), Choice::Back);
    let answer = Answer { done: false, view: None, check: None, id: Some("x".into()) };
    assert_eq!(serde_json::to_string(&answer).unwrap(), r#"{"done":false,"id":"x"}"#);
}

fn head(title: &str, body: usize, date: u64) -> Vec<u8> {
    let mut out = vec![0u8; 296];
    out[0] = 6;
    out[4..8].copy_from_slice(&(body as u32).to_le_bytes());
    out[8..16].copy_from_slice(b"\x01\x02\x03\x04\x05\x06\x07\x08");
    out[16..20].copy_from_slice(&(date as u32).to_le_bytes());
    for (i, c) in title.encode_utf16().enumerate() {
        out[36 + 2 * i..38 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    out
}

fn real_body(name: &str, word: &str) -> Vec<u8> {
    let mut out = vec![7u8; 0x170];
    out[..8].copy_from_slice(b"ASAV\x02\0\0\0");
    out[296..296 + name.len()].copy_from_slice(name.as_bytes());
    out.extend_from_slice(word.as_bytes());
    out
}

fn real(number: u32, title: &str, date: u64) -> (Vec<u8>, Vec<u8>) {
    let mut body = real_body(&format!("SARC{number:04}"), title);
    body[0x152] = u8::from(number == 15);
    body[0x15c..0x160].copy_from_slice(&number.to_le_bytes());
    let mut head = head(title, body.len(), date);
    saves::seal(&mut body, &mut head);
    (body, head)
}

fn real_manifest(name: &str) -> Vec<u8> {
    [name, name, "Save Game Data", "Save Game Header"].iter().flat_map(|s| (s.len() as u32).to_le_bytes().into_iter().chain(s.bytes())).collect()
}

fn sarc(number: u32) -> String {
    saves::slot_container(number)
}

fn pack(pc: &Pc, id: &str, version: &str, slots: &[(u32, &str)]) -> serde_json::Value {
    let set = format!("{}/11111111-2222-3333-4444-555555555555", saves::XUID);
    let mut files = Vec::new();
    for (number, title) in slots {
        let (container, name) = (sarc(*number), format!("SARC{number:04}"));
        let (body, head) = real(*number, title, T + 5000 + u64::from(*number));
        files.push((format!("{set}/{container}/v3/1"), head));
        files.push((format!("{set}/{container}/v3/0"), body));
        files.push((format!("{set}/{container}/v3/manifest"), real_manifest(&name)));
    }
    let files: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    pc.offer(id, "save", version, &files)
}

fn holds(pc: &Pc, number: u32, from: u32, title: &str) {
    let (dir, name) = (pc.slot(&sarc(number)).join("v3"), format!("SARC{number:04}"));
    let (body, head) = real(number, title, T + 5000 + u64::from(from));
    assert_eq!(std::fs::read(dir.join("0")).unwrap(), body, "slot {number}");
    assert_eq!(std::fs::read(dir.join("1")).unwrap(), head);
    assert_eq!(std::fs::read(dir.join("manifest")).unwrap(), real_manifest(&name));
}

fn there(pc: &Pc) -> Vec<String> {
    let all = std::fs::read_dir(pc.slot("x").parent().unwrap()).unwrap().flatten();
    let mut all: Vec<String> = all.map(|e| e.file_name().to_string_lossy().split('~').next().unwrap().to_string()).collect();
    all.sort();
    all
}

fn tos(check: &Check) -> Vec<Option<&str>> {
    check.saves.as_ref().unwrap().iter().map(|r| r.to.as_deref()).collect()
}

#[test]
fn slot_names_carry_the_right_number() {
    assert_eq!((sarc(0).as_str(), sarc(15).as_str()), ("SARC0000~f3a9b4e1a0576c96", "SARC0015~f3ad35e1a05a7da0"));
    assert_eq!((sarc(2).as_str(), sarc(1).as_str()), (SLOT, OTHER_SLOT));
    assert_eq!(saves::slot_number(&sarc(14)), Some(14));
    for bad in ["SARC0016~x", "SARC14~x", "SARC+001~x", "Player~x", "sarc0001~x"] {
        assert_eq!(saves::slot_number(bad), None, "{bad}");
    }
}

#[test]
fn a_save_goes_to_the_lowest_free_slot_with_one_click() {
    let pc = Pc::new("free");
    for n in [0, 1, 3] {
        pc.save(&sarc(n), 7, format!("mine {n}").as_bytes(), 100);
    }
    pc.save(&sarc(15), 9, b"my autosave", 200);
    pc.save(PLAYER, 1, b"my profile", 50);
    pc.list(&[pack(&pc, "one", "1", &[(0, "Down to Earth")]), pack(&pc, "auto", "1", &[(15, "(Autosave) Feng Shui")])]);
    pc.add("one");
    holds(&pc, 2, 0, "Down to Earth");
    assert_eq!(pc.shop.view(&pc.state(), false, None).items[0].slot.as_deref(), Some("Slot 3"));
    pc.add("auto");
    holds(&pc, 4, 15, "(Autosave) Feng Shui");
    for n in [0, 1, 3] {
        assert_eq!(text(&pc.slot(&sarc(n)).join("v7/0")), format!("mine {n}"));
    }
    assert_eq!((text(&pc.slot(&sarc(15)).join("v9/0")), pc.slot(&sarc(15)).join("v3").exists()), ("my autosave".into(), false));
    assert!(pc.remove("one", Choice::Plain, "").is_none());
    assert_eq!(there(&pc), ["Player", "SARC0000", "SARC0001", "SARC0003", "SARC0004", "SARC0015"]);
    pc.turn("auto", false, "");
    pc.turn("auto", true, "");
    holds(&pc, 2, 15, "(Autosave) Feng Shui");
    assert!(pc.remove("auto", Choice::Plain, "").is_none());
    assert_eq!(there(&pc), ["Player", "SARC0000", "SARC0001", "SARC0003", "SARC0015"]);
}

#[test]
fn a_pack_asks_which_saves_and_takes_only_those() {
    let pc = Pc::new("pack");
    pc.save(&sarc(0), 7, b"mine", 100);
    pc.list(&[pack(&pc, "pack", "1", &[(0, "Gone Fishing"), (1, "Gear Up"), (2, ""), (15, "Pipework")])]);
    let check = pc.asked("pack");
    assert!(check.clashes.is_empty() && pc.state().items.is_empty());
    assert_eq!((check.free, tos(&check)), (Some(14), vec![Some("Slot 2"), Some("Slot 3"), Some("Slot 4"), Some("Slot 5")]));
    let rows = check.saves.as_ref().unwrap();
    assert_eq!((rows[0].title.as_str(), rows[0].from.as_str(), rows[0].date, rows[2].title.as_str(), rows[3].from.as_str()), ("Gone Fishing", "Slot 1", T + 5000, "Slot 3", "Autosave"));
    assert!(pc.install("pack", &check.accept).unwrap().is_some(), "nothing goes in before the player chose");
    assert_eq!(there(&pc), ["SARC0000"]);

    assert!(pc.pick("pack", "", Some(&[])).is_err() && pc.pick("pack", "", Some(&["SARC0009~0000000000000000"])).is_err());
    assert!(pc.pick("pack", "", Some(&[&sarc(1), &sarc(15)])).unwrap().is_none());
    holds(&pc, 1, 1, "Gear Up");
    holds(&pc, 2, 15, "Pipework");
    assert_eq!(there(&pc), ["SARC0000", "SARC0001", "SARC0002"]);

    assert!(pc.pick("pack", "", Some(&[&sarc(0)])).unwrap().is_none(), "one more of the same pack");
    holds(&pc, 3, 0, "Gone Fishing");
    assert_eq!(pc.shop.view(&pc.state(), false, None).items[0].slot.as_deref(), Some("Slot 2, Slot 3, Slot 4"));
    pc.turn("pack", false, "");
    assert_eq!(there(&pc), ["SARC0000"]);
    assert!(pc.turn("pack", true, "").is_none());
    assert_eq!(there(&pc), ["SARC0000", "SARC0001", "SARC0002", "SARC0003"]);
    assert!(pc.remove("pack", Choice::Plain, "").is_none());
    assert_eq!((there(&pc), text(&pc.slot(&sarc(0)).join("v7/0"))), (vec!["SARC0000".to_string()], "mine".into()));
}

#[test]
fn without_a_free_slot_the_player_is_asked_and_gets_the_own_save_back() {
    let pc = Pc::new("full");
    for n in 0..15 {
        pc.save(&sarc(n), 7, format!("mine {n}").as_bytes(), if n == 6 { 10 } else { 100 + u64::from(n) });
    }
    pc.save(&sarc(15), 9, b"my autosave", 1);
    pc.list(&[pack(&pc, "pack", "1", &[(3, "Swamped"), (15, "Moses")])]);
    let check = pc.asked("pack");
    assert_eq!((check.free, tos(&check), check.clashes.len()), (Some(0), vec![None, None], 0));
    let both = [sarc(3), sarc(15)];
    let both: Vec<&str> = both.iter().map(String::as_str).collect();
    let check = pc.pick("pack", "", Some(&both)).unwrap().unwrap();
    let named: Vec<_> = check.clashes.iter().map(|c| (c.kind, c.what.as_str(), c.mine)).collect();
    assert_eq!(named, [(ClashKind::Save, "Slot 4", Some(T + 103)), (ClashKind::Save, "Slot 7", Some(T + 10))]);
    assert!(pc.pick("pack", &check.accept, Some(&both[..1])).unwrap().is_some(), "another choice is another question");
    assert_eq!(text(&pc.slot(&sarc(3)).join("v7/0")), "mine 3");
    assert!(pc.pick("pack", &check.accept, Some(&both)).unwrap().is_none());
    holds(&pc, 3, 3, "Swamped");
    holds(&pc, 6, 15, "Moses");
    assert_eq!(text(&pc.slot(&sarc(15)).join("v9/0")), "my autosave");
    assert!(pc.remove("pack", Choice::Plain, "").is_none());
    assert_eq!((text(&pc.slot(&sarc(3)).join("v7/0")), text(&pc.slot(&sarc(6)).join("v7/0"))), ("mine 3".into(), "mine 6".into()));
}

#[test]
fn a_save_with_another_layout_stays_in_its_own_slot() {
    let pc = Pc::new("layout");
    pc.save(&sarc(0), 7, b"mine", 100);
    let name = "SARC0000";
    let set = format!("{}/11111111-2222-3333-4444-555555555555/{}/v3", saves::XUID, sarc(0));
    let good = || (real_body(name, "x"), real_manifest(name));
    let twice = (real_body(name, name), real_manifest(name));
    let elsewhere = (real_body("other", name), real_manifest(name));
    let manifest = (good().0, ["SARC0000", "SARC0000", "Something", "Else"].iter().flat_map(|s| (s.len() as u32).to_le_bytes().into_iter().chain(s.bytes())).collect());
    for (i, (body, manifest)) in [twice, elsewhere, manifest].into_iter().enumerate() {
        let id = format!("odd-{i}");
        let one = head("Title", body.len(), T);
        pc.list(&[pc.offer(&id, "save", "1", &[(&format!("{set}/0"), &body), (&format!("{set}/1"), &one), (&format!("{set}/manifest"), &manifest)])]);
        let check = pc.asked(&id);
        assert_eq!((check.clashes[0].kind, check.clashes[0].what.as_str(), tos(&check)), (ClashKind::Save, "Slot 1", vec![None]), "{id}");
    }
    let (body, manifest) = good();
    let one = head("Title", body.len() + 1, T);
    pc.list(&[pc.offer("size", "save", "1", &[(&format!("{set}/0"), &body), (&format!("{set}/1"), &one), (&format!("{set}/manifest"), &manifest)])]);
    assert_eq!(pc.asked("size").clashes.len(), 1);
}

#[test]
fn a_damaged_save_is_refused_and_nothing_is_written() {
    let pc = Pc::new("damaged");
    pc.save(&sarc(0), 7, b"mine", 100);
    let set = format!("{}/11111111-2222-3333-4444-555555555555/{}/v3", saves::XUID, sarc(0));
    let before = own::print(&pc.shop.data);
    for (i, (blob, at)) in [(0, 0x24), (0, 0x160), (0, 0x171), (1, 8), (1, 12), (1, 17), (1, 60)].into_iter().enumerate() {
        let (body, head) = real(0, "Gear Up", T);
        let mut both = [body, head];
        both[blob][at] ^= 1;
        let id = format!("bad-{i}");
        pc.list(&[pc.offer(&id, "save", "1", &[(&format!("{set}/0"), &both[0]), (&format!("{set}/1"), &both[1]), (&format!("{set}/manifest"), &real_manifest("SARC0000"))])]);
        assert_eq!(pc.install(&id, "").err().as_deref(), Some("The save Gear Up is damaged. Nothing was changed."), "{blob} {at}");
        assert!(pc.state().items.is_empty());
    }
    assert_eq!(own::print(&pc.shop.data), before);
}

#[test]
fn moving_saves_can_be_switched_off() {
    let mut pc = Pc::new("plain");
    pc.shop.moves = false;
    pc.save(&sarc(0), 7, b"mine", 100);
    pc.list(&[pack(&pc, "one", "1", &[(0, "Gear Up")]), pack(&pc, "two", "1", &[(4, "Gear Up")])]);
    let check = pc.asked("one");
    assert_eq!((check.clashes[0].kind, check.clashes[0].what.as_str()), (ClashKind::Save, "Slot 1"));
    pc.add("two");
    holds(&pc, 4, 4, "Gear Up");
}

#[test]
fn a_moved_save_that_was_played_on_stays_and_the_others_go() {
    let pc = Pc::new("moved-played");
    pc.save(&sarc(0), 7, b"mine", 100);
    pc.list(&[pack(&pc, "pack", "1", &[(0, "Gear Up"), (1, "Moses")])]);
    let both = [sarc(0), sarc(1)];
    let both: Vec<&str> = both.iter().map(String::as_str).collect();
    pc.pick("pack", "", Some(&both)).unwrap();
    pc.save(&sarc(1), 4, b"played on", 900);
    pc.list(&[pack(&pc, "pack", "2", &[(0, "Gear Up"), (1, "Moses, newer")])]);
    pc.add("pack");
    assert_eq!(text(&pc.slot(&sarc(1)).join("v4/0")), "played on", "an update never touches it");
    holds(&pc, 2, 1, "Moses, newer");
    holds(&pc, 3, 0, "Gear Up");
    let check = pc.remove("pack", Choice::Plain, "").unwrap();
    assert_eq!((check.clashes.len(), check.clashes[0].what.as_str()), (1, "Slot 2"));
    assert!(pc.remove("pack", Choice::Keep, &check.accept).is_none());
    assert_eq!((there(&pc), text(&pc.slot(&sarc(1)).join("v4/0"))), (vec!["SARC0000".to_string(), "SARC0001".into()], "played on".into()));
}

#[test]
fn real_save_packs_are_known_and_fit_in_other_slots() {
    let Some(dir) = std::env::var_os("LEILA_TEST_SAVES") else { return };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| catalog::extension(&p.to_string_lossy()) == "zip").collect();
    files.sort();
    let (mut seen, mut done) = (0, 0);
    for file in &files {
        let source = catalog::sha(file).unwrap();
        let preview = saves::preview(Path::new("none"), file).unwrap();
        let set = &preview.sets[preview.chosen].id;
        let looks = saves::looks(file, set).unwrap();
        let slots: Vec<String> = looks.keys().filter(|c| c.starts_with("SARC")).cloned().collect();
        for c in &slots {
            assert!(looks[c].moves && !looks[c].title.is_empty() && looks[c].date.is_some(), "{} {c}", file.display());
        }
        seen += slots.len();
        for part in slots.chunks(8) {
            let pc = Pc::new("real");
            pc.save(&sarc(0), 1, b"mine", 1);
            let moved: Vec<(String, String)> = part.iter().enumerate().map(|(i, c)| (c.clone(), sarc(14 - i as u32))).map(|(c, to)| if c == to { (c, sarc(1)) } else { (c, to) }).collect();
            saves::import_to(&pc.shop.data, file, set, &moved, false).unwrap();
            let user = pc.slot("x").parent().unwrap().to_path_buf();
            let after = saves::looks(&user, "").unwrap();
            for (from, to) in &moved {
                let (a, b) = (&looks[from], &after[to]);
                assert!(from != to && b.moves && a.title == b.title && a.date == b.date, "{} {from} {to}", file.display());
            }
            assert_eq!(text(&pc.slot(&sarc(0)).join("v1/0")), "mine");
            done += moved.len();

            let last = moved.last().unwrap().1.clone();
            let version = std::fs::read_dir(pc.slot(&last)).unwrap().flatten().next().unwrap().path();
            let mut body = std::fs::read(version.join("0")).unwrap();
            let middle = body.len() / 2;
            body[middle] ^= 1;
            std::fs::write(version.join("0"), body).unwrap();
            let damaged = saves::looks(&user, "").unwrap();
            assert!(damaged[&last].broken && !damaged[&last].moves);
            let other = Pc::new("real-damaged");
            other.save(&sarc(0), 1, b"mine", 1);
            let before = own::print(&other.shop.data.join("7952987A/saves"));
            assert_eq!(saves::import_to(&other.shop.data, &user, "", &[(last, sarc(2))], false).err().as_deref(), Some("This save is damaged."));
            assert_eq!(own::print(&other.shop.data.join("7952987A/saves")), before);
        }
        assert_eq!(catalog::sha(file).unwrap(), source);
        println!("{}: {} saves", file.file_name().unwrap().to_string_lossy(), slots.len());
    }
    println!("{} packs, {seen} saves, {done} moved", files.len());
    assert!(seen > 0 && seen == done);
}

fn runs(mut item: serde_json::Value, needs: &[&str]) -> serde_json::Value {
    item["runs"] = "vise".into();
    item["needs"] = serde_json::json!(needs);
    item
}

fn script_mods(pc: &Pc) -> [serde_json::Value; 2] {
    let core: &[(&str, &[u8])] = &[("vise_core.dll", b"core"), ("plugins/luau.asi", b"luau"), ("profiles/a.json", b"{}"), ("licenses/x.txt", b"text")];
    let menu: &[(&str, &[u8])] = &[("plugins/menu.asi", b"menu"), ("plugins/menu.ini", b"a=1")];
    [runs(pc.offer("vise", "mod", "1", core), &[]), runs(pc.offer("menu", "menu", "1", menu), &["vise"])]
}

#[test]
fn a_script_mod_brings_what_it_needs_into_its_own_folder() {
    let mut pc = Pc::new("vise");
    pc.list(&script_mods(&pc));
    let vise = pc.shop.vise();
    let at = |file: &str| text(&vise.join(file));
    let view = pc.shop.view(&pc.state(), false, None);
    assert_eq!((view.items[1].adds.as_slice(), view.items[1].needs.as_slice()), ([Extra { id: "vise".into(), name: "VISE".into() }].as_slice(), ["vise".to_string()].as_slice()));
    assert!(pc.shop.scripts(&pc.state()).is_none());
    pc.add("menu");
    let state = pc.state();
    assert!(state.items["vise"].on && state.items["menu"].on && state.placed.is_empty());
    assert_eq!((at("vise_core.dll"), at("plugins/luau.asi"), at("plugins/menu.asi"), at("licenses/x.txt")), ("core".into(), "luau".into(), "menu".into(), "(none)".into()));
    assert!(pc.shop.item("vise").join("licenses/x.txt").is_file() && !pc.shop.mods.exists());
    assert_eq!(pc.shop.scripts(&state), Some(vise.clone()));
    assert!(pc.shop.view(&state, false, None).items[1].adds.is_empty());

    put(&vise.join("plugins/menu.ini"), b"a=2 by the player");
    put(&vise.join("vise.log"), b"log");
    pc.engine("two");
    assert!(pc.start().is_empty());
    assert_eq!((at("plugins/menu.ini"), at("vise_core.dll")), ("a=2 by the player".into(), "core".into()));

    let check = pc.turn("vise", false, "").unwrap();
    let c = &check.clashes[0];
    assert_eq!((check.clashes.len(), c.kind, c.what.as_str(), c.with_id.as_deref(), c.with_name.as_deref()), (1, ClashKind::Needs, "VISE", Some("menu"), Some("MENU")));
    assert!(pc.state().items["vise"].on);
    assert!(pc.turn("vise", false, &check.accept).is_none());
    let state = pc.state();
    assert!(!state.items["vise"].on && !state.items["menu"].on && pc.shop.scripts(&state).is_none());
    assert_eq!((at("vise_core.dll"), at("plugins/menu.asi"), at("vise.log")), ("(none)".into(), "(none)".into(), "log".into()));

    assert!(pc.turn("menu", true, "").is_none());
    assert!(pc.state().items["vise"].on);
    assert_eq!((at("vise_core.dll"), at("plugins/menu.ini")), ("core".into(), "a=2 by the player".into()));

    let check = pc.remove("vise", Choice::Plain, "").unwrap();
    assert_eq!(check.clashes[0].kind, ClashKind::Needs);
    assert!(pc.remove("vise", Choice::Plain, &check.accept).is_none());
    assert!(!pc.state().items.contains_key("vise") && !pc.state().items["menu"].on);
    assert!(pc.turn("menu", true, "").is_none(), "what is missing is fetched again");
    assert!(pc.state().items["vise"].on);
    assert!(pc.remove("menu", Choice::Plain, "").is_none());
    assert!(pc.state().items["vise"].on, "what came along stays");
    assert!(pc.remove("vise", Choice::Plain, "").is_none());
    assert_eq!(at("vise_core.dll"), "(none)");
}

#[test]
fn the_script_folder_has_the_same_rules_as_the_mods_folder() {
    let pc = Pc::new("vise-rules");
    let [core, menu] = script_mods(&pc);
    let twin = runs(pc.offer("twin", "mod", "1", &[("plugins/MENU.asi", b"another")]), &["vise"]);
    let plain = pc.offer("plain", "mod", "1", &[("plugins/menu.asi", b"a mod"), ("plain.asi", b"p")]);
    let odd = runs(pc.offer("odd", "mod", "1", &[("vise_core.dll", b"other core")]), &["vise"]);
    let lost = runs(pc.offer("lost", "mod", "1", &[("plugins/l.asi", b"l")]), &["not-there"]);
    let proxy = runs(pc.offer("proxy", "mod", "1", &[("xinput1_4.dll", b"x"), ("plugins/l.asi", b"l")]), &[]);
    pc.list(&[core, menu, twin, plain, odd, lost, proxy]);
    let vise = pc.shop.vise();
    put(&vise.join("plugins/luau.asi"), b"my own");
    let check = pc.asked("menu");
    assert_eq!((check.clashes.len(), check.clashes[0].blocked, check.clashes[0].what.as_str()), (1, true, "plugins/luau.asi"));
    assert!(pc.install("menu", &check.accept).unwrap().is_some() && pc.state().items.is_empty());
    assert_eq!((text(&vise.join("plugins/luau.asi")), vise.join("vise_core.dll").exists()), ("my own".into(), false));
    std::fs::remove_file(vise.join("plugins/luau.asi")).unwrap();

    pc.add("menu");
    let check = pc.asked("twin");
    assert_eq!((check.clashes.len(), check.clashes[0].kind, check.clashes[0].with_id.as_deref()), (1, ClashKind::File, Some("menu")));
    pc.add("plain");
    assert_eq!((text(&vise.join("plugins/menu.asi")), pc.state().placed.len()), ("menu".into(), 2));
    assert!(pc.install("twin", &check.accept).unwrap().is_none());
    assert_eq!(text(&vise.join("plugins/MENU.asi")), "another");
    assert!(!pc.state().items["menu"].on && pc.state().items["vise"].on);

    let check = pc.asked("odd");
    assert!(check.clashes.iter().any(|c| c.blocked && c.with_id.as_deref() == Some("vise")));
    assert!(pc.install("odd", &check.accept).unwrap().is_some());
    assert!(pc.install("lost", "").is_err() && pc.install("proxy", "").is_err());
    assert!(!pc.state().items.contains_key("lost") && !pc.state().items.contains_key("proxy"));
}

#[test]
fn a_failure_undoes_what_was_brought_along_too() {
    let pc = Pc::new("vise-undo");
    pc.list(&script_mods(&pc));
    std::fs::create_dir_all(pc.shop.vise().join("plugins/menu.ini.leila-part")).unwrap();
    assert!(pc.install("menu", "").is_err());
    let state = pc.state();
    assert!(state.items.is_empty() && state.vise.is_empty());
    assert!(!pc.shop.vise().join("vise_core.dll").exists() && !pc.shop.item("vise").exists() && !pc.shop.item("menu").exists());
    std::fs::remove_dir_all(pc.shop.vise().join("plugins")).unwrap();
    pc.add("menu");
}

#[test]
fn turning_off_for_a_clash_names_those_that_need_it() {
    let pc = Pc::new("chain");
    let mut second = pc.offer("second", "mod", "1", &[("second.asi", b"2")]);
    second["needs"] = serde_json::json!(["first"]);
    let mut third = pc.offer("third", "mod", "1", &[("third.asi", b"3")]);
    third["needs"] = serde_json::json!(["second"]);
    let mut ring = pc.offer("ring", "mod", "1", &[("ring.asi", b"r")]);
    ring["needs"] = serde_json::json!(["ring-two"]);
    let mut ring_two = pc.offer("ring-two", "mod", "1", &[("ring2.asi", b"r")]);
    ring_two["needs"] = serde_json::json!(["ring"]);
    pc.list(&[pc.offer("first", "mod", "1", &[("a.dll", b"1")]), second, third, pc.offer("rival", "mod", "1", &[("a.dll", b"9")]), ring, ring_two]);
    pc.add("third");
    assert_eq!(pc.state().items.len(), 3);
    let check = pc.asked("rival");
    let named: Vec<_> = check.clashes.iter().map(|c| (c.kind, c.with_id.as_deref().unwrap())).collect();
    assert_eq!(named, [(ClashKind::File, "first"), (ClashKind::Needs, "second"), (ClashKind::Needs, "third")]);
    assert!(pc.install("rival", &check.accept).unwrap().is_none());
    let on: Vec<String> = pc.state().items.values().filter(|i| i.on).map(|i| i.entry.id.clone()).collect();
    assert_eq!((on, pc.placed("a.dll"), pc.placed("third.asi")), (vec!["rival".to_string()], "9".into(), "(none)".into()));
    pc.add("ring");
    assert!(pc.state().items["ring-two"].on);
}

#[test]
fn the_new_catalogue_fields_are_checked() {
    let list = vec![
        edited("runs", "runs", "vise".into()),
        edited("strange", "runs", "wine".into()),
        edited("self", "needs", serde_json::json!(["self"])),
        edited("bad-need", "needs", serde_json::json!(["../up"])),
        edited("many", "needs", serde_json::json!(["a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9"])),
        edited("needs", "needs", serde_json::json!(["runs"])),
    ];
    assert_eq!(ids(list), ["runs", "needs"]);
    let source = |s: &str| {
        let bytes = serde_json::json!({ "version": 1, "items": [edited("one", "source", s.into())] }).to_string();
        parse(bytes.as_bytes(), BASE, RELEASES).unwrap().remove(0).source
    };
    assert_eq!(source("https://github.com/someone/A-Mod/").as_deref(), Some("https://github.com/someone/A-Mod"));
    for bad in ["https://github.com.evil.com/a", "http://github.com/a", "https://github.com/", "https://github.com/a/../b", "https://github.com/a?x=1", "javascript:alert(1)", "https://github.com@evil.com/a"] {
        assert_eq!(source(bad), None, "{bad}");
    }
    let mark = |p: &str| Mark { path: p.into(), size: 1, sha256: "a".into() };
    let to = |files: &[&str]| package::vise_pieces(&files.iter().map(|f| mark(f)).collect::<Vec<_>>()).map(|p| p.into_iter().map(|p| p.to).collect::<Vec<_>>());
    assert_eq!(to(&["plugins/a.asi", "plugins/locales/de.json", "readme.txt"]).unwrap(), ["plugins/a.asi", "plugins/locales/de.json"]);
    assert_eq!(to(&["VISE/vise_core.dll", "VISE/Scripts/a.luau", "VISE/LICENSE", "VISE/tool.exe"]).unwrap(), ["vise_core.dll", "Scripts/a.luau"]);
    assert!(to(&["plugins/a.asi", "xinput1_4.dll"]).is_err() && to(&["readme.txt"]).is_err());
}

#[test]
fn the_players_profile_is_never_part_of_an_added_save() {
    let pc = Pc::new("profile");
    pc.list(&[offer_save(&pc, "great", &[(SLOT, b"theirs"), (PLAYER, b"their profile")])]);
    pc.add("great");
    assert_eq!(text(&pc.slot(PLAYER).join("v3/0")), "their profile");
    pc.save(PLAYER, 4, b"my profile now", 900);
    pc.save(OTHER_SLOT, 1, b"my own game", 900);
    assert!(pc.remove("great", Choice::Plain, "").is_none(), "nothing to ask");
    assert_eq!((text(&pc.slot(PLAYER).join("v4/0")), text(&pc.slot(OTHER_SLOT).join("v1/0"))), ("my profile now".into(), "my own game".into()));
    assert!(!pc.slot(SLOT).exists());

    pc.add("great");
    let mut state = pc.state();
    let mut slot = state.items["great"].slots[0].clone();
    slot.container = PLAYER.into();
    slot.place = slot.place.replace(SLOT, PLAYER);
    state.items.get_mut("great").unwrap().slots.push(slot);
    state.save(&pc.shop.root).unwrap();
    assert!(pc.remove("great", Choice::Plain, "").is_none(), "an older list names it too");
    assert_eq!(text(&pc.slot(PLAYER).join("v4/0")), "my profile now");
}

fn unpacked(pc: &Pc, build: &str) {
    let source = pc.dir.join("source");
    put(&source.join("leila.exe"), b"engine");
    crate::paths::install_engine(&pc.shop.cfg.install_dir, build, &source).unwrap();
}

fn started(pc: &Pc, build: &str) -> Result<(), String> {
    crate::paths::mark_started(&pc.shop.cfg.install_dir, build).unwrap();
    crate::paths::cleanup_old(&pc.shop.cfg.install_dir, build, build)
}

#[test]
fn what_a_mod_wrote_survives_a_change_made_before_the_new_engine_is_unpacked() {
    let mut pc = Pc::new("early");
    unpacked(&pc, "one");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1"), ("one.ini", b"speed=1")]), pc.offer("two", "mod", "1", &[("two.asi", b"2")])]);
    pc.add("one");
    pc.add("two");
    put(&pc.shop.mods.join("radio.json"), b"my stations");
    put(&pc.shop.mods.join("Data/progress.db"), b"my progress");
    put(&pc.shop.mods.join("one.ini"), b"speed=9");
    pc.engine("two");
    pc.turn("two", false, "");
    unpacked(&pc, "two");
    assert!(pc.start().is_empty());
    assert_eq!(started(&pc, "two"), Ok(()));
    assert!(!pc.shop.mods_of("one").exists());
    assert_eq!((pc.placed("radio.json"), pc.placed("Data/progress.db")), ("my stations".into(), "my progress".into()));
    assert_eq!((pc.placed("one.ini"), pc.placed("one.asi"), pc.placed("two.asi")), ("speed=9".into(), "1".into(), "(none)".into()));
}

#[test]
fn settings_that_could_not_be_kept_are_tried_again_before_anything_is_cleaned() {
    let mut pc = Pc::new("again");
    unpacked(&pc, "one");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1"), ("one.ini", b"speed=1")])]);
    pc.add("one");
    put(&pc.shop.mods.join("one.ini"), b"speed=9");
    put(&pc.shop.kept("one"), b"in the way");
    pc.engine("two");
    unpacked(&pc, "two");
    assert_eq!(pc.start().len(), 1);
    assert_eq!(pc.state().build, "one");
    assert!(started(&pc, "two").is_err());
    assert_eq!(text(&pc.shop.mods_of("one").join("one.ini")), "speed=9");
    std::fs::remove_file(pc.shop.kept("one")).unwrap();
    assert!(pc.start().is_empty());
    assert_eq!((pc.placed("one.ini"), pc.placed("one.asi")), ("speed=9".into(), "1".into()));
    assert_eq!(started(&pc, "two"), Ok(()));
}

#[test]
fn the_players_own_mods_survive_a_new_engine() {
    for workshop in [false, true] {
        let mut pc = Pc::new("own-mods");
        unpacked(&pc, "one");
        if workshop {
            pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1")])]);
            pc.add("one");
        }
        let lasting = pc.shop.others[0].clone();
        put(&lasting.join("same.asi"), b"newer");
        for (file, body) in [("own.asi", "own"), ("own.ini", "mine"), ("maps/a.dll", "deep"), ("same.asi", "older")] {
            put(&pc.shop.mods.join(file), body.as_bytes());
        }
        pc.engine("two");
        unpacked(&pc, "two");
        assert!(pc.start().is_empty());
        assert_eq!(started(&pc, "two"), Ok(()));
        assert!(!pc.shop.mods_of("one").exists());
        assert_eq!(["own.asi", "own.ini", "maps/a.dll", "same.asi"].map(|f| text(&lasting.join(f))), ["own", "mine", "deep", "newer"]);
        let aside = std::fs::read_dir(pc.shop.root.join("own")).unwrap().flatten().next().unwrap().path();
        assert_eq!(text(&aside.join("same.asi")), "older");
        assert_eq!(pc.placed("one.asi"), if workshop { "1" } else { "(none)" });
        assert!(pc.start().is_empty());
        assert_eq!(text(&lasting.join("own.asi")), "own");
    }
}

#[test]
fn a_save_that_names_a_mod_turns_it_off_and_back_on_when_it_fails() {
    let pc = Pc::new("said-both");
    let mut save = offer_save(&pc, "great", &[(SLOT, b"theirs")]);
    save["clashes"] = serde_json::json!(["one"]);
    let mut broken = pc.offer("odd", "preset", "1", &[("a.json", b"{}")]);
    broken["clashes"] = serde_json::json!(["one"]);
    pc.list(&[save, broken, pc.offer("one", "mod", "1", &[("one.asi", b"1")])]);
    pc.add("one");
    let check = pc.asked("odd");
    assert!(pc.install("odd", &check.accept).is_err());
    assert!(pc.state().items["one"].on && pc.placed("one.asi") == "1");

    let check = pc.asked("great");
    assert_eq!((check.clashes[0].kind, check.clashes[0].soft), (ClashKind::Said, false));
    assert!(pc.install("great", &check.accept).unwrap().is_none());
    assert!(!pc.state().items["one"].on && pc.placed("one.asi") == "(none)");

    let check = pc.turn("one", true, "").expect("a note");
    assert_eq!((check.clashes.len(), check.clashes[0].kind, check.clashes[0].soft), (1, ClashKind::Said, true));
    assert!(pc.turn("one", true, &check.accept).is_none());
    assert!(pc.state().items["one"].on && pc.state().items["great"].on);
}

#[test]
fn settings_that_another_one_replaced_can_be_used_again() {
    let pc = Pc::new("again-in-use");
    pc.list(&[profile(&pc, "first", |o| o.mouse_keyboard = !o.mouse_keyboard), profile(&pc, "second", |o| o.hdr = !o.hdr)]);
    let first = options_of(&pc);
    pc.install("first", &pc.asked("first").accept).unwrap();
    let a = options_of(&pc);
    pc.install("second", &pc.asked("second").accept).unwrap();
    assert!(!pc.state().items["first"].on && options_of(&pc) != a);
    let check = pc.turn("first", true, "").expect("a question");
    assert!(pc.turn("first", true, &check.accept).is_none());
    assert!(pc.state().items["first"].on && !pc.state().items["second"].on && options_of(&pc) == a);
    assert!(pc.remove("second", Choice::Plain, "").is_none() && options_of(&pc) == a);
    assert!(pc.remove("first", Choice::Plain, "").is_none() && options_of(&pc) == first);
}

fn options_of(pc: &Pc) -> String {
    own::options_print(&pc.fake.now())
}

#[test]
fn two_that_need_the_same_thing_can_be_added_at_once() {
    let pc = Pc::new("at-once");
    let mut offers = vec![pc.offer("base", "mod", "1", &[("base.asi", &[7; 200_000])])];
    for id in ["one", "two", "three"] {
        let mut item = pc.offer(id, "mod", "1", &[(&format!("{id}.asi"), id.as_bytes())]);
        item["needs"] = serde_json::json!(["base"]);
        offers.push(item);
    }
    pc.list(&offers);
    let (shop, state) = (&pc.shop, &pc.state());
    std::thread::scope(|s| {
        let all: Vec<_> = ["base", "one", "two", "three"].map(|id| s.spawn(move || shop.stage_all(state, id, true, &mut |_, _| true))).into_iter().collect();
        assert!(all.into_iter().all(|t| t.join().unwrap().is_ok()));
    });
    for id in ["one", "two", "three", "base"] {
        pc.add(id);
    }
    assert_eq!(pc.placed("base.asi").len(), 200_000);

    let at = pc.shop.ready("held");
    let held = Stage::begin(at.clone(), &mut || true).unwrap();
    assert_eq!(Stage::begin(at.clone(), &mut || false).err().as_deref(), Some(crate::download::STOPPED));
    drop(held);
    assert!(Stage::begin(at, &mut || false).is_ok());
}

#[test]
fn a_second_change_waits_for_the_first_one() {
    let shared = Arc::new(Shared::default());
    let turn = next_turn();
    let held = shared.hold().unwrap();
    let other = shared.clone();
    let second = std::thread::spawn(move || {
        let _turn = next_turn();
        other.hold().map(|_| ())
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(!second.is_finished());
    drop(held);
    drop(turn);
    assert_eq!(second.join().unwrap(), Ok(()));
}

#[test]
fn a_mod_that_did_not_start_says_why() {
    let mut pc = Pc::new("failed");
    pc.shop.cfg.install_dir = pc.dir.join("install");
    let logs = pc.shop.cfg.logs_dir();
    assert!(logs.starts_with(&pc.dir));
    pc.list(&[pc.offer("one", "mod", "1", &[("One.asi", b"1"), ("data/two.dll", b"2")]), pc.offer("two", "mod", "1", &[("two.asi", b"1")])]);
    pc.add("one");
    pc.add("two");
    put(&pc.shop.mods.join("By Hand.dll"), b"3");
    let log = |at: u64, text: &str| put(&logs.join(format!("game-{at}.log")), text.as_bytes());
    let failed = |pc: &Pc| {
        let view = pc.shop.view(&pc.state(), false, None);
        (view.items.iter().find(|i| i.id == "one").unwrap().failed, view.items.iter().find(|i| i.id == "two").unwrap().failed, view.failed.into_iter().map(|f| (f.name, f.text)).collect::<Vec<_>>())
    };
    assert_eq!(failed(&pc), (None, None, Vec::new()));
    let line = "Mod One did not load (Windows error 126): running without it.\nMod two loaded (x).\nMod By Hand did not load (Windows error 193): running without it.\n";
    log(4_000_000_000, line);
    assert_eq!(failed(&pc), (Some(why_not(126)), None, vec![("By Hand.dll".into(), why_not(193))]));
    log(4_000_000_001, "Mod One loaded (x).\n");
    assert_eq!(failed(&pc), (None, None, Vec::new()), "only the newest start counts");
    std::fs::remove_dir_all(&logs).unwrap();
    log(1, line);
    assert_eq!(failed(&pc).0, None, "a mod added after that start is not blamed");
}

#[test]
fn all_mods_off_changes_no_file() {
    let pc = Pc::new("all-off");
    pc.list(&[pc.offer("one", "mod", "1", &[("one.asi", b"1")])]);
    pc.add("one");
    let mut state = pc.state();
    let before = (state.placed.clone(), state.items["one"].on);
    state.all_off = true;
    state.save(&pc.shop.root).unwrap();
    pc.start();
    let state = pc.state();
    assert!(state.all_off && pc.shop.view(&state, false, None).all_off);
    assert_eq!((state.placed.clone(), state.items["one"].on, pc.placed("one.asi")), (before.0, before.1, "1".into()));
}
