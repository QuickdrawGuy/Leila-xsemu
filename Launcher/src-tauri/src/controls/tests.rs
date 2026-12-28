use super::{
    ini::{files, Edit},
    *,
};
use std::fs;

struct Install(Config);

impl Install {
    fn new(name: &str) -> Self {
        let install_dir = std::env::temp_dir().join(format!("leila-controls-{name}-{}", std::process::id()));
        fs::create_dir_all(engine::dir(&install_dir)).unwrap();
        fs::create_dir_all(install_dir.join("data").join("7952987A")).unwrap();
        Self(Config {
            install_dir,
            ..Config::default()
        })
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0.install_dir).unwrap();
    }
}

fn key(id: &str, value: Option<&str>) -> Option<Edit> {
    Some(Edit::Keyboard {
        id: id.into(),
        value: value.map(String::from),
    })
}

fn pad(usb: Option<&str>, id: &str, value: Option<&str>) -> Option<Edit> {
    Some(Edit::Controller {
        family: "playstation".into(),
        device: usb.map(String::from),
        raw: false,
        bindings: [(id.into(), value.map(String::from))].into(),
    })
}

#[test]
fn first_edit_preserves_classic_and_reset_omits_defaults() {
    let dir = Install::new("classic");
    let c = fallback(&dir.0);
    let initial = panel(&dir.0, None).unwrap();
    assert!(initial.warning.unwrap().contains("Press Play once"));
    assert_eq!(initial.keyboard["sprint"], "SPACE");
    let mut expected = initial.keyboard;
    expected.insert("move_up".into(), "UP, MOUSE4".into());
    files(&c, key("move_up", Some("UP, MOUSE4"))).unwrap();
    let actual = files(&c, None).unwrap().0;
    for (k, v) in expected {
        assert!(actual[&k].eq_ignore_ascii_case(&v), "{k}");
    }
    let text = fs::read_to_string(&c.controls_file).unwrap();
    assert!(!text.contains("move_down"));
    assert!(text.contains("profile = custom"));
    files(&c, key("move_up", None)).unwrap();
    assert!(fs::read_to_string(&c.controls_file).unwrap().is_empty());
    assert!(!c.controller_file.exists());
}

#[test]
fn keyboard_preserves_options_comments_and_unknown_keys_and_replaces_aliases() {
    let dir = Install::new("keyboard");
    let c = fallback(&dir.0);
    let text = "\u{feff}[Keyboard]\r\n; keep \u{2603}\r\nsensitivity = 2\r\nextra = 42\r\nmove_up = W\r\nMOVEUP = K ; old\r\nmoveup = J\r\nmoveup =\r\n";
    fs::write(
        &c.controls_file,
        text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
    )
    .unwrap();
    let bindings = files(&c, None).unwrap().0;
    assert_eq!(bindings["move_up"], "J");
    assert_eq!(bindings["sprint"], "Shift");
    files(&c, key("move_up", Some("MOUSE3"))).unwrap();
    assert_eq!(files(&c, None).unwrap().0["move_up"], "MOUSE3");
    let text = fs::read_to_string(&c.controls_file).unwrap();
    assert!(!text.to_lowercase().contains("moveup"));
    assert!(text.contains("; old\r\n"));
    assert_eq!(text.matches("move_up").count(), 1);
    files(&c, Some(Edit::Reset)).unwrap();
    let text = fs::read_to_string(&c.controls_file).unwrap();
    assert!(text.contains("; keep \u{2603}\r\nsensitivity = 2\r\nextra = 42\r\n"));
    assert!(!text.contains("move_up"));
}

#[test]
fn aiming_speed_is_kept_next_to_the_keys() {
    let dir = Install::new("aim");
    let file = launch::controls_ini(&dir.0);
    assert_eq!(aim_speed(&dir.0), None);
    set_aim_speed(&dir.0, "0.5").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "ads_sensitivity = 0.5\n");
    fs::write(&file, "[Keyboard]\r\nsensitivity = 2\r\nADS_Sensitivity = 1.50\r\nmove_up = K\r\n").unwrap();
    assert_eq!(aim_speed(&dir.0).as_deref(), Some("1.50"));
    set_aim_speed(&dir.0, "0.25").unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("sensitivity = 2\r\n") && text.contains("move_up = K\r\n"));
    assert_eq!((text.to_lowercase().matches("ads_").count(), aim_speed(&dir.0).as_deref()), (1, Some("0.25")));
    set_aim_speed(&dir.0, "1").unwrap();
    assert_eq!(aim_speed(&dir.0), None);
    for wrong in ["", "0", "3", "NaN", "fast"] {
        assert!(set_aim_speed(&dir.0, wrong).is_err(), "{wrong}");
    }
}

