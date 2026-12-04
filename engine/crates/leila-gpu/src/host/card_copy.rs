use super::*;
use std::sync::atomic::AtomicU64;

pub(crate) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var("LEILA_TABLE_COPY").ok().as_deref()))
}

fn parse_mode(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

pub(crate) fn on() -> bool {
    mode() > 0
}

fn eligible(mode: u8, in_place: bool, over_bus: impl FnOnce() -> bool) -> bool {
    match mode {
        1 => in_place,
        2 => in_place || over_bus(),
        _ => false,
    }
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn most_bytes() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("LEILA_TABLE_COPY_MAX", 4 << 10))
}

fn most_copies() -> usize {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("LEILA_TABLE_COPY_N", 4096)) as usize
}

fn ring_bytes() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| number("LEILA_TABLE_COPY_RING", 1 << 20).max(256))
}

pub(crate) fn shader(hash: &str) -> bool {
    static PICKS: OnceLock<Vec<String>> = OnceLock::new();
    on() && picks(
        PICKS.get_or_init(|| {
            std::env::var("LEILA_TABLE_COPY_SHADERS")
                .unwrap_or_else(|_| "ea1100d0,fef8be53".into())
                .split(',')
                .map(|p| p.trim().to_ascii_lowercase())
                .filter(|p| !p.is_empty())
                .collect()
        }),
        hash,
    )
}

