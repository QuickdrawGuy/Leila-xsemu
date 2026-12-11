use std::path::PathBuf;

mod prepare;
mod engine_source;

mod leila_build {
    include!("../../launcher/src-tauri/build.rs");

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
    let launcher = root.join("launcher/src-tauri");
    // Match the original launcher's resource, configuration and source paths.
    // SAFETY: the build script has not started any threads.
    unsafe { std::env::set_var("CARGO_MANIFEST_DIR", &launcher) };
    println!("cargo:rustc-env=CARGO_MANIFEST_DIR={}", launcher.display());
    std::env::set_current_dir(&launcher).expect("Leila launcher folder");
    leila_build::run();
}
