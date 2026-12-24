use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

fn switch(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}

pub(crate) fn memo_answered() -> bool {
    MEMO_COUNTS[0].load(Ordering::Relaxed) != 0
}

fn pre_builder_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::flip::on(crate::flip::RT_LEAN) || *ON.get_or_init(|| {
        let on = switch("LEILA_RT_PREBUILD_MEMO");
        tracing::info!(on, "ray tracing: prebuild shape memo (LEILA_RT_PREBUILD_MEMO)");
        on
    })
}

fn one_read_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::flip::on(crate::flip::RT_LEAN) || *ON.get_or_init(|| {
        let on = switch("LEILA_RT_ONE_READ");
        tracing::info!(on, "ray tracing: single contiguous header/geometry reads (LEILA_RT_ONE_READ)");
        on
    })
}

fn live_lean_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch("LEILA_RT_LIVE_LEAN");
        tracing::info!(on, "ray tracing: dedup Live buffer holds before cloning (LEILA_RT_LIVE_LEAN)");
        on
    })
}

fn key_into(
    k: &mut Vec<u64>,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> bool {
    k.clear();
    if inputs.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
        return false;
    }
    let present = |a: u64| u64::from(a != 0);
    let head = (u64::from(inputs.Type.0 as u32) << 32) | u64::from(inputs.Flags.0 as u32);
    if inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
        let instances = unsafe { inputs.Anonymous.InstanceDescs };
        k.extend([head, (u64::from(inputs.NumDescs) << 1) | present(instances)]);
        return true;
    }
    if geometries.len() != inputs.NumDescs as usize {
        return false;
    }
    k.reserve(2 + 4 * geometries.len());
    k.push(head);
    k.push(u64::from(inputs.NumDescs) << 1);
    for g in geometries {
        if g.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            k.clear();
            return false;
        }
        let t = unsafe { g.Anonymous.Triangles };
        k.push(
            (u64::from(g.Flags.0 as u32) << 32)
                | (present(t.Transform3x4) << 2)
                | (present(t.IndexBuffer) << 1)
                | present(t.VertexBuffer.StartAddress),
        );
        k.push((u64::from(t.IndexFormat.0 as u32) << 32) | u64::from(t.VertexFormat.0 as u32));
        k.push((u64::from(t.IndexCount) << 32) | u64::from(t.VertexCount));
        k.push(t.VertexBuffer.StrideInBytes);
    }
    true
}

#[derive(Default)]
struct Words(u64);

impl Hasher for Words {
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(w));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct Memo {
    answers: HashMap<Vec<u64>, [u64; 3], BuildHasherDefault<Words>>,
}

const MEMO_MOST: usize = 1 << 15;

impl Memo {
    fn get(&self, key: &[u64]) -> Option<[u64; 3]> {
        self.answers.get(key).copied()
    }

    fn put(&mut self, key: &[u64], answer: [u64; 3]) -> bool {
        if self.answers.len() >= MEMO_MOST {
            return false;
        }
        self.answers.insert(key.to_vec(), answer);
        true
    }
}

static MEMO: Mutex<Option<Memo>> = Mutex::new(None);
static MEMO_FULL: AtomicBool = AtomicBool::new(false);
static MEMO_COUNTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

thread_local! {
    static KEY: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn info_words(info: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO) -> [u64; 3] {
    [
        info.ResultDataMaxSizeInBytes,
        info.ScratchDataSizeInBytes,
        info.UpdateScratchDataSizeInBytes,
    ]
}

fn words_info(w: [u64; 3]) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
        ResultDataMaxSizeInBytes: w[0],
        ScratchDataSizeInBytes: w[1],
        UpdateScratchDataSizeInBytes: w[2],
    }
}