fn picks(picks: &[String], hash: &str) -> bool {
    picks.iter().any(|p| p == "all" || hash.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Take {
    Copy(u64),
    Seen(u64),
    Written,
    Big,
    Full,
}

pub(crate) fn take(len: u64, align: u64, written: bool, seen: Option<u64>, copies: usize, used: u64, [most, n, ring]: [u64; 3]) -> Take {
    if len == 0 || len > most || align == 0 {
        return Take::Big;
    }
    if written {
        return Take::Written;
    }
    let align = 256 / gcd(256, align) * align;
    if let Some(at) = seen.filter(|at| at % align == 0) {
        return Take::Seen(at);
    }
    let at = used.next_multiple_of(align);
    if copies as u64 >= n || at + len > ring {
        return Take::Full;
    }
    Take::Copy(at)
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let t: Vec<f64> = STATS.iter().map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "small placed buffers of tables copied to the card ahead of their lists, per frame (LEILA_TABLE_COPY): {:.1} copies, \
         {:.1} KB; {:.1} viewed again from a copy; read in place: {:.1} written in the list, {:.1} over {} bytes, {:.1} past \
         the ring or the count",
        t[0],
        t[1] / 1024.0,
        t[2],
        t[3],
        t[4],
        most_bytes(),
        t[5],
    );
}

pub(super) type CardCopy = (ID3D12Resource, u64, u64, u64);

impl HostList {
    pub(crate) fn card_copy(&self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, len: u64, align: u64) -> Option<(ID3D12Resource, u64)> {
        if !eligible(mode(), shadow.in_place(), || shadow.read_over_bus()) {
            return None;
        }
        if len == 0 || len > most_bytes() {
            STATS[4].fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if self.deferred().card_ring.is_none() {
            let ring = host()?.uav_buffer(ring_bytes())?;
            name(&ring, || "small placed buffers of tables, on the card".into());
            self.deferred().card_ring.get_or_insert(ring);
        }
        let mut deferred = self.deferred();
        let end = address + len;
        let written = deferred.card_written.touches(address, len)
            || deferred.placed_written.iter().any(|(dst, to, _)| (*dst as u64) < end && address < *to as u64);
        let seen = deferred.card_seen.get(&(address, len)).copied();
        let at = match take(len, align, written, seen, deferred.card_copies.len(), deferred.card_used, [most_bytes(), most_copies() as u64, ring_bytes()]) {
            Take::Copy(at) => {
                deferred.card_used = at + len;
                deferred.card_copies.push((shadow.buffer.clone(), shadow.offset(address), at, len));
                if !shadow.in_place() {
                    deferred.card_copied.push(std::sync::Arc::clone(shadow));
                }
                deferred.card_seen.insert((address, len), at);
                STATS[0].fetch_add(1, Ordering::Relaxed);
                STATS[1].fetch_add(len, Ordering::Relaxed);
                at
            }
            Take::Seen(at) => {
                STATS[2].fetch_add(1, Ordering::Relaxed);
                at
            }
            Take::Written => {
                STATS[3].fetch_add(1, Ordering::Relaxed);
                return None;
            }
            Take::Big => {
                STATS[4].fetch_add(1, Ordering::Relaxed);
                return None;
            }
            Take::Full => {
                STATS[5].fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        Some((deferred.card_ring.clone()?, at))
    }

    pub(super) fn card_plan(&self) -> Option<(ID3D12Resource, Vec<CardCopy>)> {
        if !on() {
            return None;
        }
        let deferred = self.deferred();
        deferred.card_ring.clone().filter(|_| !deferred.card_copies.is_empty()).map(|ring| (ring, deferred.card_copies.clone()))
    }

    pub(super) fn card_copied_written(&self) -> bool {
        on() && self.deferred().card_copied.iter().any(|s| s.card_written())
    }

    pub(super) fn card_written_any(&self) -> bool {
        on() && self.deferred().card_written_any
    }
}

pub(super) fn wrote(deferred: &mut Deferred, address: u64, len: u64) {
    if on() {
        deferred.card_written.note(address, len);
        deferred.card_written_any = true;
    }
}

pub(super) fn record(list: &ID3D12GraphicsCommandList, ring: &ID3D12Resource, copies: &[CardCopy], wait: bool) {
    let mut first = vec![transition(ring, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)];
    if wait {
        first.push(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        });
    }
    unsafe {
        list.ResourceBarrier(&first);
        for (from, offset, at, len) in copies {
            list.CopyBufferRegion(ring, *at, from, *offset, *len);
        }
        list.ResourceBarrier(&[transition(ring, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: [u64; 3] = [4096, 4, 1024];

    #[test]
    fn copies_small_ranges_on_256() {
        assert_eq!(take(1000, 4, false, None, 0, 0, CAPS), Take::Copy(0));
        assert_eq!(take(16, 32, false, None, 1, 300, CAPS), Take::Copy(512));
    }

    #[test]
    fn copies_on_the_element_past_256() {
        assert_eq!(take(48, 24, false, None, 1, 100, CAPS), Take::Copy(768));
        assert_eq!(take(48, 24, false, Some(256), 1, 100, CAPS), Take::Copy(768));
        assert_eq!(take(48, 24, false, Some(768), 1, 900, CAPS), Take::Seen(768));
    }

    #[test]
    fn reads_in_place_past_the_caps() {
        assert_eq!(take(0, 4, false, None, 0, 0, CAPS), Take::Big);
        assert_eq!(take(4097, 4, false, None, 0, 0, CAPS), Take::Big);
        assert_eq!(take(16, 0, false, None, 0, 0, CAPS), Take::Big);
        assert_eq!(take(16, 4, false, None, 4, 0, CAPS), Take::Full);
        assert_eq!(take(300, 4, false, None, 0, 800, CAPS), Take::Full);
        assert_eq!(take(256, 4, false, None, 0, 768, CAPS), Take::Copy(768));
    }

    #[test]
    fn written_ranges_stay_in_place() {
        assert_eq!(take(64, 4, true, None, 0, 0, CAPS), Take::Written);
        assert_eq!(take(64, 4, true, Some(256), 0, 0, CAPS), Take::Written);
    }

    #[test]
    fn same_range_is_viewed_again() {
        assert_eq!(take(64, 16, false, Some(256), 4, 1024, CAPS), Take::Seen(256));
    }

    #[test]
    fn off_unless_asked_and_mode_two_takes_copies_over_the_bus() {
        assert_eq!(parse_mode(None), 0);
        assert_eq!(parse_mode(Some("0")), 0);
        assert_eq!(parse_mode(Some(" 1 ")), 1);
        assert_eq!(parse_mode(Some("2")), 2);
        assert_eq!(parse_mode(Some("yes")), 0);
        assert!(!eligible(0, true, || true));
        assert!(eligible(1, true, || unreachable!()));
        assert!(!eligible(1, false, || true));
        assert!(eligible(2, false, || true));
        assert!(!eligible(2, false, || false));
        assert!(eligible(2, true, || unreachable!()));
    }

    #[test]
    fn shaders_by_hash_prefix() {
        let decals = ["ea1100d0".to_string(), "fef8be53".to_string()];
        assert!(picks(&decals, "ea1100d0f8564245"));
        assert!(picks(&decals, "FEF8BE5300000000"));
        assert!(!picks(&decals, "f22a76fc00000000"));
        assert!(!picks(&decals, "ea11"));
        assert!(picks(&["all".to_string()], "f22a76fc00000000"));
    }
}
