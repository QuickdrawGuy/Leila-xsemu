use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::scratch::{self, Key, Pool, REST};

const GROUP: u32 = 8;
const VIEWS: u32 = 2;
const NON_NEGATIVE: u32 = 1;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=1))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    uint flags;
};
Texture2D<float4> source_in : register(t0);
RWTexture2D<float4> clean_out : register(u0);

float clean(float v, bool non_negative) {
    if (!isfinite(v)) {
        return 0.0;
    }
    return non_negative ? max(v, 0.0) : v;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    bool non_negative = (flags & 1u) != 0u;
    float4 v = source_in[id.xy];
    clean_out[id.xy] = float4(clean(v.x, non_negative), clean(v.y, non_negative),
                              clean(v.z, non_negative), clean(v.w, non_negative));
}
"#;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Color = 0,
    Vectors = 1,
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DLSS_SANITIZE");
        if on {
            tracing::info!("DLSS: non-finite colour and motion vectors are cleaned before DLSS and RR (LEILA_DLSS_SANITIZE=1)");
        }
        on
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
            tracing::warn!("DLSS: input cleaning pass failed, inputs are bound as they are: {why}");
            None
        }
    })
    .as_ref()
}

static POOL: Pool = Pool::new(VIEWS);

pub(super) fn release() {
    POOL.release();
}

fn float_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_FLOAT => DXGI_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        _ => return None,
    })
}

fn area(render: [u32; 2], source: [u32; 2]) -> [u32; 2] {
    [render[0].min(source[0]), render[1].min(source[1])]
}

struct Job<'a> {
    source: &'a ID3D12Resource,
    entry: std::sync::Arc<scratch::Entry>,
    format: DXGI_FORMAT,
    words: [u32; 3],
}

fn plan<'a>(pool: &Pool, device: &ID3D12Device, input: &'a *mut c_void, kind: Kind, render: [u32; 2]) -> Option<Job<'a>> {
    if render[0] == 0 || render[1] == 0 {
        return None;
    }
    let source = unsafe { ID3D12Resource::from_raw_borrowed(input) }?;
    let desc = unsafe { source.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || desc.Width == 0
        || desc.Width > u64::from(u32::MAX)
        || desc.Height == 0
        || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return None;
    }
    let format = float_format(desc.Format)?;
    let size = [desc.Width as u32, desc.Height];
    let entry = pool.acquire(device, Key { kind: kind as u32, format, size })?;
    let [width, height] = area(render, size);
    let words = [width, height, if kind == Kind::Color { NON_NEGATIVE } else { 0 }];
    Some(Job { source, entry, format, words })
}

unsafe fn dispatch_into(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, pass: &Pass, jobs: &[&Job<'_>]) {
    let ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let to_ua: Vec<_> = jobs.iter().map(|j| crate::host::transition(&j.entry.texture, REST, ua)).collect();
    let to_rest: Vec<_> = jobs.iter().map(|j| crate::host::transition(&j.entry.texture, ua, REST)).collect();
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        list.ResourceBarrier(&to_ua);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        for job in jobs {
            let heap = &job.entry.heap;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateShaderResourceView(job.source, Some(&scratch::srv(job.format)), cpu);
            let uav = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step };
            device.CreateUnorderedAccessView(&job.entry.texture, None::<&ID3D12Resource>, Some(&scratch::uav(job.format)), uav);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRoot32BitConstants(0, job.words.len() as u32, job.words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(job.words[0].div_ceil(GROUP), job.words[1].div_ceil(GROUP), 1);
        }
        list.ResourceBarrier(&to_rest);
    }
}

pub(super) fn when<T>(on: bool, record: impl FnOnce() -> (Option<T>, Option<T>)) -> (Option<T>, Option<T>) {
    if on { record() } else { (None, None) }
}

