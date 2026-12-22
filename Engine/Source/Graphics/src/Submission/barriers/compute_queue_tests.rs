use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

use super::*;

const SYNC_DRAW: u32 = 0x2;
const SYNC_PIXEL_SHADING: u32 = 0x10;
const SYNC_RENDER_TARGET: u32 = 0x40;
const SYNC_RAYTRACING: u32 = 0x100;
const SYNC_CLEAR_UAV: u32 = 0x8000;
const SYNC_BUILD_RTAS: u32 = 0x80_0000;
const ACCESS_RENDER_TARGET: u32 = 0x8;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
const ACCESS_RTAS_READ: u32 = 0x4000;
const ACCESS_RTAS_WRITE: u32 = 0x8000;
const COMPUTE_COMMON: u32 = 24;

fn texture(sync: [u32; 2], access: [u32; 2], layout: [u32; 2]) -> Texture {
    Texture { sync, access, layout, resource: std::ptr::null_mut(), sub: WHOLE, flags: 0 }
}

#[test]
fn compute_globals_keep_their_order_and_never_order_nothing() {
    let g = for_compute_global(&Global {
        sync: [SYNC_BUILD_RTAS, SYNC_RAYTRACING | SYNC_CLEAR_UAV],
        access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ | ACCESS_UNORDERED_ACCESS],
    });
    assert_eq!(g.sync, [SYNC_BUILD_RTAS, SYNC_RAYTRACING | SYNC_CLEAR_UAV]);
    assert_eq!(g.access, [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ | ACCESS_UNORDERED_ACCESS]);
    let g = for_compute_global(&Global {
        sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING | SYNC_COMPUTE_SHADING],
        access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
    });
    assert_eq!(g.sync, [SYNC_ALL, SYNC_ALL]);
    assert_eq!(g.access, [ACCESS_COMMON, ACCESS_COMMON]);
    let g = for_compute_global(&Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_DRAW],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_RENDER_TARGET],
    });
    assert_eq!(g.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
    assert_eq!(g.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]);
    let same = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE] };
    let g = for_compute_global(&same);
    assert_eq!((g.sync, g.access), (same.sync, same.access));
}

#[test]
fn a_compute_list_takes_texture_barriers_only_in_layouts_it_names() {
    let fits = |s, a, l| fits_compute(&texture(s, a, l));
    assert!(!fits([SYNC_RENDER_TARGET, SYNC_COMPUTE_SHADING], [ACCESS_RENDER_TARGET, ACCESS_UNORDERED_ACCESS], [LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS]));
    assert!(!fits([SYNC_ALL_SHADING, SYNC_COPY], [ACCESS_SHADER_RESOURCE, ACCESS_COPY_DEST], [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_COPY_DEST]));
    assert!(!fits([SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [LAYOUT_COPY_DEST, 20]));
    assert!(!fits([SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON], [LAYOUT_DEPTH_STENCIL_READ, LAYOUT_COMMON]));
    assert!(!fits([SYNC_ALL, SYNC_COMPUTE_SHADING], [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS], [LAYOUT_UNORDERED_ACCESS, LAYOUT_COMMON]));
    assert!(fits([SYNC_ALL, SYNC_COMPUTE_SHADING], [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS], [LAYOUT_UNORDERED_ACCESS, COMPUTE_COMMON]));
    assert!(!fits([SYNC_ALL, SYNC_COPY], [ACCESS_DEPTH_STENCIL_READ, ACCESS_COPY_DEST], [LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST]));
    let b = texture(
        [SYNC_ALL_SHADING | SYNC_DEPTH_STENCIL, SYNC_COPY],
        [ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ, ACCESS_COPY_DEST],
        [LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST],
    );
    assert!(fits_compute(&b));
    let t = for_compute_texture(&b);
    assert_eq!(t.layout, b.layout);
    assert_eq!(t.sync, [SYNC_ALL, SYNC_COPY]);
    assert_eq!(t.access, [ACCESS_SHADER_RESOURCE, ACCESS_COPY_DEST]);
    let b = texture([SYNC_NONE, SYNC_COMPUTE_SHADING], [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS], [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS]);
    assert!(fits_compute(&b));
    let t = for_compute_texture(&b);
    assert_eq!((t.sync, t.access, t.layout), (b.sync, b.access, b.layout));
    for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, LAYOUT_COPY_DEST] {
        for access in [ACCESS_COMMON, ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS, ACCESS_COPY_DEST] {
            let b = texture([SYNC_PIXEL_SHADING | SYNC_ALL_SHADING, SYNC_ALL], [access, ACCESS_COMMON], [layout, LAYOUT_COMMON]);
            if fits_compute(&b) {
                let t = for_compute_texture(&b);
                assert_ne!(t.sync[0], SYNC_NONE, "{layout} {access:#x}");
                assert_ne!(t.access[0], ACCESS_NO_ACCESS, "{layout} {access:#x}");
                assert_eq!(t.layout, b.layout);
            }
        }
    }
}