#[test]
fn per_device_inheritance_raw_routes_and_default_omission_round_trip() {
    let dir = Install::new("pad");
    let c = fallback(&dir.0);
    files(&c, pad(None, "a", Some("a"))).unwrap();
    assert!(!c.controller_file.exists());
    fs::write(
        &c.controller_file,
        "[Xbox]\r\na = b ; stay\r\n[PlayStation]\r\nunknown = 3\r\n[generic]\r\nly = !raw_axis.4\r\n",
    )
    .unwrap();
    let usb = Some("054c:0ce6");
    files(&c, pad(None, "a", Some("b"))).unwrap();
    files(&c, pad(usb, "a", Some("a"))).unwrap();
    let profiles = files(&c, None).unwrap().1;
    assert_eq!(profiles["device 054c:0ce6"]["a"], "a");
    assert_eq!(profiles["playstation"]["a"], "b");
    files(&c, pad(usb, "a", Some("b"))).unwrap();
    let route = "raw_button.6-, raw_hat.0.up+, ~!raw_axis.2, sdl_button.20";
    files(&c, pad(usb, "lx", Some(route))).unwrap();
    let profiles = files(&c, None).unwrap().1;
    assert_eq!(profiles["device 054c:0ce6"].len(), 1);
    assert_eq!(profiles["device 054c:0ce6"]["lx"], route);
    assert_eq!(profiles["generic"]["ly"], "!raw_axis.4");
    assert!(fs::read_to_string(&c.controller_file)
        .unwrap()
        .contains("[Xbox]\r\na = b ; stay"));
    files(&c, Some(Edit::Reset)).unwrap();
    let text = fs::read_to_string(&c.controller_file).unwrap();
    assert!(text.contains("unknown = 3") && text.contains("; stay"));
    assert!(!text.contains("raw_") && !text.contains("a ="));
}

#[test]
fn reports_duplicate_outputs_and_normalizes_virtual_keys() {
    let dir = Install::new("duplicates");
    let c = fallback(&dir.0);
    fs::write(&c.controller_file, "[xbox]\na = x\n[XBOX]\nA = y\n").unwrap();
    assert!(files(&c, None).unwrap().2.unwrap().contains("line 4"));
    fs::write(&c.controls_file, "sprint = 0x41, LMB, LEFT_CTRL\naim_key = 0x05, C\n").unwrap();
    let keyboard = files(&c, None).unwrap().0;
    assert_eq!(keyboard["sprint"], "A, MOUSE1, LCTRL");
    assert_eq!(keyboard["aim_key"], "MOUSE4");
    files(&c, Some(Edit::Reset)).unwrap();
    assert!(files(&c, None).unwrap().2.is_none());
}

#[test]
fn invalid_edits_do_not_poison_other_profiles() {
    let dir = Install::new("invalid");
    let c = fallback(&dir.0);
    for value in [
        "!b",
        "~lt",
        "raw_button.256",
        "sdl_button.26",
        "raw_hat.1.righty",
        "x\ny = a",
        "",
    ] {
        assert!(files(&c, pad(None, "a", Some(value))).is_err(), "{value}");
    }
    assert!(files(&c, pad(Some("0000:abcd"), "a", Some("x"))).is_err());
    assert!(files(&c, key("sprint", Some("a\nb=x"))).is_err());
    assert!(files(&c, key("sprint", Some("MOUSE8"))).is_err());
    assert!(!c.controller_file.exists() && !c.controls_file.exists());
}

#[test]
fn offline_edits_go_where_play_reads_them() {
    let dir = Install::new("paths");
    let cfg = &dir.0;
    let kept = cfg.data_dir().join("7952987A").join("controls.ini");
    assert_eq!(fallback(cfg).controls_file, kept);
    let engine = engine::dir(&cfg.install_dir);
    fs::create_dir_all(&engine).unwrap();
    fs::write(engine.join("controls.ini"), "").unwrap();
    assert_eq!(fallback(cfg).controls_file, kept, "an update replaces the engine folder");
    for parent in [engine::legacy_dir(&cfg.install_dir), cfg.data_dir().join("7952987A"), cfg.install_dir.clone()] {
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("controls.ini"), "").unwrap();
        let c = fallback(cfg);
        assert_eq!(c.controls_file, parent.join("controls.ini"));
        assert_eq!(c.controls_file, launch::controls_ini(cfg));
        assert_eq!(c.controller_file, parent.join("controller-remaps.ini"));
    }
}

#[test]
fn higher_priority_file_appearing_cannot_redirect_a_pending_edit() {
    let dir = Install::new("redirect");
    let original = panel(&dir.0, None).unwrap().controls_file;
    let new = dir.0.install_dir.join("controls.ini");
    fs::write(&new, "cover = MOUSE5").unwrap();
    assert!(panel(&dir.0, Some((original, Edit::Reset))).is_err());
    assert_eq!(fs::read_to_string(new).unwrap(), "cover = MOUSE5");
}

#[test]
fn check_engine_contract_when_test_executable_is_supplied() {
    let Some(exe) = std::env::var_os("LEILA_TEST_INPUT_EXE") else {
        return;
    };
    let dir = Install::new("probe");
    let cfg = &dir.0;
    fs::copy(exe, engine::exe(&cfg.install_dir)).unwrap();
    fs::write(engine::dir(&cfg.install_dir).join("channel.txt"), config::CHANNEL).unwrap();
    let snapshot = fallback(cfg);
    let live = catalog(cfg).unwrap();
    assert_eq!(live.controls_file, snapshot.controls_file);
    assert_eq!(
        serde_json::to_value(live.actions).unwrap(),
        serde_json::to_value(snapshot.actions).unwrap()
    );
    let _: Vec<Device> =
        serde_json::from_value(input(cfg, &["list-devices"], None).unwrap()["devices"].take()).unwrap();
    assert_eq!(
        input(cfg, &["capture", "--timeout-ms", "0"], None).unwrap()["input"],
        Value::Null
    );
    panel(
        cfg,
        Some((snapshot.controls_file, key("cover", Some("MOUSE4")).unwrap())),
    )
    .unwrap();
    assert_eq!(panel(cfg, None).unwrap().keyboard["cover"], "MOUSE4");
}
