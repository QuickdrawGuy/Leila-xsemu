use std::path::{Path, PathBuf};

fn collect(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, root, out);
        } else {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push((rel, path));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=LEILA_CHANNEL");
    let channel = std::env::var("LEILA_CHANNEL").unwrap_or_else(|_| "test".into());
    let (product, title) = match channel.as_str() {
        "release" => ("Leila", "Leila"),
        "test" => ("Leila Test", "Leila Test build"),
        other => panic!("LEILA_CHANNEL must be release or test, not {other}"),
    };
    println!("cargo:rustc-env=LEILA_BUILD_CHANNEL={channel}");
    println!("cargo:rustc-env=LEILA_PRODUCT={product}");
    println!("cargo:rustc-env=LEILA_TITLE={title}");
    if channel == "test" {
        let mut config: serde_json::Value = std::env::var("TAURI_CONFIG").ok().and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_else(|| serde_json::json!({}));
        config["identifier"] = "dev.tshado.leila.test".into();
        config["productName"] = product.into();
        let config = config.to_string();
        std::env::set_var("TAURI_CONFIG", &config);
        println!("cargo:rustc-env=TAURI_CONFIG={config}");
    }
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("resources").join("engine");
    println!("cargo:rerun-if-changed={}", root.display());
    println!("cargo:rerun-if-changed=icons");
    println!("cargo:rerun-if-changed=tauri.conf.json");
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut code = String::from("pub const FILES: &[(&str, &[u8])] = &[\n");
    for (rel, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        code.push_str(&format!("    ({rel:?}, include_bytes!({:?})),\n", path.display().to_string()));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("engine_files.rs");
    std::fs::write(out, code).unwrap();
    tauri_build::build()
}
