use std::sync::OnceLock;

#[cfg(test)]
pub(super) const OVERLAPPED: u32 = 0x4000_0000;
pub(super) const NO_BUFFERING: u32 = 0x2000_0000;
pub(super) const RANDOM_ACCESS: u32 = 0x1000_0000;
pub(super) const SEQUENTIAL_SCAN: u32 = 0x0800_0000;

pub(super) fn buffered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FILES_BUFFERED");
        tracing::info!(
            "files: the title's opens for reading {} (LEILA_FILES_BUFFERED={})",
            if on { "go through the file cache" } else { "keep FILE_FLAG_NO_BUFFERING" },
            if on { "1" } else { "0" }
        );
        on
    })
}
fn for_reading(access: u32) -> bool {
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const FILE_READ_DATA: u32 = 0x1;
    const FILE_WRITE_DATA: u32 = 0x2;
    const FILE_APPEND_DATA: u32 = 0x4;
    let reads = access & (GENERIC_READ | FILE_READ_DATA) != 0;
    let writes = access
        & (GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED | FILE_WRITE_DATA | FILE_APPEND_DATA)
        != 0;
    reads && !writes
}

pub(super) fn flags_for(access: u32, flags: u32, buffered: bool) -> u32 {
    if !buffered || !for_reading(access) {
        return flags;
    }
    let flags = flags & !NO_BUFFERING;
    if flags & RANDOM_ACCESS != 0 {
        flags
    } else {
        flags | SEQUENTIAL_SCAN
    }
}

pub(super) fn note(access: u32, flags: u32, given: u32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if flags & NO_BUFFERING == 0 || !for_reading(access) {
        return;
    }
    ONCE.call_once(|| {
        tracing::info!(
            access = format_args!("{access:#x}"),
            flags = format_args!("{flags:#x}"),
            given = format_args!("{given:#x}"),
            "files: the title opens files for reading with FILE_FLAG_NO_BUFFERING (the first; \
             LEILA_FILES_BUFFERED gives them the file cache, now {})",
            if given & NO_BUFFERING == 0 {
                "on"
            } else {
                "off"
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const WRITE_THROUGH: u32 = 0x8000_0000;

    #[test]
    fn only_reads_lose_no_buffering_and_only_with_the_switch() {
        let title = NO_BUFFERING | OVERLAPPED | FILE_ATTRIBUTE_NORMAL;
        for access in [
            GENERIC_READ,
            GENERIC_WRITE,
            GENERIC_READ | GENERIC_WRITE,
            0x1,
            0,
        ] {
            assert_eq!(flags_for(access, title, false), title);
        }
        assert_eq!(
            flags_for(GENERIC_READ, title, true),
            OVERLAPPED | FILE_ATTRIBUTE_NORMAL | SEQUENTIAL_SCAN
        );
        assert_eq!(
            flags_for(0x1, NO_BUFFERING, true),
            SEQUENTIAL_SCAN,
            "FILE_READ_DATA reads"
        );
        assert_eq!(flags_for(GENERIC_READ, 0, true), SEQUENTIAL_SCAN);
        assert_eq!(
            flags_for(GENERIC_READ, NO_BUFFERING | RANDOM_ACCESS, true),
            RANDOM_ACCESS
        );
        for access in [
            GENERIC_WRITE,
            GENERIC_READ | GENERIC_WRITE,
            GENERIC_READ | 0x4,
            0x1000_0000,
            0x0200_0000,
            0,
        ] {
            assert_eq!(flags_for(access, title, true), title, "{access:#x}");
        }
        let write = NO_BUFFERING | WRITE_THROUGH;
        assert_eq!(flags_for(GENERIC_READ | GENERIC_WRITE, write, true), write);
    }
}