pub(super) fn record_pair(
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    color: *mut c_void,
    color_render: [u32; 2],
    vectors: *mut c_void,
    vector_render: [u32; 2],
) -> (Option<ID3D12Resource>, Option<ID3D12Resource>) {
    let Some(host) = crate::host::host() else { return (None, None) };
    let device = &host.device;
    let Some(pass) = pass(device) else { return (None, None) };
    let jobs = [
        plan(&POOL, device, &color, Kind::Color, color_render),
        plan(&POOL, device, &vectors, Kind::Vectors, vector_render),
    ];
    let planned: Vec<&Job> = jobs.iter().flatten().collect();
    if planned.is_empty() {
        return (None, None);
    }
    for job in &planned {
        list.private_use(&job.entry.texture, true);
    }
    crate::cardzones::own(list, "layer: DLSS input cleaning");
    list.flush_pending_barriers();
    unsafe { dispatch_into(device, &list.list, pass, &planned) };
    state.after_foreign(list);
    let done = |job: Option<Job>| {
        job.map(|job| {
            let out = job.entry.texture.clone();
            list.hold(Box::new(job.entry));
            out
        })
    };
    let [color_job, vector_job] = jobs;
    (done(color_job), done(vector_job))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_shader_compiles() {
        crate::host::compile(SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .unwrap_or_else(|e| panic!("sanitize compile failed: {e}"));
    }

    #[test]
    fn off_records_nothing() {
        let (color, vectors) = when::<u32>(false, || panic!("recorded while off"));
        assert_eq!((color, vectors), (None, None));
        assert_eq!(when(true, || (Some(1), None)), (Some(1), None));
    }

    #[test]
    fn only_float_formats_are_copied() {
        assert_eq!(float_format(DXGI_FORMAT_R11G11B10_FLOAT), Some(DXGI_FORMAT_R11G11B10_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(float_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(float_format(DXGI_FORMAT_R10G10B10A2_UNORM), None);
    }

    #[test]
    fn the_area_stays_inside_the_source() {
        assert_eq!(area([2288, 960], [3440, 1440]), [2288, 960]);
        assert_eq!(area([4000, 2000], [3440, 1440]), [3440, 1440]);
    }

    #[test]
    fn non_finite_inputs_are_zeroed_on_d3d12() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_err() {
            return;
        }
        let device = device.unwrap();
        let pass = scratch::compile(&device, SOURCE).map(|(root, pso)| Pass { root, pso }).expect("sanitize PSO");
        let pool = Pool::new(VIEWS);
        let format = DXGI_FORMAT_R32G32B32A32_FLOAT;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let mut b: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 1024,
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
            let mut source: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: 3,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut source,
                )
                .unwrap();
            let source = source.unwrap();
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let texels: [f32; 12] = [f32::NAN, -2.0, 1.5, f32::INFINITY, f32::NEG_INFINITY, 0.25, -0.5, 3.0, 7.0, 7.0, 7.0, 7.0];
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).unwrap();
            std::ptr::copy_nonoverlapping(texels.as_ptr(), ptr.cast::<f32>(), texels.len());
            upload.Unmap(0, None);
            let placed = |buffer: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: 3, Height: 1, Depth: 1, RowPitch: 256 },
                    },
                },
            };
            let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&whole(&source), 0, 0, 0, &placed(&upload), None);
            list.ResourceBarrier(&[crate::host::transition(&source, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
            let raw = source.as_raw();
            let color = plan(&pool, &device, &raw, Kind::Color, [2, 1]).expect("a float texture is cleaned");
            let vectors = plan(&pool, &device, &raw, Kind::Vectors, [2, 1]).expect("a float texture is cleaned");
            dispatch_into(&device, &list, &pass, &[&color, &vectors]);
            let readout = |job: &Job, at: u64| {
                list.ResourceBarrier(&[crate::host::transition(&job.entry.texture, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let mut to = placed(&readback);
                to.Anonymous.PlacedFootprint.Offset = at;
                list.CopyTextureRegion(&to, 0, 0, 0, &whole(&job.entry.texture), None);
            };
            readout(&color, 0);
            readout(&vectors, 512);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).unwrap();
            let got = |at: usize| std::slice::from_raw_parts(ptr.cast::<u8>().add(at).cast::<f32>(), 8).to_vec();
            assert_eq!(got(0), [0.0, 0.0, 1.5, 0.0, 0.0, 0.25, 0.0, 3.0], "colour: non-finite and negative go to 0");
            assert_eq!(got(512), [0.0, -2.0, 1.5, 0.0, 0.0, 0.25, -0.5, 3.0], "vectors keep their sign");
            readback.Unmap(0, None);
        }
    }
}
