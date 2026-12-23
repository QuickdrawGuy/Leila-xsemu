use std::path::{Component, Path, PathBuf};

pub const ROOT_MARKER: &str = ".leila-root";

fn compiled_workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the leila source tree \
         ({root}). Keep game files, caches and outputs outside the repository"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

pub fn ensure_outside_repo(path: &Path) -> Result<(), PolicyError> {
    let resolved = resolve(path)?;

    if let Ok(root) = std::fs::canonicalize(compiled_workspace_root())
        && root.join(ROOT_MARKER).is_file()
        && resolved.starts_with(&root)
    {
        return Err(PolicyError::InsideRepo {
            path: path.to_path_buf(),
            root,
        });
    }

    for ancestor in resolved.ancestors() {
        if ancestor.join(ROOT_MARKER).is_file() {
            return Err(PolicyError::InsideRepo {
                path: path.to_path_buf(),
                root: ancestor.to_path_buf(),
            });
        }
    }
    Ok(())
}

fn resolve(path: &Path) -> Result<PathBuf, PolicyError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .join(path)
    };

    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => {
                let mut out = canon;
                for component in rest.iter().rev() {
                    out.push(component);
                }
                return Ok(normalize(&out));
            }
            Err(source) => {
                let mut components = existing.components();
                match components.next_back() {
                    Some(c @ (Component::Normal(_) | Component::ParentDir | Component::CurDir)) => {
                        rest.push(c.as_os_str().to_os_string());
                        existing = components.as_path();
                    }
                    _ => {
                        return Err(PolicyError::Io {
                            path: path.to_path_buf(),
                            source,
                        });
                    }
                }
            }
        }
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_parent_dir_in_nonexistent_outside_path() {
        let path = std::env::temp_dir()
            .join("leila-policy-nonexistent-a")
            .join("leila-policy-nonexistent-b")
            .join("..")
            .join("cache");
        assert!(
            ensure_outside_repo(&path).is_ok(),
            "expected non-existing outside path with `..` to be allowed: {path:?}"
        );
    }

    #[test]
    fn rejects_parent_dir_resolving_inside_repo() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("leila-policy-nonexistent-a")
            .join("leila-policy-nonexistent-b")
            .join("..")
            .join("inside");
        assert!(
            matches!(ensure_outside_repo(&path), Err(PolicyError::InsideRepo { .. })),
            "expected non-existing path resolving inside repo to return InsideRepo: {path:?}"
        );
    }
}
