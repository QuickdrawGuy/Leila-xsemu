use std::{fs, path::Path, process::Command};

fn leila(tmp: &Path, local: &Path) -> Command {
    let input = tmp.join("empty");
    fs::create_dir_all(&input).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_leila"));
    c.current_dir(tmp)
        .args(["translate", "--warm", "all"])
        .arg(input)
        .env("LOCALAPPDATA", local)
        .env_remove("LEILA_HOME")
        .env_remove("LEILA_HOME_PICKED")
        .env_remove("LEILA_CACHE_DIR_PICKED")
        .env_remove("LEILA_CONFIG")
        .env_remove("LEILA_CACHE_DIR")
        .env_remove("LEILA_DATA_DIR")
        .env_remove("LEILA_LOG_FILE");
    c
}

fn old_home(local: &Path) -> std::path::PathBuf {
    let old = local.join("leila-engine");
    fs::create_dir_all(old.join("data/saves")).unwrap();
    fs::create_dir_all(old.join("cache/shaders")).unwrap();
    fs::write(old.join("leila-settings.txt"), "LEILA_MENU_DLSS=quality\r\n").unwrap();
    fs::write(old.join("data/saves/slot1"), "save").unwrap();
    fs::write(old.join("cache/shaders/made.bin"), "shader").unwrap();
    old
}

#[test]
fn a_picked_home_gets_the_files_and_the_cache_once() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let old = old_home(&local);
    let new = tmp.path().join("D").join("leila-engine");
    fs::write(
        old.join("folders.txt"),
        format!(
            "LEILA_HOME={}\r\nLEILA_CACHE_DIR=\r\nMOVE_HOME_FROM={}\r\nMOVE_CACHE_FROM={}\r\n",
            new.display(),
            old.display(),
            old.join("cache").display()
        ),
    )
    .unwrap();

    let output = leila(tmp.path(), &local).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(new.join("data/saves/slot1")).unwrap(), "save");
    assert!(new.join("leila-settings.txt").is_file());
    assert_eq!(fs::read_to_string(new.join("cache/shaders/made.bin")).unwrap(), "shader");
    assert!(!old.join("cache").exists(), "the cache is moved");
    assert!(old.join("data/saves/slot1").is_file(), "the saves are copied, the old ones kept");
    let file = fs::read_to_string(old.join("folders.txt")).unwrap();
    assert!(!file.contains("MOVE_"), "{file}");
    assert!(file.contains(&format!("LEILA_HOME={}", new.display())), "{file}");

    let output = leila(tmp.path(), &local).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Shader cache:"));
}

#[test]
fn a_folder_set_in_windows_wins_and_nothing_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let old = old_home(&local);
    let picked = tmp.path().join("picked-cache");
    let windows = tmp.path().join("windows-home");
    fs::write(
        old.join("folders.txt"),
        format!("LEILA_CACHE_DIR={}\r\nMOVE_CACHE_FROM={}\r\n", picked.display(), old.join("cache").display()),
    )
    .unwrap();

    let output = leila(tmp.path(), &local).env("LEILA_HOME", &windows).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(picked.join("shaders/made.bin")).unwrap(), "shader");
    assert!(!windows.join("data").exists(), "nothing is copied into a home set in Windows");
}

#[test]
fn a_cache_in_a_home_set_in_windows_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let old = old_home(&local);
    let windows = tmp.path().join("windows-home");
    let new = tmp.path().join("D").join("leila-engine");
    fs::write(
        old.join("folders.txt"),
        format!(
            "LEILA_HOME={}\r\nMOVE_HOME_FROM={}\r\nMOVE_CACHE_FROM={}\r\n",
            new.display(),
            old.display(),
            old.join("cache").display()
        ),
    )
    .unwrap();

    let output = leila(tmp.path(), &local).env("LEILA_HOME", &windows).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(old.join("cache/shaders/made.bin").is_file());
    assert!(!new.exists() && !windows.join("cache/shaders/made.bin").exists());
    let file = fs::read_to_string(old.join("folders.txt")).unwrap();
    assert!(file.contains("MOVE_HOME_FROM") && file.contains("MOVE_CACHE_FROM"), "the moves wait: {file}");
}

fn configure_paths(tmp: &Path, cache: &Path, data: &Path) {
    fs::create_dir_all(data.join("saves")).unwrap();
    fs::write(data.join("saves/slot1"), "save").unwrap();
    fs::write(
        tmp.join("leila.toml"),
        format!("[paths]\ncache_dir = '{}'\ndata_dir = '{}'\n", cache.display(), data.display()),
    )
    .unwrap();
}

#[test]
fn a_cache_pick_leaves_saves_in_a_configured_data_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let home = local.join("leila-engine");
    let data = home.join("cache");
    let cache = tmp.path().join("configured-cache");
    let picked = tmp.path().join("picked-cache");
    configure_paths(tmp.path(), &cache, &data);
    fs::create_dir_all(cache.join("shaders")).unwrap();
    fs::write(cache.join("shaders/made.bin"), "shader").unwrap();
    fs::write(
        home.join("folders.txt"),
        format!("LEILA_CACHE_DIR={}\nMOVE_CACHE_FROM={}\n", picked.display(), data.display()),
    )
    .unwrap();

    let output = leila(tmp.path(), &local).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(data.join("saves/slot1").is_file(), "moving the cache took the save");
    assert_eq!(fs::read_to_string(data.join("saves/slot1")).unwrap(), "save");
    assert!(!picked.join("saves/slot1").exists());
    assert_eq!(fs::read_to_string(cache.join("shaders/made.bin")).unwrap(), "shader");
}

#[test]
fn resetting_a_cache_pick_moves_shaders_back_to_the_toml_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let home = local.join("leila-engine");
    let data = home.join("cache");
    let cache = tmp.path().join("configured-cache");
    let old = tmp.path().join("previous-pick");
    configure_paths(tmp.path(), &cache, &data);
    fs::create_dir_all(old.join("shaders")).unwrap();
    fs::write(old.join("shaders/made.bin"), "shader").unwrap();
    fs::write(home.join("folders.txt"), format!("LEILA_CACHE_DIR=\nMOVE_CACHE_FROM={}\n", old.display())).unwrap();

    let output = leila(tmp.path(), &local).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(cache.join("shaders/made.bin")).unwrap(), "shader");
    assert!(!old.exists());
    assert_eq!(fs::read_to_string(data.join("saves/slot1")).unwrap(), "save");
}

#[test]
fn a_cache_pick_inside_the_save_folder_leaves_the_old_cache_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("AppData");
    let home = local.join("leila-engine");
    let data = home.join("data");
    let cache = tmp.path().join("configured-cache");
    let picked = data.join("saves/cache");
    configure_paths(tmp.path(), &cache, &data);
    fs::create_dir_all(cache.join("shaders")).unwrap();
    fs::write(cache.join("shaders/made.bin"), "shader").unwrap();
    fs::write(
        home.join("folders.txt"),
        format!("LEILA_CACHE_DIR={}\nMOVE_CACHE_FROM={}\n", picked.display(), cache.display()),
    )
    .unwrap();

    let output = leila(tmp.path(), &local).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(cache.join("shaders/made.bin")).unwrap(), "shader");
    assert!(!picked.join("shaders/made.bin").exists());
    assert_eq!(fs::read_to_string(data.join("saves/slot1")).unwrap(), "save");
}
