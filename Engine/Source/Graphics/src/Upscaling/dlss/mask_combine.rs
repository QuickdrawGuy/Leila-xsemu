use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::scratch::{self, Key, Pool, REST};

const GROUP: u32 = 8;
const VIEWS: u32 = 3;
const TRANSPARENCY_ALPHA: u32 = 1;
const NO_REACTIVE: u32 = 2;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=1))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    uint flags;
};
Texture2D<float4> reactive_in : register(t0);
Texture2D<float4> transparency_in : register(t1);
RWTexture2D<unorm float> mask_out : register(u0);

float clean_mask(float v) {
    return isfinite(v) ? saturate(v) : 0.0;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float r = (flags & 2u) != 0u ? 0.0 : clean_mask(reactive_in[id.xy].x);
    float4 ts = transparency_in[id.xy];
    float t = clean_mask(ts.x);
    if ((flags & 1u) != 0u) {
        t = max(t, clean_mask(ts.w));
    }
    mask_out[id.xy] = max(r, t) >= 0.5 ? 1.0 : 0.0;
}
"#;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_RR_GLASS_MASK");
        if on {
            tracing::info!("Ray Reconstruction: the title's transparency mask joins its reactive mask (LEILA_RR_GLASS_MASK=1)");
        }
        on
    })
}

pub(super) fn wanted(on: bool, title_reactive: bool, title_mask: bool, luma_mask: bool) -> bool {
    on && title_reactive && (title_mask || !luma_mask)
}

pub(super) fn view_format(format: DXGI_FORMAT) -> Option<(DXGI_FORMAT, bool)> {
    Some(match format {
        DXGI_FORMAT_R8_TYPELESS | DXGI_FORMAT_R8_UNORM => (DXGI_FORMAT_R8_UNORM, false),
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_FLOAT => (DXGI_FORMAT_R16_FLOAT, false),
        DXGI_FORMAT_R16_UNORM => (DXGI_FORMAT_R16_UNORM, false),
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => (DXGI_FORMAT_R32_FLOAT, false),
        DXGI_FORMAT_R8G8_TYPELESS | DXGI_FORMAT_R8G8_UNORM => (DXGI_FORMAT_R8G8_UNORM, false),
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => (DXGI_FORMAT_R16G16_FLOAT, false),
        DXGI_FORMAT_R16G16_UNORM => (DXGI_FORMAT_R16G16_UNORM, false),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => (DXGI_FORMAT_R32G32_FLOAT, false),
        DXGI_FORMAT_R11G11B10_FLOAT => (DXGI_FORMAT_R11G11B10_FLOAT, false),
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            (DXGI_FORMAT_R8G8B8A8_UNORM, true)
        }
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
            (DXGI_FORMAT_B8G8R8A8_UNORM, true)
        }
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => (DXGI_FORMAT_R10G10B10A2_UNORM, true),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => (DXGI_FORMAT_R16G16B16A16_FLOAT, true),
        DXGI_FORMAT_R16G16B16A16_UNORM => (DXGI_FORMAT_R16G16B16A16_UNORM, true),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => (DXGI_FORMAT_R32G32B32A32_FLOAT, true),
        _ => return None,
    })
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static MADE: OnceLock<Option<Pass>> = OnceLock::new();
    MADE.get_or_init(|| match scratch::compile(device, SOURCE) {
        Ok((root, pso)) => Some(Pass { root, pso }),
        Err(why) => {
            tracing::warn!("Ray Reconstruction: glass mask pass failed, the reactive mask is bound as it is: {why}");
            None
        }
    })
    .as_ref()
}

static POOL: Pool = Pool::new(VIEWS);

pub(super) fn release() {
    POOL.release();
}

unsafe fn dispatch_into(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    pass: &Pass,
    heap: &ID3D12DescriptorHeap,
    reactive: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    transparency: (&ID3D12Resource, DXGI_FORMAT, bool),
    out: &ID3D12Resource,
    render: [u32; 2],
) {
    let flags = if transparency.2 { TRANSPARENCY_ALPHA } else { 0 } | if reactive.is_none() { NO_REACTIVE } else { 0 };
    let words = [render[0], render[1], flags];
    let (r, r_format) = reactive.unwrap_or((transparency.0, transparency.1));
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * step };
        device.CreateShaderResourceView(r, Some(&scratch::srv(r_format)), at(0));
        device.CreateShaderResourceView(transparency.0, Some(&scratch::srv(transparency.1)), at(1));
        device.CreateUnorderedAccessView(out, None::<&ID3D12Resource>, Some(&scratch::uav(DXGI_FORMAT_R8_UNORM)), at(2));
        let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        list.ResourceBarrier(&[crate::host::transition(out, REST, ua)]);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        list.Dispatch(render[0].div_ceil(GROUP), render[1].div_ceil(GROUP), 1);
        list.ResourceBarrier(&[crate::host::transition(out, ua, REST)]);
    }
}

