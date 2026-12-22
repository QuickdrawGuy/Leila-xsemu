use std::path::{Path, PathBuf};

pub(crate) fn source_files(sources: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(sources).map_err(|e| {
        format!(
            "{}: cannot read replacement shader sources: {e}",
            sources.display()
        )
    })?;
    collect_paths(sources, entries.map(|entry| entry.map(|e| e.path())))
}

pub(crate) fn collect_paths(
    sources: &Path,
    entries: impl Iterator<Item = std::io::Result<PathBuf>>,
) -> Result<Vec<PathBuf>, String> {
    entries.collect::<std::io::Result<Vec<_>>>().map_err(|e| {
        format!(
            "{}: cannot enumerate replacement shader sources: {e}",
            sources.display()
        )
    })
}

pub(crate) fn mentions(
    source: &str,
    dir: &Path,
    needle: &str,
    read: &mut dyn FnMut(&Path) -> Option<String>,
) -> bool {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<(String, PathBuf)> = vec![(source.to_owned(), dir.to_owned())];
    while let Some((text, at)) = pending.pop() {
        if text.contains(needle) {
            return true;
        }
        for line in text.lines() {
            let Some(rest) = line.trim_start().strip_prefix("#include") else {
                continue;
            };
            let Some(name) = rest.trim().strip_prefix('"').and_then(|r| r.split('"').next()) else {
                continue;
            };
            let path = at.join(name);
            if seen.contains(&path) {
                continue;
            }
            seen.push(path.clone());
            if let Some(included) = read(&path) {
                let parent = path.parent().map_or_else(|| at.clone(), Path::to_path_buf);
                pending.push((included, parent));
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_finds_the_define_in_the_source_and_through_includes() {
        let dir = Path::new("Shaders/replace");
        let mut read = |path: &Path| {
            let name = path.file_name()?.to_str()?;
            match name {
                "a.hlsli" => Some("#include \"b.hlsli\"\n".to_owned()),
                "b.hlsli" => Some("#define LARP_RT_COUNTS 1\n".to_owned()),
                "self.hlsli" => Some("#include \"self.hlsli\"\n".to_owned()),
                _ => None,
            }
        };
        assert!(mentions("#define LARP_RT_COUNTS", dir, "LARP_RT_COUNTS", &mut read));
        assert!(mentions("#include \"a.hlsli\"\n", dir, "LARP_RT_COUNTS", &mut read));
        assert!(!mentions("#include \"self.hlsli\"\n", dir, "LARP_RT_COUNTS", &mut read));
        assert!(!mentions("#include <b.hlsli>\n", dir, "LARP_RT_COUNTS", &mut read));
    }
}
