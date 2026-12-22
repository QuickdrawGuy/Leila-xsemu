#[cfg(feature = "diagnostics")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static HOOKED: AtomicBool = AtomicBool::new(false);

static CONSOLE_PREBUILD: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn hooked() -> bool {
    HOOKED.load(Ordering::Relaxed)
}

fn read<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_into(at as *const u8, bytes).then_some(v)
}

const TLS_SCRATCH_CAP: usize = 256 * 1024;

thread_local! {
    static PACKED_RECORDS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn packed_indices(ib: u64) -> u64 {
    let ib = crate::pieces::readable(ib, 12, crate::pieces::Reader::PackedIndices);
    let Some([d0, d1]) = read::<[u32; 2]>(ib) else {
        return 0;
    };
    let blocks = u64::from(d0 & 0x1FFFF);
    let need = (blocks * 16) as usize;
    if need == 0 {
        return packed_indices_len(d0, d1, &[]);
    }
    if need > TLS_SCRATCH_CAP {
        let mut records = vec![0u8; need];
        return if crate::host::read_into((ib + 12) as *const u8, &mut records) {
            packed_indices_len(d0, d1, &records)
        } else {
            packed_indices_len(d0, d1, &[])
        };
    }
    PACKED_RECORDS.with_borrow_mut(|records| {
        if records.len() < need {
            if records.capacity() < need {
                let target = need.next_multiple_of(4096).min(TLS_SCRATCH_CAP);
                records.reserve_exact(target - records.len());
            }
            records.resize(need, 0);
        }
        if crate::host::read_into((ib + 12) as *const u8, &mut records[..need]) {
            packed_indices_len(d0, d1, &records[..need])
        } else {
            packed_indices_len(d0, d1, &[])
        }
    })
}

fn packed_indices_len(d0: u32, d1: u32, records: &[u8]) -> u64 {
    let blocks = u64::from(d0 & 0x1FFFF);
    let furthest = if records.is_empty() && (blocks > 0 || d1 > 0) {
        0x1FFFF
    } else {
        furthest_of_records(records)
    };
    packed_indices_len_from_furthest(d0, d1, furthest)
}

fn packed_indices_len_from_furthest(d0: u32, d1: u32, furthest: u64) -> u64 {
    let blocks = u64::from(d0 & 0x1FFFF);
    let triangles = 12 + 16 * blocks;
    let indices = triangles + 4 * u64::from(d1);
    indices + 2 * furthest + 256 + 4
}

fn furthest_of_records(records: &[u8]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if records.len() >= 32 && std::arch::is_x86_feature_detected!("avx2") {
        return unsafe { furthest_of_records_avx2(records) };
    }
    furthest_of_records_scalar(records)
}

fn furthest_of_records_scalar(records: &[u8]) -> u64 {
    let mut furthest = 0u64;
    for r in records.chunks_exact(16) {
        let x = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        let y = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
        furthest = furthest.max(u64::from(((x << 2) & 0x1_0000) | (y & 0xFFFF)));
    }
    furthest
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn furthest_of_records_avx2(records: &[u8]) -> u64 {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_loadu_si256, _mm256_max_epu32, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_set1_epi64x, _mm256_set_epi64x, _mm256_setzero_si256, _mm256_slli_epi32, _mm256_srli_epi64,
        _mm256_storeu_si256,
    };
    let records_n = records.len() / 16;
    let pairs = records_n / 2;
    let keep_xy = _mm256_set_epi64x(0, -1, 0, -1);
    let keep_x = _mm256_set1_epi64x(0xFFFF_FFFF);
    let flag_mask = _mm256_set1_epi32(0x1_0000);
    let low16 = _mm256_set1_epi32(0xFFFF);
    let mut acc = _mm256_setzero_si256();
    let ptr = records.as_ptr();
    let mut i = 0usize;
    while i < pairs {
        let v = unsafe { _mm256_loadu_si256(ptr.add(i * 32).cast::<__m256i>()) };
        let xy = _mm256_and_si256(v, keep_xy);
        let x = _mm256_and_si256(xy, keep_x);
        let y = _mm256_srli_epi64::<32>(xy);
        let flag = _mm256_and_si256(_mm256_slli_epi32::<2>(x), flag_mask);
        let ylow = _mm256_and_si256(y, low16);
        acc = _mm256_max_epu32(acc, _mm256_or_si256(flag, ylow));
        i += 1;
    }
    let mut lanes = [0u32; 8];
    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast::<__m256i>(), acc) };
    let mut furthest = lanes.iter().fold(0u64, |m, &v| m.max(u64::from(v)));
    for r in records[pairs * 32..].chunks_exact(16) {
        let x = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        let y = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
        furthest = furthest.max(u64::from(((x << 2) & 0x1_0000) | (y & 0xFFFF)));
    }
    furthest
}

