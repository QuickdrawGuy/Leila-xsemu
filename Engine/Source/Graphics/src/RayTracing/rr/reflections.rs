use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{View, convert, heaps};
use crate::barriers;
use crate::descriptor::{View as Descriptor, host};
use crate::host::{HostList, transition};
use crate::reflection::{HIT_DWORD, Pass};

const SOURCE: &str = r#"
Texture2D<float4> reflection : register(t0);
RWTexture2D<float> distanceOut : register(u0);
cbuffer Params : register(b0) { uint resolved; };
[RootSignature("RootConstants(num32BitConstants=1,b0),DescriptorTable(SRV(t0),UAV(u0))")]
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 size;
    distanceOut.GetDimensions(size.x, size.y);
    if (any(id.xy >= size)) return;
    float d = reflection.Load(int3(id.xy, 0)).x;
    float t = resolved ? abs(d) : (d < 0.0 ? 10000.0 : d);
    distanceOut[id.xy] = isfinite(d) ? min(t, 10000.0) : 0.0;
}
"#;

struct Snapshot {
    size: [u32; 2],
    texture: ID3D12Resource,
}

struct Pending {
    frame: u64,
    camera: View,
    target: Arc<Snapshot>,
    source: [u32; 2],
}

fn snapshot_size(pass: Pass, source: [u32; 2], quarter: bool) -> [u32; 2] {
    if quarter && pass == Pass::Temporal {
        [source[0] / 2, source[1] / 2]
    } else {
        source
    }
}

#[derive(Default)]
struct Captures {
    latest: Option<Pending>,
    pool: Vec<Arc<Snapshot>>,
}

const CAPTURES_PER_PASS: usize = 8;
static CAPTURES: Mutex<[Captures; 2]> = Mutex::new(
    [const {
        Captures {
            latest: None,
            pool: Vec::new(),
        }
    }; 2],
);

impl Captures {
    fn target(&mut self, device: &ID3D12Device, size: [u32; 2]) -> Result<Arc<Snapshot>, String> {
        self.pool.retain(|p| p.size == size || Arc::strong_count(p) != 1);
        if let Some(target) = self.pool.iter().find(|p| p.size == size && Arc::strong_count(p) == 1) {
            return Ok(target.clone());
        }
        if self.pool.len() >= CAPTURES_PER_PASS {
            return Err("reflection snapshot pool still in flight".into());
        }
        let texture = convert::create_texture(device, size, DXGI_FORMAT_R16_FLOAT).map_err(|e| e.to_string())?;
        let target = Arc::new(Snapshot { size, texture });
        self.pool.push(target.clone());
        Ok(target)
    }
}

pub(super) fn release() {
    *CAPTURES.lock().unwrap_or_else(|e| e.into_inner()) = Default::default();
    HEAPS.release();
}

static HEAPS: heaps::Pool = heaps::Pool::new(2);

pub(super) fn take(list: &HostList, now: u64, render: [u32; 2]) -> (Option<ID3D12Resource>, Option<View>) {
    let mut captures = CAPTURES.lock().unwrap_or_else(|e| e.into_inner());
    let mut picked = (None, None);
    for pass in [Pass::Temporal, Pass::Spatial] {
        let latest = &mut captures[pass as usize].latest;
        let Some(pending) = latest.as_ref() else { continue };
        let matching_frame = pending.frame == now && pass.matches(pending.source, render);
        if matching_frame && picked.0.is_none() {
            list.private_use(&pending.target.texture, false);
            picked = (Some(pending.target.texture.clone()), Some(pending.camera));
            list.hold(Box::new(pending.target.clone()));
        }
        if pending.frame < now || matching_frame {
            *latest = None;
        }
    }
    picked
}

pub(crate) fn report(hit: bool, matrices: bool) {
    static LAST: AtomicU8 = AtomicU8::new(0);
    static CHANGES: AtomicU64 = AtomicU64::new(0);
    let status = 1 + u8::from(hit) + 2 * u8::from(matrices);
    if LAST.swap(status, Relaxed) != status {
        let changes = CHANGES.fetch_add(1, Relaxed);
        if changes < 12 || changes.is_multiple_of(500) {
            tracing::info!(hit, matrices, changes, "Ray Reconstruction: NGX reflection guides");
        }
    }
}