fn direct_holds(layout: u32) -> u32 {
    match layout {
        20 => ACCESS_UNORDERED_ACCESS,
        21 => ACCESS_SHADER_RESOURCE,
        22 => ACCESS_COPY_SOURCE,
        23 => ACCESS_COPY_DEST,
        _ => unreachable!(),
    }
}

#[test]
fn shared_layouts_hold_what_the_queues_own_did() {
    for layout in 20..=23 {
        let shared = shared_layout_if(true, layout);
        assert_eq!(compute_holds(shared), Some(direct_holds(layout)), "{layout} -> {shared}");
    }
    for layout in 25..=29 {
        let shared = shared_layout_if(true, layout);
        assert_ne!(shared, layout);
        assert_eq!(compute_holds(shared), compute_holds(layout), "{layout} -> {shared}");
    }
    for layout in [18, 19, LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNDEFINED] {
        assert_eq!(shared_layout_if(true, layout), layout);
    }
    assert_eq!(shared_layout_if(true, COMPUTE_COMMON), 18);
    assert_eq!(direct_access(18), compute_holds(COMPUTE_COMMON));
    for layout in (0..=31).chain([LAYOUT_UNDEFINED]) {
        assert_eq!(shared_layout_if(false, layout), layout);
    }
}

#[test]
fn async_compute_states_the_layouts_of_every_queue() {
    crate::host::alone_in_process::alone(
        module_path!(),
        "async_compute_states_the_layouts_of_every_queue",
        &[("LEILA_ASYNC_COMPUTE", "1"), ("LEILA_GPU_TIMING", "0"), ("LEILA_ONE_QUEUE", "0")],
        || {
            assert!(crate::queues::async_compute());
            assert_eq!(side(20, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false).0, LAYOUT_UNORDERED_ACCESS);
            assert_eq!(side(23, ACCESS_COPY_DEST, SYNC_COPY, false).0, LAYOUT_COPY_DEST);
            assert_eq!(side(29, ACCESS_COPY_DEST, SYNC_COPY, false).0, LAYOUT_COPY_DEST);
            let (layout, access, _) = side(21, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, false);
            assert_eq!((layout, access), (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE));
            assert_eq!(made_in(22, false), LAYOUT_COPY_SOURCE);
            assert_eq!(made_in(19, false), LAYOUT_DIRECT_GENERIC_READ);
            assert_eq!(made_in(COMPUTE_COMMON, false), 18);
            for dest in [26, 29] {
                assert!(written_layout(side(dest, ACCESS_COMMON, SYNC_ALL, false).0));
            }
            assert_eq!(side(20, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, true).0, LAYOUT_COMMON);
        },
    );
}

#[test]
fn without_async_compute_the_layouts_are_the_titles() {
    if crate::queues::async_compute() {
        return;
    }
    assert_eq!(side(20, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false).0, 20);
    assert_eq!(made_in(23, false), 23);
}

struct Gpu {
    device: ID3D12Device,
    info: ID3D12InfoQueue,
    texture: ID3D12Resource,
}

