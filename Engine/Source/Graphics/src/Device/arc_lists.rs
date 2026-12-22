use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

fn enabled_from(value: Option<&str>) -> bool {
    matches!(
        value.map(str::trim).unwrap_or_default().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_from(std::env::var("LEILA_ARC_LISTS").ok().as_deref());
        if on {
            tracing::warn!(
                units = 256,
                mesh = mesh_units(),
                "LEILA_ARC_LISTS: title lists are cut into host lists (4 units a draw, mesh a mesh dispatch, 1 a title call), \
                 every host list records into a command allocator of its own, and host command lists are kept (Intel Arc \
                 device-loss guards; off by default)"
            );
        }
        on
    })
}

pub(crate) fn units() -> u64 {
    if enabled() { 256 } else { 0 }
}

pub(crate) fn mesh_units() -> u64 {
    16
}

pub(crate) const WORK: u64 = 4;

pub(crate) fn allocator_per_list() -> bool {
    enabled()
}

pub(crate) fn keeps_command_memory() -> bool {
    enabled()
}

static KEPT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dropping(list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList) {
    if !keeps_command_memory() {
        return;
    }
    std::mem::forget(list.clone());
    let n = KEPT.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(n, "LEILA_ARC_LISTS: host lists dropped with their D3D12 list kept alive");
    }
}

pub(crate) static CUTS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::enabled_from;

    #[test]
    fn the_arc_lists_switch_is_off_unless_asked() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("banana")] {
            assert!(!enabled_from(off), "{off:?}");
        }
        for on in [Some("1"), Some(" on "), Some("TRUE"), Some("Yes")] {
            assert!(enabled_from(on), "{on:?}");
        }
    }
}
