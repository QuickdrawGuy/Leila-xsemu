const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

const HEARTBEAT: usize = 0x71b6338;

pub fn watchdog_heartbeat(base: usize, hash: &blake3::Hash) -> Option<usize> {
    hash.to_hex().starts_with(BUILD_1_0_2_1).then_some(base + HEARTBEAT)
}

const WATCHDOG_QUIT: usize = 0x71b6340;

const WATCHDOG_TRAP: usize = 0x23cf683;
const WATCHDOG_TRAP_BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d];

pub fn watchdog_quit_flag(base: usize, hash: &blake3::Hash) -> Option<usize> {
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        return None;
    }
    let found = unsafe {
        std::slice::from_raw_parts((base + WATCHDOG_TRAP) as *const u8, WATCHDOG_TRAP_BYTES.len())
    };
    (found == WATCHDOG_TRAP_BYTES).then_some(base + WATCHDOG_QUIT)
}