fn gpu() -> Gpu {
    unsafe {
        let mut debug: Option<ID3D12Debug> = None;
        D3D12GetDebugInterface(&mut debug).expect("the D3D12 debug layer (Graphics Tools)");
        debug.expect("debug interface").EnableDebugLayer();
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("a D3D12 device");
        let device = device.expect("device");
        let info: ID3D12InfoQueue = device.cast().expect("the debug layer's messages");
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 4,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut texture: Option<ID3D12Resource> = None;
        device
            .cast::<ID3D12Device10>()
            .expect("ID3D12Device10")
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut texture)
            .expect("a texture");
        Gpu { device, info, texture: texture.expect("texture") }
    }
}

impl Gpu {
    fn take_errors(&self) -> Vec<String> {
        unsafe {
            let mut out = Vec::new();
            for i in 0..self.info.GetNumStoredMessages() {
                let mut size = 0;
                if self.info.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if self.info.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        out.push(String::from_utf8_lossy(text).trim_end_matches('\0').to_owned());
                    }
                }
            }
            self.info.ClearStoredMessages();
            out
        }
    }

    fn errors(&self, kind: D3D12_COMMAND_LIST_TYPE, record: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Vec<String> {
        let _ = self.take_errors();
        let list = self.list(kind);
        record(&list.1);
        let closed = unsafe { list.1.Close() };
        let mut errors = self.take_errors();
        if let Err(e) = closed {
            errors.push(format!("Close: {e}"));
        }
        errors
    }

    fn list(&self, kind: D3D12_COMMAND_LIST_TYPE) -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList7) {
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind).expect("allocator");
            let list = self.device.CreateCommandList(0, kind, &allocator, None).expect("list");
            (allocator, list)
        }
    }

    fn queue(&self, kind: D3D12_COMMAND_LIST_TYPE) -> ID3D12CommandQueue {
        unsafe { self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }) }
            .expect("queue")
    }

    fn resource(&self) -> *mut core::ffi::c_void {
        self.texture.as_raw()
    }
}

#[test]
#[ignore = "needs a GPU and the D3D12 debug layer; enables the debug layer for the whole test process"]
fn a_compute_list_takes_the_barriers_that_fit_it() {
    let gpu = gpu();
    let resource = gpu.resource();
    let layouts = [
        LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE,
        LAYOUT_COPY_SOURCE, LAYOUT_COPY_DEST, 18, 19, 20, 21, 22, 23, COMPUTE_COMMON, 25, 26, 27, 28, 29,
    ];
    let accesses = [
        ACCESS_COMMON, ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE,
        ACCESS_SHADER_RESOURCE | ACCESS_DEPTH_STENCIL_READ, ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE,
        ACCESS_COPY_DEST, ACCESS_RENDER_TARGET,
    ];
    let (mut fit, mut unfit_errors) = (0, 0);
    for layout in layouts {
        for access in accesses {
            let b = Texture {
                resource,
                ..texture([SYNC_ALL_SHADING | SYNC_PIXEL_SHADING, SYNC_ALL], [access, ACCESS_COMMON], [layout, COMPUTE_COMMON])
            };
            if fits_compute(&b) {
                fit += 1;
                let t = for_compute_texture(&b);
                let e = gpu.errors(D3D12_COMMAND_LIST_TYPE_COMPUTE, |l| record_as_is(l, &[], &[t]));
                assert!(e.is_empty(), "layout {layout}, access {access:#x} fits but: {e:?}");
            } else {
                let e = gpu.errors(D3D12_COMMAND_LIST_TYPE_COMPUTE, |l| record_as_is(l, &[], &[b]));
                unfit_errors += usize::from(!e.is_empty());
            }
        }
    }
    println!("{fit} texture barriers fit a compute list; {unfit_errors} of those kept off it draw errors there as they are");
    assert!(fit > 10 && unfit_errors > 10, "the debug layer said little: is it on?");
    let globals = [
        Global { sync: [SYNC_PIXEL_SHADING | SYNC_DRAW, SYNC_COMPUTE_SHADING], access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS] },
        Global { sync: [SYNC_RENDER_TARGET, SYNC_ALL_SHADING], access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE] },
        Global { sync: [SYNC_COMPUTE_SHADING, SYNC_DRAW], access: [ACCESS_UNORDERED_ACCESS, ACCESS_RENDER_TARGET] },
        Global { sync: [SYNC_BUILD_RTAS, SYNC_RAYTRACING], access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ] },
        Global { sync: [SYNC_CLEAR_UAV, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS] },
        Global { sync: [SYNC_COPY, SYNC_EXECUTE_INDIRECT], access: [ACCESS_COPY_DEST, ACCESS_INDIRECT_ARGUMENT] },
        FULL,
    ];
    for g in &globals {
        let g = for_compute_global(g);
        let e = gpu.errors(D3D12_COMMAND_LIST_TYPE_COMPUTE, |l| record_as_is(l, &[g], &[]));
        assert!(e.is_empty(), "global {:?}/{:?}: {e:?}", g.sync, g.access);
    }
    for bit in (0..32).map(|b| 1u32 << b).filter(|b| COMPUTE_SYNC & b != 0 && *b != SYNC_SPLIT) {
        let access = match bit {
            SYNC_CLEAR_UAV => ACCESS_UNORDERED_ACCESS,
            SYNC_BUILD_RTAS | 0x100_0000 | 0x4000 => ACCESS_RTAS_READ,
            _ => ACCESS_COMMON,
        };
        let g = Global { sync: [bit, SYNC_ALL], access: [access, ACCESS_COMMON] };
        let e = gpu.errors(D3D12_COMMAND_LIST_TYPE_COMPUTE, |l| record_as_is(l, &[g], &[]));
        assert!(e.is_empty(), "sync {bit:#x} on a compute list: {e:?}");
    }
}

