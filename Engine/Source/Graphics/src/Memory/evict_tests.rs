use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use super::*;

#[test]
fn the_longest_unused_go_first_and_only_as_many_as_needed() {
    const MB: u64 = 1 << 20;
    let idle = vec![(9 << 32 | 300, 40 * MB, 0), (9 << 32 | 100, 40 * MB, 1), (9 << 32 | 200, 40 * MB, 2)];
    assert_eq!(choose(idle.clone(), 0), Vec::<usize>::new());
    assert_eq!(choose(idle.clone(), 1), vec![1]);
    assert_eq!(choose(idle.clone(), 41 * MB), vec![1, 2]);
    assert_eq!(choose(idle, 4096 * MB), vec![1, 2, 0]);
    let large = (0..5).map(|at| (at as u64, 128 * MB, at)).collect();
    assert_eq!(choose(large, 4096 * MB), vec![0, 1], "no more than one sweep's share");
}

#[test]
fn nothing_goes_out_before_the_card_is_nearly_full() {
    const MB: u64 = 1 << 20;
    let target = 7238 * MB - 7238 * MB / 16;
    assert_eq!(starts_at(7238 * MB, target) >> 20, 7011);
    assert_eq!(starts_at(MB, 0), MB / 2);
}

fn device() -> (ID3D12Device, IDXGIAdapter3) {
    let mut device: Option<ID3D12Device> = None;
    unsafe {
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12CreateDevice");
        let device = device.expect("device");
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("factory");
        let adapter = factory.EnumAdapterByLuid(device.GetAdapterLuid()).expect("adapter");
        (device, adapter)
    }
}

fn used(adapter: &IDXGIAdapter3) -> u64 {
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.expect("memory");
    info.CurrentUsage
}

fn committed(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let mut made = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.expect("resource");
    made.expect("resource")
}

fn buffer(bytes: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

fn run(device: &ID3D12Device, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).expect("queue");
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("list");
        record(&list);
        list.Close().expect("close");
        queue.ExecuteCommandLists(&[Some(list.cast().expect("list"))]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
        queue.Signal(&fence, 1).expect("signal");
        fence.SetEventOnCompletion(1, Default::default()).expect("wait");
        device.GetDeviceRemovedReason().expect("device kept");
    }
}

#[test]
#[ignore = "requires a hardware D3D12 adapter; run alone"]
fn putting_out_frees_the_cards_memory_and_keeps_the_contents() {
    const BYTES: u64 = 64 << 20;
    let (device, adapter) = device();
    let upload = committed(&device, D3D12_HEAP_TYPE_UPLOAD, &buffer(BYTES), D3D12_RESOURCE_STATE_GENERIC_READ);
    let back = committed(&device, D3D12_HEAP_TYPE_READBACK, &buffer(BYTES), D3D12_RESOURCE_STATE_COPY_DEST);
    let card = committed(&device, D3D12_HEAP_TYPE_DEFAULT, &buffer(BYTES), D3D12_RESOURCE_STATE_COMMON);
    let target = committed(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 3440,
            Height: 1440,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..buffer(0)
        },
        D3D12_RESOURCE_STATE_RENDER_TARGET,
    );
    let words = (BYTES / 4) as usize;
    let mapped = |r: &ID3D12Resource| {
        let mut at = std::ptr::null_mut();
        unsafe { r.Map(0, None, Some(&mut at)) }.expect("map");
        at.cast::<u32>()
    };
    let word = |i: usize| (i as u32).wrapping_mul(0x9e37_79b9) | 1;
    unsafe { std::slice::from_raw_parts_mut(mapped(&upload), words) }.iter_mut().enumerate().for_each(|(i, w)| *w = word(i));
    run(&device, |list| unsafe { list.CopyResource(&card, &upload) });

    let homes = [Home::new(card.cast().expect("pageable"), BYTES), Home::new(target.cast().expect("pageable"), 40 << 20)];
    let full = used(&adapter);
    assert!(!homes[0].put_out(&device, |_| false), "one used meanwhile stays");
    assert_eq!(used(&adapter), full);
    for h in &homes {
        assert!(h.put_out(&device, |_| true));
        assert!(!h.put_out(&device, |_| true), "only once");
    }
    let out = used(&adapter);
    assert!(full - out >= BYTES + (37 << 20), "the card's use fell from {full} to {out}");
    let began = std::time::Instant::now();
    for h in &homes {
        h.bring_back(&device);
        h.bring_back(&device);
    }
    println!("card use {} MB, {} MB with both out; both back in {} us", full >> 20, out >> 20, began.elapsed().as_micros());
    assert!(used(&adapter) >= full);
    run(&device, |list| unsafe {
        list.CopyResource(&back, &card);
        list.DiscardResource(&target, None);
    });
    let read = unsafe { std::slice::from_raw_parts(mapped(&back), words) };
    assert!(read.iter().enumerate().all(|(i, &w)| w == word(i)), "the contents survived");
}

#[test]
#[ignore = "requires a hardware D3D12 adapter; run alone"]
fn only_a_texture_wholly_in_no_layout_is_done_with() {
    use crate::barriers::{LAYOUT_COMMON, LAYOUT_UNDEFINED, WHOLE};
    let (device, _) = device();
    let texture = committed(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            MipLevels: 2,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..buffer(0)
        },
        D3D12_RESOURCE_STATE_COMMON,
    );
    let host = HostTexture::new_for_test(texture, LAYOUT_COMMON);
    assert!(!host.in_no_layout());
    host.stated([0; 6], LAYOUT_UNDEFINED);
    assert!(!host.in_no_layout(), "the other mip still holds contents");
    host.stated([1, 0, 0, 0, 0, 0], LAYOUT_UNDEFINED);
    assert!(host.in_no_layout());
    host.stated(WHOLE, LAYOUT_COMMON);
    assert!(!host.in_no_layout());
}