pub(super) fn readable(texture: &ID3D12Resource, render: [u32; 2]) -> Option<(DXGI_FORMAT, bool)> {
    let d = unsafe { texture.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.SampleDesc.Count != 1
        || d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        || d.Width != u64::from(render[0])
        || d.Height != render[1]
    {
        return None;
    }
    view_format(d.Format)
}

pub(super) fn record(
    list: &crate::host::HostList,
    reactive: Option<&ID3D12Resource>,
    transparency: &ID3D12Resource,
    render: [u32; 2],
) -> Option<ID3D12Resource> {
    if render[0] == 0 || render[1] == 0 {
        return None;
    }
    let reactive = match reactive {
        Some(r) => Some((r, readable(r, render)?.0)),
        None => None,
    };
    let (t_format, alpha) = readable(transparency, render)?;
    let host = crate::host::host()?;
    let pass = pass(&host.device)?;
    let key = Key { kind: 0, format: DXGI_FORMAT_R8_UNORM, size: render };
    let entry = POOL.acquire(&host.device, key)?;
    list.private_use(&entry.texture, true);
    crate::cardzones::own(list, "layer: RR glass mask");
    list.flush_pending_barriers();
    unsafe {
        dispatch_into(&host.device, &list.list, pass, &entry.heap, reactive, (transparency, t_format, alpha), &entry.texture, render);
    }
    let out = entry.texture.clone();
    list.hold(Box::new(entry));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn mask_combiner_shader_compiles_and_maps_formats() {
        crate::host::compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("mask combiner compile failed: {e}"));
        assert_eq!(view_format(DXGI_FORMAT_R8_UNORM), Some((DXGI_FORMAT_R8_UNORM, false)));
        assert_eq!(view_format(DXGI_FORMAT_R8_TYPELESS), Some((DXGI_FORMAT_R8_UNORM, false)));
        assert_eq!(view_format(DXGI_FORMAT_R16_FLOAT), Some((DXGI_FORMAT_R16_FLOAT, false)));
        assert_eq!(view_format(DXGI_FORMAT_R8G8B8A8_TYPELESS), Some((DXGI_FORMAT_R8G8B8A8_UNORM, true)));
        assert_eq!(view_format(DXGI_FORMAT_UNKNOWN), None);
    }

    #[test]
    fn the_glass_mask_is_only_made_when_asked_for() {
        for title_reactive in [false, true] {
            for title_mask in [false, true] {
                for luma in [false, true] {
                    assert!(!wanted(false, title_reactive, title_mask, luma), "off combines nothing");
                    assert!(!wanted(true, false, title_mask, luma), "no title reactive mask in use");
                }
            }
        }
        assert!(wanted(true, true, true, false));
        assert!(wanted(true, true, true, true), "the title's mask replaces the fallback anyway");
        assert!(wanted(true, true, false, false), "transparency alone where nothing is bound");
        assert!(!wanted(true, true, false, true), "the brightness fallback is kept");
    }

    #[test]
    fn mask_combiner_writes_a_binary_mask_from_one_or_both_inputs_on_d3d12() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            return;
        }
        let device = device.unwrap();
        let pass = scratch::compile(&device, SOURCE).map(|(root, pso)| Pass { root, pso }).expect("mask combiner PSO");
        let pool = Pool::new(VIEWS);
        let key = Key { kind: 0, format: DXGI_FORMAT_R8_UNORM, size: [4, 1] };
        let outs: [_; 3] = std::array::from_fn(|_| pool.acquire(&device, key).expect("an entry"));
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let texture = |format: DXGI_FORMAT| -> ID3D12Resource {
                let mut t: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: 4,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut t,
                    )
                    .unwrap();
                t.unwrap()
            };
            let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let mut b: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 2048,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut b,
                    )
                    .unwrap();
                b.unwrap()
            };
            let reactive = texture(DXGI_FORMAT_R8_UNORM);
            let transparency = texture(DXGI_FORMAT_R8G8B8A8_UNORM);
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), 2048);
            bytes.fill(0);
            bytes[0..4].copy_from_slice(&[127, 200, 50, 128]);
            bytes[512..528].copy_from_slice(&[100, 0, 0, 0, 80, 0, 0, 40, 10, 0, 0, 180, 0, 0, 0, 0]);
            upload.Unmap(0, None);
            let placed = |buffer: &ID3D12Resource, offset: u64, format: DXGI_FORMAT| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: 4, Height: 1, Depth: 1, RowPitch: 256 },
                    },
                },
            };
            let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&whole(&reactive), 0, 0, 0, &placed(&upload, 0, DXGI_FORMAT_R8_UNORM), None);
            list.CopyTextureRegion(&whole(&transparency), 0, 0, 0, &placed(&upload, 512, DXGI_FORMAT_R8G8B8A8_UNORM), None);
            list.ResourceBarrier(&[
                crate::host::transition(&reactive, D3D12_RESOURCE_STATE_COPY_DEST, REST),
                crate::host::transition(&transparency, D3D12_RESOURCE_STATE_COPY_DEST, REST),
            ]);
            let r = Some((&reactive, DXGI_FORMAT_R8_UNORM));
            let t = (&transparency, DXGI_FORMAT_R8G8B8A8_UNORM, true);
            dispatch_into(&device, &list, &pass, &outs[0].heap, r, t, &outs[0].texture, [4, 1]);
            dispatch_into(&device, &list, &pass, &outs[1].heap, r, (&reactive, DXGI_FORMAT_R8_UNORM, false), &outs[1].texture, [4, 1]);
            dispatch_into(&device, &list, &pass, &outs[2].heap, None, t, &outs[2].texture, [4, 1]);
            for (row, out) in outs.iter().enumerate() {
                list.ResourceBarrier(&[crate::host::transition(&out.texture, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyTextureRegion(&placed(&readback, row as u64 * 512, DXGI_FORMAT_R8_UNORM), 0, 0, 0, &whole(&out.texture), None);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).unwrap();
            let got = std::slice::from_raw_parts(ptr.cast::<u8>(), 2048);
            assert_eq!(&got[0..4], &[0, 255, 255, 255], "max(reactive, transparency r/a) thresholded at 0.5");
            assert_eq!(&got[512..516], &[0, 255, 0, 255], "reactive alone is thresholded too");
            assert_eq!(&got[1024..1028], &[0, 0, 255, 0], "transparency alone keeps its alpha and is thresholded");
            readback.Unmap(0, None);
        }
    }
}
