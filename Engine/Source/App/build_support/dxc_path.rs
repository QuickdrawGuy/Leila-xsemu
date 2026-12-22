use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

pub(crate) const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

pub(crate) fn is_bare(name: &OsStr) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
}

pub(crate) fn on_path<'a>(
    name: &OsStr,
    path: &OsStr,
    pathext: Option<&'a str>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let mut names: Vec<OsString> = Vec::new();
    if pathext.is_none() || Path::new(name).extension().is_some() {
        names.push(name.to_owned());
    }
    if let Some(pathext) = pathext {
        let listed = |list: &'a str| list.split(';').map(str::trim).filter(|e| !e.is_empty());
        let mut extensions: Vec<&str> = listed(pathext).collect();
        if extensions.is_empty() {
            extensions = listed(DEFAULT_PATHEXT).collect();
        }
        for extension in extensions {
            let mut with = name.to_owned();
            with.push(extension);
            names.push(with);
        }
    }
    std::env::split_paths(path)
        .filter(|folder| !folder.as_os_str().is_empty())
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|candidate| is_file(candidate))
}