pub(crate) fn capture(list: &HostList, pass: Pass, table: u64, words: &[u32]) -> bool {
    match record(list, pass, table, words) {
        Ok(()) => true,
        Err(why) => {
            static WARNED: AtomicU8 = AtomicU8::new(0);
            let bit = 1 << (pass as u8);
            if WARNED.fetch_or(bit, Relaxed) & bit == 0 {
                tracing::warn!(?pass, %why, "Ray Reconstruction: skipping reflection guide");
            }
            false
        }
    }
}

fn camera_of(words: &[u32]) -> Option<View> {
    let mut camera = View::of_constants(words).filter(|v| v.scale.iter().all(|s| *s > 0.0))?;
    let projection = std::array::from_fn(|r| std::array::from_fn(|c| f32::from_bits(words[16 + 4 * r + c])));
    camera.projection = crate::ray_regen::perspective(projection)
        .ok()
        .filter(|p| p[2][3] < 0.0 && p[2][2] >= 0.0 && p[3][2] > 0.0);
    Some(camera)
}

fn record(list: &HostList, pass: Pass, table: u64, words: &[u32]) -> Result<(), String> {
    if pass == Pass::Temporal && crate::rr::quality().skip_spatial {
        return Err("spatial filter bypassed; temporal hit distance not fresh".into());
    }
    let camera = camera_of(words).ok_or("no valid camera")?;
    let slot = crate::descriptor::view(table + u64::from(HIT_DWORD) * 4).ok_or("no reflection SRV at table 1 +16")?;
    let placed = host::placed_texture(&slot);
    let srv = placed.as_ref().unwrap_or(&slot);
    let Descriptor::Shader(addr, desc) = srv else {
        return Err("not an SRV".into());
    };
    let held = crate::resource::held_texture(*addr).ok_or("released texture")?;
    let side = host::TextureSide::of(srv, placed.is_some());
    if side.alias.is_some() {
        return Err("aliased SRV".into());
    }
    let copy = side.copy.ok_or("no host texture")?;
    if list.layout_stated_here(&copy, 0).is_some_and(|l| {
        (list.compute
            && !barriers::compute_holds(l).is_some_and(|h| h & barriers::ACCESS_SHADER_RESOURCE != 0))
            || !barriers::holds(l, barriers::ACCESS_SHADER_RESOURCE)
    }) {
        return Err("reflection input not shader readable".into());
    }
    let d = unsafe { copy.texture.GetDesc() };
    let format = pass
        .hit_format(d, *desc)
        .ok_or_else(|| format!("unexpected reflection view {:?} on {:?}", desc, d.Format))?;
    let source = [d.Width as u32, d.Height];
    let size = snapshot_size(pass, source, super::hit_quarter());
    if size[0] == 0 || size[1] == 0 {
        return Err("reflection input is smaller than 2x2".into());
    }
    let device = &crate::host::host().ok_or("no host")?.device;
    static MADE: OnceLock<Result<convert::Made, String>> = OnceLock::new();
    let made = MADE
        .get_or_init(|| convert::Made::compile(device, SOURCE))
        .as_ref()
        .map_err(Clone::clone)?;
    let mut captures = CAPTURES.lock().unwrap_or_else(|e| e.into_inner());
    let captures = &mut captures[pass as usize];
    let frame = crate::queue::presented() + 1;
    if captures.latest.as_ref().is_some_and(|p| p.frame > frame) {
        return Err("reflection pass was recorded out of frame order".into());
    }
    captures.latest = None;
    let shot = captures.target(device, size)?;
    list.private_use(&shot.texture, true);
    list.uses(held.get(), &copy, 0x40);
    list.hold(Box::new(shot.clone()));
    static SAID: AtomicU8 = AtomicU8::new(0);
    let bit = 1 << (pass as u8);
    if SAID.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(
            ?pass,
            ?source,
            ?size,
            ?format,
            "Ray Reconstruction: reflection snapshot (table 1 +16)"
        );
    }
    crate::cardzones::own(list, "layer: RR reflection distance");
    let pooled = if heaps::enabled() {
        Some(HEAPS.acquire(device).map_err(|e| e.to_string())?)
    } else {
        None
    };
    unsafe {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let heap: ID3D12DescriptorHeap = match &pooled {
            Some(entry) => entry.heap.clone(),
            None => device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?,
        };
        let mut at = heap.GetCPUDescriptorHandleForHeapStart();
        let input = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        device.CreateShaderResourceView(&copy.texture, Some(&input), at);
        at.ptr += device.GetDescriptorHandleIncrementSize(kind) as usize;
        device.CreateUnorderedAccessView(&shot.texture, None, None, at);
        match &pooled {
            Some(entry) => list.hold(Box::new(entry.clone())),
            None => list.keep(&heap),
        }
        list.keep(&copy.texture);
        let read = convert::READ;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        list.list.ResourceBarrier(&[transition(&shot.texture, read, write)]);
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(&made.root);
        list.list.SetPipelineState(&made.pso);
        list.list
            .SetComputeRoot32BitConstant(0, u32::from(pass == Pass::Temporal), 0);
        list.list
            .SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        list.list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        list.list.ResourceBarrier(&[transition(&shot.texture, write, read)]);
    }
    captures.latest = Some(Pending {
        frame,
        camera,
        target: shot,
        source,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_passes_match_only_their_own_signal() {
        let full = Pass::of("71883e40620a567a").unwrap();
        let half = Pass::of("63381c3250b287fa").unwrap();
        assert_eq!((full.camera(), half.camera()), (152, 88));
        assert_eq!(Pass::of("ff6fdf23ce0b9048"), Some(half));
        assert_eq!(Pass::of("7168dd781ca7efb9"), None);
        let render = [2288, 960];
        assert!(half.matches([1144, 480], render));
        assert!(!half.matches(render, render));
        assert!(full.matches(render, render));
        assert!(!full.matches([1144, 480], render));
        let mut d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1144,
            Height: 480,
            MipLevels: 1,
            DepthOrArraySize: 1,
            Format: DXGI_FORMAT_R32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert_eq!(half.hit_format(d, None), None);
        d.Format = DXGI_FORMAT_R16G16_TYPELESS;
        let mut typed = [0; 10];
        typed[0] = DXGI_FORMAT_R16G16_FLOAT.0 as u32;
        typed[1] = D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32;
        typed[5] = 1;
        assert_eq!(half.hit_format(d, Some(typed)), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(full.hit_format(d, None), None);
        d.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        assert_eq!(full.hit_format(d, None), Some(d.Format));
        d.SampleDesc.Count = 2;
        assert_eq!(full.hit_format(d, None), None);
    }

    #[test]
    fn camera_removes_jitter_and_preserves_infinite_reversed_depth() {
        let mut words = [0u32; 51];
        for i in [0, 5, 10, 15, 16, 21, 32, 37, 42, 47] {
            words[i] = 1.0f32.to_bits();
        }
        words[24] = 0.003f32.to_bits();
        words[25] = (-0.002f32).to_bits();
        words[27] = (-1.0f32).to_bits();
        words[30] = 0.05f32.to_bits();
        let p = camera_of(&words).unwrap().projection.unwrap();
        assert_eq!(p[2], [0.0, 0.0, 0.0, -1.0]);
        assert_eq!(p[3][2], 0.05);
        words[30] = f32::NAN.to_bits();
        assert!(camera_of(&words).unwrap().projection.is_none());
        assert!(camera_of(&words[..50]).is_none());
    }

    #[test]
    fn snapshot_shader_compiles() {
        crate::host::compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
    }

    #[test]
    fn temporal_hit_distance_snapshots_its_top_left_quarter_when_asked() {
        let full = [2576u32, 1088];
        let half = [1288u32, 544];
        assert_eq!(snapshot_size(Pass::Temporal, full, false), full);
        assert_eq!(snapshot_size(Pass::Temporal, full, true), half);
        assert_eq!(snapshot_size(Pass::Spatial, half, false), half);
        assert_eq!(snapshot_size(Pass::Spatial, half, true), half);
        assert_eq!(snapshot_size(Pass::Temporal, [1, 8], true), [0, 4]);
        let full_pass = Pass::of("71883e40620a567a").unwrap();
        let half_pass = Pass::of("63381c3250b287fa").unwrap();
        assert!(full_pass.matches(full, full));
        assert!(!full_pass.matches(half, full));
        assert!(half_pass.matches(half, full));
        let small = [64u32, 32];
        let small_half = [32u32, 16];
        for y in 0..small[1] {
            for x in 0..small[0] {
                let at = [x * small_half[0] / small[0], y * small_half[1] / small[1]];
                assert_eq!(at, [x >> 1, y >> 1]);
            }
        }
        assert_eq!([full[0] / 2, full[1] / 2], half);
    }
}