pub(super) fn prebuild_known(
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    info: &mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) -> bool {
    if !pre_builder_on() || MEMO_FULL.load(Ordering::Relaxed) {
        return false;
    }
    KEY.with(|k| {
        let mut k = k.borrow_mut();
        if !key_into(&mut k, inputs, geometries) {
            return false;
        }
        match MEMO.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&k)) {
            Some(known) => {
                MEMO_COUNTS[0].fetch_add(1, Ordering::Relaxed);
                *info = words_info(known);
                true
            }
            None => false,
        }
    })
}

pub(super) fn prebuild_remember(
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    info: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) {
    if !pre_builder_on() || MEMO_FULL.load(Ordering::Relaxed) {
        return;
    }
    KEY.with(|k| {
        let mut k = k.borrow_mut();
        if !key_into(&mut k, inputs, geometries) {
            return;
        }
        let misses = MEMO_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
        let kept = {
            let mut m = MEMO.lock().unwrap_or_else(|e| e.into_inner());
            if MEMO_FULL.load(Ordering::Relaxed) {
                return;
            }
            let kept = m
                .get_or_insert_with(|| Memo { answers: HashMap::default() })
                .put(&k, info_words(info));
            if !kept {
                MEMO_FULL.store(true, Ordering::Relaxed);
                *m = None;
            }
            kept
        };
        if !kept {
            tracing::warn!(
                shapes = MEMO_MOST,
                answered = MEMO_COUNTS[0].load(Ordering::Relaxed),
                asked = misses,
                "RT prebuild memo full; releasing memo and querying driver directly"
            );
        }
    });
}

const WINDOW_MOST: usize = 64;

#[derive(Clone, Copy)]
struct Window {
    at: u64,
    len: usize,
    bytes: [u8; WINDOW_MOST],
}

thread_local! {
    static WINDOW: std::cell::Cell<Option<Window>> = const { std::cell::Cell::new(None) };
}

pub(super) struct Opened {
    restore: Option<Option<Window>>,
}

impl Drop for Opened {
    fn drop(&mut self) {
        if let Some(before) = self.restore {
            WINDOW.with(|w| w.set(before));
        }
    }
}

pub(super) fn window(at: u64, len: usize) -> Opened {
    if !one_read_on() || at < 0x1_0000 || len > WINDOW_MOST {
        return Opened { restore: None };
    }
    let before = WINDOW.with(|w| w.get());
    let mut bytes = [0u8; WINDOW_MOST];
    let ok = crate::safecopy::copy_known(at as *const u8, bytes.as_mut_ptr(), len)
        || crate::host::read_into(at as *const u8, &mut bytes[..len]);
    let now = ok.then_some(Window { at, len, bytes });
    WINDOW.with(|w| w.set(now));
    Opened { restore: Some(before) }
}

#[inline]
pub(super) fn windowed<T: Copy + Default>(at: u64) -> Option<T> {
    if !one_read_on() {
        return None;
    }
    let w = WINDOW.with(|w| w.get())?;
    from_window(&w, at)
}

fn from_window<T: Copy + Default>(w: &Window, at: u64) -> Option<T> {
    let off = usize::try_from(at.checked_sub(w.at)?).ok()?;
    let n = size_of::<T>();
    if off.checked_add(n)? > w.len {
        return None;
    }
    let mut v = T::default();
    unsafe {
        std::ptr::copy_nonoverlapping(w.bytes.as_ptr().add(off), (&raw mut v).cast::<u8>(), n);
    }
    Some(v)
}

