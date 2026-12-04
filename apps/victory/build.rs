use std::path::PathBuf;

mod leila_build {
    include!("../../engine/apps/leila/build.rs");

    pub fn run() {
        main();
    }
}

fn main() {
    let app = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets the manifest directory"))
        .join("../../engine/apps/leila");
    // SAFETY: this build script has not started threads. Preserve the original
    // build script\'s icon path and the entry point\'s compile-time source root.
    unsafe { std::env::set_var("CARGO_MANIFEST_DIR", &app) };
    println!("cargo:rustc-env=CARGO_MANIFEST_DIR={}", app.display());
    leila_build::run();
}
