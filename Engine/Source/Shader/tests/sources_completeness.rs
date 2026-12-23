use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(root, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
        }
    }
}

fn relative(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn exempt(relative: &str) -> bool {
    relative == "emit/sites/table.rs"
        || (relative.starts_with("emit/by_hash/") && relative.ends_with(".rs"))
}

fn source_contents() -> Vec<(String, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    walk(&root, &root, &mut paths);
    let mut files: Vec<(String, Vec<u8>)> = paths
        .into_iter()
        .map(|path| relative(&path))
        .filter(|path| !exempt(path))
        .map(|path| {
            let bytes = std::fs::read(root.join(&path)).unwrap();
            (path, bytes)
        })
        .collect();
    files.sort();
    files
}

fn check(files: &[(String, Vec<u8>)], registered: &[&str]) -> Result<(), String> {
    let mut remaining: Vec<&str> = registered.to_vec();
    for (path, content) in files {
        let Some(index) = remaining.iter().position(|entry| entry.as_bytes() == content) else {
            return Err(format!("{path}: not registered in sources()"));
        };
        remaining.remove(index);
    }
    if !remaining.is_empty() {
        return Err(format!(
            "{} registered sources() entries match no file",
            remaining.len()
        ));
    }
    Ok(())
}

fn registered() -> Vec<&'static str> {
    let mut all = leila_shader::sources().to_vec();
    all.extend_from_slice(leila_shader::scoped_sources());
    all.extend_from_slice(leila_shader::aux_sources());
    all
}

#[test]
fn sources_lists_every_source_file() {
    let files = source_contents();
    let registered = registered();
    check(&files, &registered).unwrap();
    assert_eq!(files.len(), registered.len());
}

#[test]
fn sources_check_catches_an_unregistered_file() {
    let mut files = source_contents();
    files.push((
        "emit/added_later.rs".to_string(),
        b"// a source added later\n".to_vec(),
    ));
    let error =
        check(&files, &registered()).expect_err("an unregistered source file must fail");
    eprintln!("simulated unregistered file: {error}");
    assert!(error.contains("emit/added_later.rs"), "{error}");
}
