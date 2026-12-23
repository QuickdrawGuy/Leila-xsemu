use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::descriptor::View;

const RESOLVE: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];
pub(crate) const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];

struct Tables([AtomicUsize; 2]);

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Tables {
        Tables([const { AtomicUsize::new(0) }; 2])
    }

    fn note(&self, views: [Option<View>; 2]) {
        for (table, view) in self.0.iter().zip(views) {
            if let Some(View::Shader(resource, _)) = view {
                table.store(resource, Relaxed);
            }
        }
    }

    fn holds(&self, resource: usize) -> bool {
        resource != 0 && self.0.iter().any(|t| t.load(Relaxed) == resource)
    }

    fn forget(&self, resource: usize) {
        for table in &self.0 {
            let _ = table.compare_exchange(resource, 0, Relaxed, Relaxed);
        }
    }
}

fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_HAIR_TABLES").is_ok_and(|v| match v.trim() {
            "1" | "on" | "true" | "yes" => true,
            _ => false,
        });
        if on {
            tracing::info!(
                "hair tables: copies into them read when recorded, not at the submission (LEILA_HAIR_TABLES)"
            );
        }
        on
    })
}

pub(crate) fn resolves(hash: &str) -> bool {
    RESOLVE.contains(&hash)
}

pub(crate) fn note(views: [Option<View>; 2]) {
    TABLES.note(views);
}

pub(crate) fn forget(resource: usize) {
    if resource != 0 {
        TABLES.forget(resource);
    }
}

static SAID: AtomicBool = AtomicBool::new(false);

pub(crate) fn read_at_recording(footprint: bool, resource: usize) -> bool {
    let read = read_at_recording_with(enabled(), footprint, resource);
    if read && !SAID.swap(true, Relaxed) {
        tracing::info!("hair tables: their copies read when recorded, not at the submission");
    }
    read
}

fn read_at_recording_with(on: bool, footprint: bool, resource: usize) -> bool {
    on && !footprint && is_table(resource)
}

pub(crate) fn is_table(resource: usize) -> bool {
    TABLES.holds(resource)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_textures_the_last_resolve_named_are_tables() {
        let tables = Tables::new();
        assert!(!tables.holds(0) && !tables.holds(0x10));
        tables.note([Some(View::Shader(0x10, None)), Some(View::Shader(0x20, None))]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        tables.note([None, Some(View::Constant(0x30, 256))]);
        assert!(tables.holds(0x10) && tables.holds(0x20) && !tables.holds(0x30));
        tables.note([Some(View::Shader(0x40, None)), None]);
        assert!(tables.holds(0x40) && !tables.holds(0x10));
    }

    #[test]
    fn a_released_table_is_forgotten_and_only_it() {
        let tables = Tables::new();
        tables.note([Some(View::Shader(0x10, None)), Some(View::Shader(0x20, None))]);
        tables.forget(0x10);
        assert!(!tables.holds(0x10) && tables.holds(0x20));
        tables.forget(0x30);
        assert!(tables.holds(0x20));
        tables.note([Some(View::Shader(0x10, None)), None]);
        assert!(tables.holds(0x10) && tables.holds(0x20));
    }

    #[test]
    fn only_a_copy_into_a_table_texture_is_read_at_recording_when_on() {
        TABLES.note([Some(View::Shader(0x7a10, None)), Some(View::Shader(0x7a20, None))]);
        assert!(!read_at_recording_with(false, false, 0x7a10));
        assert!(!read_at_recording_with(false, false, 0x7a20));
        assert!(read_at_recording_with(true, false, 0x7a10) && read_at_recording_with(true, false, 0x7a20));
        assert!(!read_at_recording_with(true, true, 0x7a10));
        assert!(!read_at_recording_with(true, false, 0x7a30) && !read_at_recording_with(true, false, 0));
        forget(0x7a10);
        assert!(!read_at_recording_with(true, false, 0x7a10) && read_at_recording_with(true, false, 0x7a20));
        forget(0x7a20);
    }

    #[test]
    fn a_table_copy_keeps_the_rows_it_had_when_recorded() {
        let mut rows = vec![0x11u8; 64 * 4 * 150];
        let mut upload = vec![0u8; rows.len()];
        crate::host::fill_at_recording(upload.as_mut_ptr(), rows.as_ptr(), rows.len());
        rows.fill(0x22);
        assert!(upload.iter().all(|&b| b == 0x11), "the copy took the next frame's rows");
    }

    #[test]
    fn the_resolve_is_told_by_its_whole_hash() {
        assert!(resolves("1c8165626a581de4") && resolves("54bcc8478432ba15"));
        assert!(!resolves("1c81") && !resolves(""));
    }
}