#[test]
#[ignore = "needs a GPU and the D3D12 debug layer; enables the debug layer for the whole test process"]
fn a_texture_handed_direct_compute_direct_in_shared_layouts() {
    let gpu = gpu();
    let resource = gpu.resource();
    let direct = gpu.queue(D3D12_COMMAND_LIST_TYPE_DIRECT);
    let compute = gpu.queue(D3D12_COMMAND_LIST_TYPE_COMPUTE);
    unsafe {
        let fence: ID3D12Fence = gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
        let rtv_heap: ID3D12DescriptorHeap = gpu
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
            .expect("rtv heap");
        let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&gpu.texture, None, rtv);
        let readback = |n: usize| -> Vec<ID3D12Resource> {
            (0..n)
                .map(|_| {
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256 * 4,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    };
                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                    let mut b: Option<ID3D12Resource> = None;
                    gpu.device
                        .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut b)
                        .expect("readback");
                    b.expect("readback")
                })
                .collect()
        };
        let backs = readback(2);
        let copy_out = |l: &ID3D12GraphicsCommandList7, into: &ID3D12Resource| {
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: 64, Height: 4, Depth: 1, RowPitch: 256 },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(into),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&gpu.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        };
        let t = |s, a, from, to| Texture { resource, ..texture(s, a, [from, to]) };
        let _ = gpu.take_errors();
        let a = gpu.list(D3D12_COMMAND_LIST_TYPE_DIRECT);
        record_as_is(&a.1, &[], &[t([SYNC_NONE, SYNC_RENDER_TARGET], [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET], LAYOUT_COMMON, LAYOUT_RENDER_TARGET)]);
        a.1.ClearRenderTargetView(rtv, &[1.0, 0.0, 0.0, 1.0], None);
        record_as_is(&a.1, &[], &[t([SYNC_RENDER_TARGET, SYNC_COPY], [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE], LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE)]);
        a.1.Close().expect("close a");
        direct.ExecuteCommandLists(&[Some(a.1.cast().unwrap())]);
        direct.Signal(&fence, 1).expect("signal 1");
        let b = gpu.list(D3D12_COMMAND_LIST_TYPE_COMPUTE);
        copy_out(&b.1, &backs[0]);
        let to_uav = t([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS], LAYOUT_COPY_SOURCE, LAYOUT_UNORDERED_ACCESS);
        let to_common = t([SYNC_COMPUTE_SHADING, SYNC_ALL], [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON], LAYOUT_UNORDERED_ACCESS, LAYOUT_COMMON);
        for barrier in [to_uav, to_common] {
            assert!(fits_compute(&barrier));
            record_as_is(&b.1, &[], &[for_compute_texture(&barrier)]);
        }
        b.1.Close().expect("close b");
        compute.Wait(&fence, 1).expect("wait 1");
        compute.ExecuteCommandLists(&[Some(b.1.cast().unwrap())]);
        compute.Signal(&fence, 2).expect("signal 2");
        let c = gpu.list(D3D12_COMMAND_LIST_TYPE_DIRECT);
        record_as_is(&c.1, &[], &[t([SYNC_ALL, SYNC_RENDER_TARGET], [ACCESS_COMMON, ACCESS_RENDER_TARGET], LAYOUT_COMMON, LAYOUT_RENDER_TARGET)]);
        c.1.ClearRenderTargetView(rtv, &[0.0, 1.0, 0.0, 1.0], None);
        record_as_is(&c.1, &[], &[t([SYNC_RENDER_TARGET, SYNC_COPY], [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE], LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE)]);
        copy_out(&c.1, &backs[1]);
        c.1.Close().expect("close c");
        direct.Wait(&fence, 2).expect("wait 2");
        direct.ExecuteCommandLists(&[Some(c.1.cast().unwrap())]);
        direct.Signal(&fence, 3).expect("signal 3");
        let event = windows::Win32::System::Threading::CreateEventW(None, false, false, None).expect("event");
        fence.SetEventOnCompletion(3, event).expect("event on 3");
        windows::Win32::System::Threading::WaitForSingleObject(event, 10_000);
        let _ = windows::Win32::Foundation::CloseHandle(event);
        assert_eq!(fence.GetCompletedValue(), 3, "the three lists ran");
        for (back, want) in backs.iter().zip([[255u8, 0, 0, 255], [0, 255, 0, 255]]) {
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).expect("map");
            let bytes = std::slice::from_raw_parts(at.cast::<u8>(), 256 * 4);
            for row in 0..4 {
                for px in bytes[row * 256..row * 256 + 256].chunks(4) {
                    assert_eq!(px, want, "row {row}");
                }
            }
            back.Unmap(0, None);
        }
        let errors = gpu.take_errors();
        assert!(errors.is_empty(), "debug layer: {errors:?}");
        println!("DIRECT -> COMPUTE -> DIRECT: red read on the compute queue, green on the direct one, no debug layer error");
    }
}

