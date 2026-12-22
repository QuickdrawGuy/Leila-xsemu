use std::sync::LazyLock;

use crate::modules;

#[derive(Debug, Clone, Copy)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

#[derive(Debug)]
pub struct HleModule {
    pub name: &'static str,
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

impl HleModule {
    pub fn serves(&self, dll: &str) -> bool {
        fn matches(name: &[u8], pattern: &[u8]) -> bool {
            name.len() >= pattern.len()
                && name[..pattern.len()]
                    .iter()
                    .zip(pattern)
                    .all(|(&byte, &want)| byte.to_ascii_lowercase() == want)
        }
        let name = dll.as_bytes();
        self.dlls.iter().any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => matches(name, prefix.as_bytes()),
            None => name.len() == pattern.len() && matches(name, pattern.as_bytes()),
        })
    }
}

#[macro_export]
macro_rules! hle_export {
    ($f:ident) => {
        $crate::HleExport {
            name: stringify!($f),
            address: $f as *const () as usize,
        }
    };
}

static REGISTRY: LazyLock<Vec<HleModule>> = LazyLock::new(modules::all);

pub fn registry() -> &'static [HleModule] {
    &REGISTRY
}

pub(crate) fn lookup(dll: &str, name: &str) -> Option<usize> {
    registry()
        .iter()
        .filter(|m| m.serves(dll))
        .flat_map(|m| m.exports.iter())
        .find(|e| e.name == name)
        .map(|e| e.address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_matches_names_and_prefixes_case_insensitively() {
        let module = HleModule {
            name: "test",
            dlls: &["kernel32.dll", "api-ms-win-core-memory-*"],
            exports: Vec::new(),
        };
        assert!(module.serves("kernel32.dll"));
        assert!(module.serves("KERNEL32.DLL"));
        assert!(!module.serves("kernel32.dllx"));
        assert!(!module.serves("kernel32"));
        assert!(module.serves("API-MS-WIN-CORE-MEMORY-L1-1-0.DLL"));
        assert!(module.serves("api-ms-win-core-memory-"));
        assert!(!module.serves("api-ms-win-core-synch-l1-2-0.dll"));
        let upper = HleModule { name: "upper", dlls: &["KERNEL32.dll"], exports: Vec::new() };
        assert!(!upper.serves("KERNEL32.dll"));
    }

    #[test]
    fn every_module_pattern_is_lowercase() {
        for module in registry() {
            for pattern in module.dlls {
                assert_eq!(*pattern, pattern.to_ascii_lowercase().as_str(), "{}: {pattern}", module.name);
            }
        }
    }
}
