#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Compile Leila's original graphical launcher, including its hardware presets.
// Its bundled engine is built separately from the unchanged engine workspace.
include!("../../../Launcher/src-tauri/src/lib.rs");

mod xsemu;

#[cfg(test)]
mod bundled_assets;

fn main() {
    own_dlls_only();
    let result =
        xsemu::game_dir(std::env::args_os().skip(1).collect(), config::GAME_EXE).and_then(|game_dir| {
            if let Some(game_dir) = game_dir {
                // Initialize hardware presets BEFORE saving the game path:
                // creating config.json first would bypass first_start().
                first_start();
                finish_start();
                let mut cfg = Config::load();
                cfg.game_dir = Some(game_dir);
                cfg.save()?;
            }
            Ok(())
        });
    if let Err(error) = result {
        eprintln!("Leila XSEmu: {error}");
        std::process::exit(2);
    }
    run();
}
