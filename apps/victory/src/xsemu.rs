use std::ffi::OsString;
use std::path::PathBuf;

pub fn game_dir(args: Vec<OsString>, game_exe: &str) -> Result<Option<PathBuf>, String> {
    // The original v2.4.1 desktop shortcut requests native --play behavior.
    if args.is_empty() || args.as_slice() == [OsString::from("--play")] {
        return Ok(None);
    }
    if args.first().is_none_or(|a| a != "run") || args.len() < 2 {
        return Err("Expected: run <game.exe> --execute --console <series-s|series-x>".into());
    }
    let mut execute = false;
    let mut console = false;
    let mut index = 2;
    while index < args.len() {
        match args[index].to_str() {
            Some("--execute") if !execute => execute = true,
            Some("--console") if !console => {
                index += 1;
                if !matches!(
                    args.get(index).and_then(|v| v.to_str()),
                    Some("series-s" | "series-x")
                ) {
                    return Err("XSEmu supplied an invalid console model.".into());
                }
                // Accept XSEmu's argument while preserving Leila's automatic
                // hardware selection and the user's launcher settings.
                console = true;
            }
            _ => return Err("Unsupported XSEmu runner argument.".into()),
        }
        index += 1;
    }
    if !execute {
        return Err("XSEmu's run command must include --execute.".into());
    }
    let exe = PathBuf::from(&args[1]);
    if !exe.is_file()
        || !exe
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(game_exe))
    {
        return Err(format!("Select the original {game_exe} in XSEmu."));
    }
    // Keep ordinary Windows drive paths ordinary. The engine joins some
    // title paths with forward slashes; a needless \\?\ prefix disables
    // Windows' slash normalization and makes existing assets unreadable.
    let exe = dunce::canonicalize(&exe)
        .map_err(|e| format!("Could not open the game path: {e}"))?;
    exe.parent()
        .map(|p| Some(p.to_path_buf()))
        .ok_or_else(|| "The game folder could not be determined.".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_desktop_shortcut_is_forwarded_to_leila() {
        assert_eq!(super::game_dir(vec!["--play".into()], "game.exe").unwrap(), None);
        assert_eq!(super::game_dir(Vec::new(), "game.exe").unwrap(), None);
        for argument in ["--PLAY", "--play=1"] {
            assert!(super::game_dir(vec![argument.into()], "game.exe").is_err());
        }
    }

    #[test]
    fn selected_folder_allows_forward_slashes_in_title_asset_paths() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "Leila game path é {} {unique}", std::process::id()
        ));
        let asset = folder.join("data/ttdb/graphics/ttdb_graphics.ttpf");
        std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
        std::fs::write(&asset, b"path test fixture").unwrap();
        let exe = folder.join("game_scarlett_master.exe");
        std::fs::write(&exe, b"path test fixture").unwrap();
        // On Windows this supplies the same extended path the old adapter
        // produced, even when the selected folder is a short local path.
        let supplied = std::fs::canonicalize(&exe).unwrap();
        let selected = super::game_dir(
            vec!["run".into(), supplied.into_os_string(), "--execute".into()],
            "game_scarlett_master.exe",
        ).unwrap().unwrap();
        // The engine's short-path file wrapper appends the title's spelling
        // directly. Exercise that spelling rather than Path::join cleanup.
        let forwarded = format!("{}/data/ttdb/graphics/ttdb_graphics.ttpf", selected.display());
        let opened = std::fs::read(&forwarded);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(opened.unwrap(), b"path test fixture");
    }
}