pub(crate) fn structure_view(view: &crate::descriptor::View) -> Option<u64> {
    if !hooked() {
        return None;
    }
    let crate::descriptor::View::Shader(_, Some(d)) = view else {
        return None;
    };
    if d[1] != 11 {
        return None;
    }
    let at = u64::from(d[4]) | u64::from(d[5]) << 32;
    (at != 0).then_some(at)
}

fn write_info(info: *mut u8, sizes: [u64; 3]) {
    if !info.is_null() {
        unsafe { info.cast::<[u64; 3]>().write_unaligned(sizes) };
    }
}

pub extern "system" fn prebuild(this: usize, inputs: *const u8, stream: *const u8, info: *mut u8) {
    let _zone = leila_tracy::zone!("ray tracing: the title asks a structure's sizes");
    match crate::rt::prebuild(inputs as u64, stream as u64) {
        Some(sizes) => write_info(info, sizes),
        None => {
            let addr = CONSOLE_PREBUILD.load(Ordering::Acquire);
            if addr == 0 {
                write_info(info, [0; 3]);
                return;
            }
            let console: extern "system" fn(usize, *const u8, *const u8, *mut u8) =
                unsafe { std::mem::transmute(addr) };
            console(this, inputs, stream, info);
        }
    }
}

pub extern "system" fn build(_this: usize, list: usize, count: u32, descs: *const u8) {
    let _zone = leila_tracy::zone!("ray tracing: the title builds structures");
    crate::rt::built(list, count, descs);
}

pub extern "system" fn rehydrate(_this: usize, list: usize, count: u32, descs: *const u8, cpu: *const u64) -> i32 {
    let _zone = leila_tracy::zone!("ray tracing: the title rehydrates structures");
    crate::rt::rehydrated(list, count, descs, cpu);
    0
}

pub extern "system" fn copy(_this: usize, list: usize, dest: u64, source: u64, mode: u32) {
    let _zone = leila_tracy::zone!("ray tracing: the title copies a structure");
    crate::rt::copied(list, dest, source, mode);
}

pub fn structure_block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    crate::rt::block(size, title)
}

pub fn structure_freed(at: u64) -> bool {
    crate::rt::freed(at)
}

pub fn now_hooked(console_prebuild: usize) {
    CONSOLE_PREBUILD.store(console_prebuild, Ordering::Release);
    HOOKED.store(true, Ordering::Release);
    tracing::info!(
        "ray-tracing structure builder: the title's calls into it are hooked (prebuild, build, rehydrate, copy), \
         and its structure memory's two functions (a block, a free); the host answers them while it has ray tracing"
    );
}

static ARENA: AtomicUsize = AtomicUsize::new(0);

static FAILURES: AtomicUsize = AtomicUsize::new(0);

pub fn arena_at(global: usize, failures: Option<usize>) {
    ARENA.store(global, Ordering::Release);
    FAILURES.store(failures.unwrap_or(0), Ordering::Release);
}

fn arena_entry(slot: u64) -> Option<(u64, u64)> {
    let global = ARENA.load(Ordering::Acquire) as u64;
    let arena = read::<u64>(global).filter(|&a| a != 0)?;
    let entry = read::<u64>(read::<u64>(arena)? + slot).filter(|&f| f != 0)?;
    Some((arena, entry))
}

pub(crate) fn handed_out(at: u64) -> u64 {
    let Some((arena, entry)) = arena_entry(0x48) else { return 0 };
    let size: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(entry as usize) };
    size(arena, at)
}

pub(crate) fn in_arena(at: u64) -> bool {
    let Some((arena, entry)) = arena_entry(0xC0) else { return false };
    let owns: extern "system" fn(u64, u64) -> u8 = unsafe { std::mem::transmute(entry as usize) };
    owns(arena, at) != 0
}

#[cfg(feature = "diagnostics")]
pub(crate) fn alloc_failures() -> Option<u64> {
    let at = FAILURES.load(Ordering::Acquire) as u64;
    if at == 0 {
        return None;
    }
    Some(read::<u64>(at)?.max(read::<u64>(at + 8)?))
}

