use sha2::{Digest, Sha256};
use std::io::Write;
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

fn xess(manifest: &Path, out: &Path, must: bool) {
    let list = manifest.join("xess.json");
    let dir = manifest.join("resources").join("xess");
    println!("cargo:rerun-if-changed={}", list.display());
    println!("cargo:rerun-if-changed={}", dir.display());
    let list: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    let mut code = String::from("pub const FILES: &[(&str, u64, &str)] = &[\n");
    for f in &list {
        code.push_str(&format!("    ({:?}, {}, {:?}),\n", f["name"].as_str().unwrap(), f["size"].as_u64().unwrap(), f["sha256"].as_str().unwrap()));
    }
    code.push_str("];\n");
    let names: Vec<&str> = list.iter().map(|f| f["name"].as_str().unwrap()).collect();
    let there = names.iter().filter(|n| dir.join(n).is_file()).count();
    if there < names.len() {
        if there > 0 || must {
            panic!("the Intel XeSS files are missing in {}, run: npm run xess -- <bin folder of Intel's XeSS SDK>", dir.display());
        }
        println!("cargo:warning=built without the Intel XeSS files, they are downloaded when needed");
        code.push_str("pub const PACK: Option<&[u8]> = None;\n");
    } else {
        let pack = out.join("xess.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&pack).unwrap());
        for f in &list {
            let name = f["name"].as_str().unwrap();
            let path = dir.join(name);
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(&path).unwrap();
            let sha256 = format!("{:x}", Sha256::digest(&bytes));
            assert_eq!(Some(sha256.as_str()), f["sha256"].as_str(), "{name} is not Intel's own file");
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap();
        code.push_str(&format!("pub const PACK: Option<&[u8]> = Some(include_bytes!({:?}));\n", pack.display().to_string()));
    }
    std::fs::write(out.join("xess_files.rs"), code).unwrap();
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
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("resources").join("engine");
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
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("engine_files.rs"), code).unwrap();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    xess(&manifest, &out, channel == "release" && files.iter().any(|(rel, _)| rel == "leila.exe"));
    tauri_build::build()
}