#[test]
fn split_end_and_mixed_common_batch_are_legal_on_the_destination_queue() {
    assert_eq!(complete_sync([SYNC_COPY, SYNC_SPLIT], true), None);
    let end = complete_sync([SYNC_SPLIT, SYNC_COMPUTE_SHADING], true).unwrap();
    assert_eq!(end, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
    let mut read = Read::default();
    read.textures.push(texture(end, [ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS],
        [LAYOUT_COPY_SOURCE, shared_layout_if(true, COMPUTE_COMMON)]));
    read.textures.push(texture([SYNC_ALL; 2], [ACCESS_COMMON, ACCESS_RENDER_TARGET],
        [LAYOUT_COMMON, LAYOUT_RENDER_TARGET]));
    assert!(!read.fits_compute());
    assert!(read.textures.iter().all(|b| valid_texture(b, false)));
    let mut bad = texture([SYNC_COPY; 2], [ACCESS_UNORDERED_ACCESS; 2], [LAYOUT_UNORDERED_ACCESS; 2]);
    assert!(!fits_compute(&bad));
    assert!(!valid_texture(&bad, false));
    bad.sync = [SYNC_COMPUTE_SHADING; 2];
    assert!(fits_compute(&bad));
    bad.layout[0] = COMPUTE_COMMON;
    assert!(!valid_texture(&bad, false));
    bad.layout[0] = LAYOUT_UNDEFINED;
    assert!(!fits_compute(&bad));
    assert!(!valid_scope(SYNC_ALL | SYNC_COPY, ACCESS_COPY_DEST, true));
    assert!(!valid_scope(SYNC_NONE, ACCESS_COPY_DEST, true));
}
