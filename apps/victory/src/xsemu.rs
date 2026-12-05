use std::ffi::OsString;
use std::path::PathBuf;

pub fn game_dir(args: Vec<OsString>, game_exe: &str) -> Result<Option<PathBuf>, String> {
    if args.is_empty() {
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
    let exe = exe
        .canonicalize()
        .map_err(|e| format!("Could not open the game path: {e}"))?;
    exe.parent()
        .map(|p| Some(p.to_path_buf()))
        .ok_or_else(|| "The game folder could not be determined.".into())
}
