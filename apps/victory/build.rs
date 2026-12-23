use std::path::PathBuf;

mod prepare;
mod release_assets;

mod leila_build {
    include!("../../Launcher/src-tauri/build.rs");

    pub fn run() {
        main();
    }
}

fn main() {
    // std::fs::canonicalize adds a \\?\ prefix on Windows. Passing that prefix
    // to Cargo's target directory makes MSVC reject generated native sources.
    let root = dunce::canonicalize(
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../.."),
    )
    .expect("Leila source folder");
    prepare::run(&root).expect("could not prepare Leila's original launcher and engine");
    let launcher = root.join("Launcher/src-tauri");
    // Match the original launcher's resource, configuration and source paths.
    // SAFETY: the build script has not started any threads.
    unsafe { std::env::set_var("CARGO_MANIFEST_DIR", &launcher) };
    println!("cargo:rustc-env=CARGO_MANIFEST_DIR={}", launcher.display());
    std::env::set_current_dir(&launcher).expect("Leila launcher folder");
    // Match the release channel selected by upstream build.ps1.
    if std::env::var_os("LEILA_CHANNEL").is_none() {
        unsafe { std::env::set_var("LEILA_CHANNEL", "release") };
    }
    leila_build::run();
}