#[cfg(feature = "diagnostics")]
static WALKS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn walker_bound(hash: &str) {
    let mut w = WALKS.lock().unwrap_or_else(|e| e.into_inner());
    match w.iter_mut().find(|e| e.0 == hash) {
        Some(e) => e.1 += 1,
        None => w.push((hash.to_owned(), 1)),
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let mut walks = std::mem::take(&mut *WALKS.lock().unwrap_or_else(|e| e.into_inner()));
    if !walks.is_empty() {
        walks.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let text: Vec<String> = walks
            .iter()
            .map(|(hash, n)| {
                let name = WALKERS.iter().find(|w| w.0 == hash).map_or("", |w| w.1);
                format!("{hash} {name} {:.2}", *n as f64 / frames)
            })
            .collect();
        tracing::debug!(
            "  programs that walk structures, binds for a dispatch per frame ({} programs): {}",
            walks.len(),
            text.join(", ")
        );
    }
    crate::memory::report(frames);
}

#[cfg(feature = "diagnostics")]
const WALKERS: [(&str, &str); 13] = [
    ("0873f80dd84a3c5c", "RaytraceShadows_Mixed"),
    ("17829ac71aab4e8d", "RTDistantShadowTraceTemporalUpsample4X32_Tiled"),
    ("32ed072b9f845048", "LaserLightShadowRaytracing"),
    ("3592426e3e9142d8", "Primary_GatherVBuffer_WithFar"),
    ("36f04a4ed0ad1d9b", "GatherAlphaVBuffer_WithFar"),
    ("559d9f0184e15fe3", "TraceShadowRays_Checkerboard"),
    ("6d7fe7745ab9c6d8", "RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar"),
    ("a1b20bc47e3c9597", "RTDistantShadowTrace32_Tiled"),
    ("afeea48bbb9913ad", "RTDistantShadowTraceLeakPlugTemporalUpsample4X32_Tiled"),
    ("b58eb3ca6ee46427", "IrradianceCache_GatherVBuffer_WithFar"),
    ("e8c962358d862e3f", "RTDistantShadowTraceLeakPlug32_Tiled"),
    ("f22a76fcb967ee59", "ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar"),
    ("f607780aa8e502d0", "IrradianceCache_ShadowTrace_WithFar"),
];

#[cfg(feature = "diagnostics")]
pub(crate) fn timing_line(by: &[(String, (u64, u64, u64))], frames: f64) {
    let hash_of = |what: &str| -> Option<String> {
        let at = what.find("[compute ")? + "[compute ".len();
        Some(what[at..].chars().take(16).collect())
    };
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let mut walks: Vec<(&'static str, u64, u64, u64)> = Vec::new();
    for (what, (n, us, longest)) in by {
        let Some(hash) = hash_of(what) else { continue };
        if let Some((_, name)) = WALKERS.iter().find(|(h, _)| *h == hash) {
            match walks.iter_mut().find(|w| w.0 == *name) {
                Some(w) => (w.1, w.2, w.3) = (w.1 + n, w.2 + us, w.3.max(*longest)),
                None => walks.push((name, *n, *us, *longest)),
            }
        }
    }
    walks.sort_by_key(|w| std::cmp::Reverse(w.2));
    let walk_text: Vec<String> = walks
        .iter()
        .map(|(name, n, us, longest)| {
            format!("{name} {:.2} ms in {:.1} (longest {:.2} ms)", ms(*us), *n as f64 / frames, *longest as f64 / 1e3)
        })
        .collect();
    tracing::debug!(
        "  the card's time (timing run), ray tracing: the programs that walk structures {:.1} ms a frame: {}",
        ms(walks.iter().map(|w| w.2).sum()),
        if walk_text.is_empty() { "none".to_owned() } else { walk_text.join(", ") },
    );
}

#[cfg(test)]
mod tests {
    use super::{packed_indices_len, write_info};

    fn record(x: u32, y: u32) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[0..4].copy_from_slice(&x.to_le_bytes());
        r[4..8].copy_from_slice(&y.to_le_bytes());
        r
    }

    #[test]
    fn packed_indices_len_preserved_within_old_cap() {
        let blocks = 100u32;
        let d1 = 50u32;
        let mut records = Vec::new();
        for i in 0..blocks {
            records.extend_from_slice(&record(0, if i == 30 { 0x1234 } else { 0 }));
        }
        let expected = 12 + 16 * u64::from(blocks) + 4 * u64::from(d1) + 2 * 0x1234 + 256 + 4;
        assert_eq!(packed_indices_len(blocks, d1, &records), expected);
    }

    #[test]
    fn packed_indices_len_scans_past_4096_records() {
        let blocks = 5000u32;
        let d1 = 10000u32;
        let mut records = Vec::new();
        for i in 0..blocks {
            records.extend_from_slice(&record(0, if i == 4500 { 0xFFFF } else { 0 }));
        }
        let expected = 12 + 16 * u64::from(blocks) + 4 * u64::from(d1) + 2 * 0xFFFF + 256 + 4;
        assert_eq!(expected, 251342);
        assert_eq!(packed_indices_len(blocks, d1, &records), expected);
    }

    #[test]
    fn packed_indices_reuses_scratch_across_sizes_and_mutations() {
        let empty = [0u32, 32u32, 0u32];
        assert_eq!(super::packed_indices(empty.as_ptr() as u64), packed_indices_len(0, 32, &[]));

        let blocks = 64u32;
        let d1 = 200u32;
        let mut buf = Vec::with_capacity(12 + (blocks as usize) * 16);
        buf.extend_from_slice(&blocks.to_le_bytes());
        buf.extend_from_slice(&d1.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        for i in 0..blocks {
            buf.extend_from_slice(&record(0, if i == 50 { 0x2000 } else { 0x100 }));
        }
        let addr = buf.as_ptr() as u64;
        assert_eq!(super::packed_indices(addr), packed_indices_len(blocks, d1, &buf[12..]));

        let off = 12 + 7 * 16;
        buf[off..off + 16].copy_from_slice(&record(0, 0x9000));
        assert_eq!(super::packed_indices(addr), packed_indices_len(blocks, d1, &buf[12..]));

        let big_blocks = 20_000u32;
        let mut big = Vec::with_capacity(12 + (big_blocks as usize) * 16);
        big.extend_from_slice(&big_blocks.to_le_bytes());
        big.extend_from_slice(&1024u32.to_le_bytes());
        big.extend_from_slice(&0u32.to_le_bytes());
        for i in 0..big_blocks {
            big.extend_from_slice(&record(0, if i == 19_500 { 0x1_8000 } else { 0x200 }));
        }
        assert_eq!(
            super::packed_indices(big.as_ptr() as u64),
            packed_indices_len(big_blocks, 1024, &big[12..])
        );
        assert_eq!(super::packed_indices(addr), packed_indices_len(blocks, d1, &buf[12..]));
    }

    #[test]
    fn write_info_zeroes_all_three_words_on_the_unbound_path() {
        let mut buf = [0xFFu8; 24];
        write_info(buf.as_mut_ptr(), [0; 3]);
        assert_eq!(buf, [0u8; 24]);
    }

    #[test]
    fn prebuild_with_nothing_bound_zeroes_info() {
        let mut buf = [0xAAu8; 24];
        super::prebuild(0, std::ptr::null(), std::ptr::null(), buf.as_mut_ptr());
        assert_eq!(buf, [0u8; 24]);
        super::prebuild(0, std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
    }

    #[test]
    fn write_info_writes_sizes_and_tolerates_null() {
        let mut buf = [0u8; 24];
        write_info(buf.as_mut_ptr(), [7, 8, 9]);
        let words = unsafe { buf.as_ptr().cast::<[u64; 3]>().read_unaligned() };
        assert_eq!(words, [7, 8, 9]);
        write_info(std::ptr::null_mut(), [0; 3]);
        write_info(std::ptr::null_mut(), [7, 8, 9]);
    }

    #[test]
    fn block_record_scan_is_exact_across_lengths_and_tails() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let avx2 = {
            #[cfg(target_arch = "x86_64")]
            {
                std::arch::is_x86_feature_detected!("avx2")
            }
            #[cfg(not(target_arch = "x86_64"))]
            {
                false
            }
        };
        for n_records in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 63, 64, 65, 200] {
            for tail in [0usize, 1, 7, 15] {
                let mut records = Vec::with_capacity(n_records * 16 + tail);
                for i in 0..n_records {
                    let x = next() as u32;
                    let y = next() as u32;
                    let x = if i % 3 == 0 { x | (1 << 14) } else { x & !(1 << 14) };
                    let mut r = record(x, y);
                    r[8..12].copy_from_slice(&(next() as u32).to_le_bytes());
                    r[12..16].copy_from_slice(&(next() as u32).to_le_bytes());
                    records.extend_from_slice(&r);
                }
                records.extend(std::iter::repeat_n(0xA5u8, tail));
                let expected = (0..n_records)
                    .map(|i| {
                        let r = &records[i * 16..];
                        let x = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
                        let y = u32::from_le_bytes([r[4], r[5], r[6], r[7]]);
                        u64::from(((x << 2) & 0x1_0000) | (y & 0xFFFF))
                    })
                    .max()
                    .unwrap_or(0);
                assert_eq!(super::furthest_of_records_scalar(&records), expected, "scalar {n_records}+{tail}");
                assert_eq!(super::furthest_of_records(&records), expected, "dispatched {n_records}+{tail}");
                #[cfg(target_arch = "x86_64")]
                if avx2 {
                    assert_eq!(unsafe { super::furthest_of_records_avx2(&records) }, expected, "avx2 {n_records}+{tail}");
                }
            }
        }
        let _ = avx2;
    }

    #[test]
    fn packed_indices_len_of_an_empty_buffer_places_nothing_furthest() {
        assert_eq!(packed_indices_len(0, 0, &[]), 12 + 256 + 4);
        let expected = 12 + 16 + 2 * 0x1FFFF + 256 + 4;
        assert_eq!(packed_indices_len(1, 0, &[]), expected);
        let expected = 12 + 4 * 5 + 2 * 0x1FFFF + 256 + 4;
        assert_eq!(packed_indices_len(0, 5, &[]), expected);
    }
}