pub(super) fn live_lean() -> Option<Arc<super::Live>> {
    if !live_lean_on() {
        return None;
    }
    let mut kept = super::LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, table, offsets, gpu, holds, ranges) = {
        let m = super::map_read();
        let at = super::BOTTOMS.load(Ordering::Acquire);
        if let Some((made_at, live)) = kept.as_ref()
            && *made_at == at
        {
            return Some(live.clone());
        }
        let cap = m.as_ref().map_or(0, |m| m.len());
        let mut table = Vec::with_capacity(cap * 2);
        let mut offsets = Vec::with_capacity(cap);
        let mut buffers: Vec<ID3D12Resource> = Vec::with_capacity(32);
        let mut leases = Vec::with_capacity(cap);
        let mut spans = Vec::with_capacity(cap);
        let mut ranges = Vec::with_capacity(cap);
        let mut seen = crate::host::FastSet::default();
        if let Some(m) = m.as_ref() {
            for (&name, r) in m.iter().filter(|(_, s)| !s.top) {
                table.push(name);
                table.push(r.gpu);
                offsets.push(r.range.as_ref().map_or(super::NONE, |x| x.at as u32));
                if let Some(x) = &r.range {
                    ranges.push(x.clone());
                }
                if let Some(x) = &r.lease {
                    leases.push(x.clone());
                }
                if let Some(x) = &r.span {
                    spans.push(x.clone());
                }
                let raw = r.resource.as_raw() as usize;
                if seen.insert(raw) {
                    buffers.push(r.resource.clone());
                }
            }
        }
        drop(m);
        buffers.sort_unstable_by_key(|r| r.as_raw() as usize);
        let gpu = super::live_slab_on().then(|| super::upload_live_tables(&table, &offsets)).flatten();
        (at, table, offsets, gpu, super::Holds { buffers, leases, spans }, ranges)
    };
    let live = Arc::new(super::Live {
        table,
        offsets,
        gpu,
        holds: Arc::new(holds),
        ranges: Arc::new(ranges),
    });
    super::TABLES.fetch_add(1, Ordering::Relaxed);
    *kept = Some((at, live.clone()));
    Some(live)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangles(
        vb: u64,
        ib: u64,
        tf: u64,
        vertices: u32,
        indices: u32,
    ) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: tf,
                    IndexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT,
                    VertexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: indices,
                    VertexCount: vertices,
                    IndexBuffer: ib,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: vb,
                        StrideInBytes: 12,
                    },
                },
            },
        }
    }

    fn bottom(
        g: &[D3D12_RAYTRACING_GEOMETRY_DESC],
        flags: i32,
    ) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags),
            NumDescs: g.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: g.as_ptr(),
            },
        }
    }

    #[test]
    fn prebuild_memo_key_ignores_nonzero_addresses_and_respects_shape() {
        let mut ka = Vec::new();
        let mut kb = Vec::new();
        let mut kc = Vec::new();
        let a = [triangles(0x1000, 0x2000, 0, 30, 90)];
        let b = [triangles(0x9000_0000, 0x7000, 0, 30, 90)];
        let c = [triangles(0x1000, 0, 0, 30, 90)];
        assert!(key_into(&mut ka, &bottom(&a, 2), &a));
        assert!(key_into(&mut kb, &bottom(&b, 2), &b));
        assert!(key_into(&mut kc, &bottom(&c, 2), &c));
        assert_eq!(ka, kb);
        assert_ne!(ka, kc);
    }

    #[test]
    fn window_reads_exact_slices_and_rejects_out_of_bounds() {
        let mut bytes = [0u8; WINDOW_MOST];
        bytes[0..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        bytes[16..24].copy_from_slice(&0xdead_beef_cafe_babeu64.to_le_bytes());
        let w = Window { at: 0x10_0000, len: 24, bytes };
        assert_eq!(from_window::<u32>(&w, 0x10_0000), Some(0x1234_5678));
        assert_eq!(from_window::<u64>(&w, 0x10_0010), Some(0xdead_beef_cafe_babe));
        assert_eq!(from_window::<u32>(&w, 0x10_0016), None);
        assert_eq!(from_window::<u32>(&w, 0x0f_fffc), None);
    }

    #[test]
    fn switches_default_off() {
        assert!(!switch("LEILA_RT_PREBUILD_MEMO_UNSET_TEST"));
        assert_eq!(super::WINDOW_MOST, 64);
    }
}
