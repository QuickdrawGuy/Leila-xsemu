use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

static MAIN_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

pub fn set_main_image(base: usize) {
    MAIN_IMAGE_BASE.store(base, Ordering::Release);
}

pub fn main_image() -> Option<usize> {
    match MAIN_IMAGE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

pub(crate) fn image_size(base: usize) -> usize {
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

pub fn title_stack(id: u32) -> Vec<String> {
    let title = main_image().map_or(0..0, |base| base..base + image_size(base));
    leila_loader::stack_of(id, title)
}

static IMAGE_PATHS: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::new());

pub fn set_image_path(base: usize, path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
    paths.push((base, path));
}

pub fn forget_image(base: usize) {
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
}

pub fn image_path(base: usize) -> Option<PathBuf> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(b, _)| *b == base)
        .map(|(_, p)| p.clone())
}

pub fn image_named(file: &str) -> Option<usize> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(_, p)| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(file)))
        .map(|(b, _)| *b)
}

pub type TitleDllLoader = Box<dyn Fn(&str) -> Result<Option<usize>, String> + Send + Sync>;

static TITLE_DLL_LOADER: std::sync::OnceLock<TitleDllLoader> = std::sync::OnceLock::new();

pub fn set_title_dll_loader(loader: TitleDllLoader) {
    let _ = TITLE_DLL_LOADER.set(loader);
}

pub fn load_title_dll(file: &str) -> Result<Option<usize>, String> {
    TITLE_DLL_LOADER.get().map_or(Ok(None), |load| load(file))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    pub id: u32,
    pub store_id: String,
    pub storage: PathBuf,
    pub storage_bytes: u64,
}

impl Title {
    pub fn from_manifest(text: &str) -> Title {
        let elements = elements(text);
        let get = |path: &str| {
            elements
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, text)| text.as_str())
        };
        let id = get("Game/TitleId").and_then(|v| {
            let digits: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            let digits = digits
                .strip_prefix("0x")
                .or_else(|| digits.strip_prefix("0X"))
                .unwrap_or(&digits);
            u32::from_str_radix(digits, 16).ok()
        });
        let storage_mb = get("Game/PersistentLocalStorage/SizeMB").and_then(|v| v.parse().ok());
        Title {
            id: id.unwrap_or(0),
            store_id: get("Game/StoreId").unwrap_or_default().to_owned(),
            storage: PathBuf::new(),
            storage_bytes: storage_mb
                .unwrap_or(0_u64)
                .checked_mul(1_u64 << 20)
                .unwrap_or(u64::MAX & !((1_u64 << 20) - 1)),
        }
    }

    pub fn saves(&self) -> PathBuf {
        self.storage.with_file_name("saves")
    }

    pub fn settings_file(&self) -> PathBuf {
        self.storage.with_file_name("settings.ini")
    }
}

#[cfg(test)]
mod title_id_tests {
    use super::*;

    #[test]
    fn a_prefixed_or_spaced_title_id_is_the_id_it_names() {
        let prefixed = Title::from_manifest("<Game><TitleId>0x00001234</TitleId></Game>");
        assert_eq!(prefixed.id, 0x1234);
        assert_eq!(format!("{:08X}", prefixed.id), "00001234");

        let spaced = Title::from_manifest("<Game><TitleId>0x0000 1234</TitleId></Game>");
        assert_eq!(spaced.id, 0x1234);

        let upper = Title::from_manifest("<Game><TitleId>0X00001234</TitleId></Game>");
        assert_eq!(upper.id, 0x1234);

        let plain = Title::from_manifest("<Game><TitleId>00001234</TitleId></Game>");
        assert_eq!(plain.id, 0x1234);

        let junk = Title::from_manifest("<Game><TitleId>not hex</TitleId></Game>");
        assert_eq!(junk.id, 0);
    }
}

fn elements(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->").map(|e| e + 3)
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>").map(|e| e + 3)
        } else {
            rest.find('>').map(|e| e + 1)
        };
        let Some(end) = end else { break };
        let tag = &rest[1..end - 1];
        rest = &rest[end..];
        if tag.starts_with(['!', '?']) {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if let Some(at) = path.iter().rposition(|n| *n == name.trim()) {
                path.truncate(at);
            }
            continue;
        }
        let closed = tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        path.push(name);
        let body = rest[..rest.find('<').unwrap_or(rest.len())].trim();
        let body = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&amp;", "&")]
            .iter()
            .fold(body.to_owned(), |b, (entity, c)| b.replace(entity, c));
        out.push((path.join("/"), body));
        if closed {
            path.pop();
        }
    }
    out
}

static TITLE: Mutex<Option<Title>> = Mutex::new(None);

pub fn set_title(title: Title) {
    *TITLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(title);
}

pub fn title() -> Title {
    TITLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

pub fn use_console_timers() {
    use windows_sys::Win32::Media::timeBeginPeriod;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    let speed = if leila_core::switch::on("LEILA_ECOQOS") { 0 } else { PROCESS_POWER_THROTTLING_EXECUTION_SPEED };
    let set = |mask: u32| {
        let keep = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: 0,
        };
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const keep).cast(),
                size_of_val(&keep) as u32,
            ) != 0
        }
    };
    let timers = PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    if !set(timers | speed) {
        set(timers);
        if speed != 0 {
            set(speed);
        }
    }
    tracing::info!(full_speed = speed != 0, "process: Windows power throttling opted out (LEILA_ECOQOS)");
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_manifest_storage_mb_sane_values_unchanged() {
        let manifest = "<Game><PersistentLocalStorage><SizeMB>2048</SizeMB></PersistentLocalStorage></Game>";
        let title = Title::from_manifest(manifest);
        assert_eq!(title.storage_bytes, 2048 * (1_u64 << 20));

        let empty = "<Game></Game>";
        assert_eq!(Title::from_manifest(empty).storage_bytes, 0);
    }

    #[test]
    fn from_manifest_storage_mb_overflow_saturates() {
        const MAX_ALIGNED: u64 = 18_446_744_073_708_503_040;

        let at_limit =
            "<Game><PersistentLocalStorage><SizeMB>17592186044415</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(Title::from_manifest(at_limit).storage_bytes, MAX_ALIGNED);

        let first_overflow =
            "<Game><PersistentLocalStorage><SizeMB>17592186044416</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(
            Title::from_manifest(first_overflow).storage_bytes,
            MAX_ALIGNED
        );

        let above_overflow =
            "<Game><PersistentLocalStorage><SizeMB>17592186044417</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(
            Title::from_manifest(above_overflow).storage_bytes,
            MAX_ALIGNED
        );

        let max_u64 =
            "<Game><PersistentLocalStorage><SizeMB>18446744073709551615</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(Title::from_manifest(max_u64).storage_bytes, MAX_ALIGNED);
    }
}
