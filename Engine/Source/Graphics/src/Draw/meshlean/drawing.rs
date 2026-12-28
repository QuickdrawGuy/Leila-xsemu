use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::steps::{buffer, reached, root};
use leila_shader::emit::lean::drawing::{BYTES, HALVES, programs};

const APART: f32 = 2e-5;

const SHAPES: [(&str, [[f32; 4]; 3]); 14] = [
    ("inside", [[-0.6, -0.7, 0.5, 1.0], [0.8, -0.5, 0.5, 1.0], [-0.3, 0.6, 0.5, 1.0]]),
    ("inside, at three depths", [[-0.7, -0.6, 0.4, 1.0], [2.4, -1.5, 0.9, 3.0], [-0.4, 1.2, 0.7, 2.0]]),
    ("small", [[0.02, 0.03, 0.5, 1.0], [0.36, 0.06, 0.6, 2.0], [0.05, 0.3, 0.5, 1.5]]),
    ("narrow", [[-0.9, -0.80, 0.5, 1.0], [1.7, 1.9, 0.5, 2.0], [-0.8, -0.86, 0.5, 1.0]]),
    ("far away beside near", [[-0.5, -0.5, 0.1, 1.0], [600.0, -300.0, 900.0, 1000.0], [-0.5, 0.7, 0.1, 1.0]]),
    ("over the edge", [[-0.5, -0.5, 0.5, 1.0], [4.5, -0.5, 0.5, 3.0], [-0.5, 1.7, 0.5, 1.0]]),
    ("over the whole picture", [[-1.0, -1.0, 0.5, 1.0], [9.0, -1.0, 0.5, 1.0], [-1.0, 9.0, 0.5, 3.0]]),
    ("far over the edge", [[-0.5, -0.5, 0.5, 1.0], [9000.0, -0.5, 0.5, 1.0], [-0.5, 20000.0, 0.5, 2.0]]),
    ("one corner before the near plane", [[-0.8, -0.8, 0.5, 1.0], [0.9, -0.7, -0.5, 1.0], [-0.6, 1.8, 0.5, 2.0]]),
    ("two corners before the near plane", [[-0.8, -0.8, 0.7, 1.0], [0.9, -0.7, -0.4, 1.0], [-0.6, 1.8, -0.3, 2.0]]),
    ("behind the far plane", [[-0.8, -0.8, 0.5, 1.0], [0.9, -0.7, 1.5, 1.0], [-0.6, 1.8, 1.2, 2.0]]),
    ("one corner behind the camera", [[-0.5, -0.5, 0.5, 1.0], [1.0, -0.5, -0.2, -0.5], [-0.5, 1.5, 0.5, 2.0]]),
    ("two corners behind the camera", [[-0.1, -0.2, 0.8, 1.0], [1.0, -0.5, -0.2, -0.5], [-0.5, 1.5, -0.1, -0.4]]),
    ("ground under the camera", [[-40.0, -1.0, 29.9, 30.0], [40.0, -1.0, 29.9, 30.0], [0.0, -1.0, -5.1, -5.0]]),
];
const ORDERS: [[usize; 3]; 6] = [[0, 1, 2], [1, 2, 0], [2, 0, 1], [0, 2, 1], [2, 1, 0], [1, 0, 2]];
const VALUES: [[u16; HALVES]; 4] = [
    [0x3c00, 0x3800, 0xbc00, 0x7bff, 0x0001, 0x3555],
    [0x3c00, 0x3801, 0x3c00, 0x0000, 0x0203, 0xb266],
    [0x3c00, 0x3803, 0x4248, 0xf000, 0x8010, 0x39a0],
    [0x3c00, 0x37ff, 0x0000, 0x6400, 0x0400, 0x2e66],
];

const SIDE: usize = 64;
const ACROSS: usize = 12;
const DRAWS: usize = SHAPES.len() * ORDERS.len();
const WIDTH: usize = ACROSS * SIDE;
const HEIGHT: usize = DRAWS.div_ceil(ACROSS) * SIDE;
const STEP: usize = 256;
const _: () = assert!(BYTES <= STEP && WIDTH * 16 % 256 == 0);
const NONE: f32 = -99.0;

fn corners(shape: usize) -> [[f32; 4]; 4] {
    let [a, b, c] = SHAPES[shape].1;
    [a, b, c, std::array::from_fn(|n| b[n] + c[n] - a[n])]
}

fn bytes(draw: usize) -> Vec<u8> {
    let order = ORDERS[draw % ORDERS.len()];
    let mut out: Vec<u8> = corners(draw / ORDERS.len()).as_flattened().iter().flat_map(|v| v.to_le_bytes()).collect();
    for corner in [[0, 1, 2], [3, 2, 1]] {
        let named = order.map(|n| corner[n] as u32);
        out.extend(named.iter().chain(&[0]).flat_map(|v| v.to_le_bytes()));
    }
    for values in VALUES {
        let words = values.iter().chain(&[0, 0]).map(|&h| u32::from(h) | 0xabcd_0000);
        out.extend(words.flat_map(u32::to_le_bytes));
    }
    out
}

fn half(h: u16) -> f32 {
    let (exponent, part) = (i32::from(h >> 10 & 31), f32::from(h & 0x3ff) / 1024.0);
    let v = if exponent == 0 { part * 2f32.powi(-14) } else { (1.0 + part) * 2f32.powi(exponent - 15) };
    if h >> 15 == 1 { -v } else { v }
}

type Picture = Vec<[f32; 4]>;

fn alike(plain: &[[f32; 4]], ours: &[[f32; 4]]) -> Result<(), String> {
    let most: [f32; HALVES] = std::array::from_fn(|n| VALUES.iter().map(|v| half(v[n]).abs()).fold(0.0, f32::max));
    let all = WIDTH * HEIGHT;
    for draw in 0..DRAWS {
        let (left, top) = (draw % ACROSS * SIDE, draw / ACROSS * SIDE);
        let of = || format!("{}, order {}", SHAPES[draw / ORDERS.len()].0, draw % ORDERS.len());
        let mut drawn = 0;
        for at in (0..SIDE * SIDE).map(|p| (top + p / SIDE) * WIDTH + left + p % SIDE) {
            let [a, b] = [plain, ours].map(|p| [p[at], p[all + at]]);
            let [there, here] = [a, b].map(|p| p[1][3] != NONE);
            if there != here {
                return Err(format!("{}: other pixels", of()));
            }
            if !there {
                continue;
            }
            drawn += 1;
            for n in 0..HALVES {
                let (x, y) = (a[n / 4][n % 4], b[n / 4][n % 4]);
                if !((x - y).abs() <= APART * most[n]) {
                    return Err(format!("{}: value {n} is {y}, not {x}", of()));
                }
            }
        }
        if drawn == 0 {
            return Err(format!("{}: nothing drawn", of()));
        }
    }
    Ok(())
}

pub(super) fn right(device: &ID3D12Device) -> windows::core::Result<Result<(), String>> {
    let [plain, ours] = draw(device)?;
    Ok(alike(&plain, &ours))
}

fn target(device: &ID3D12Device) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: WIDTH as u64,
        Height: HEIGHT as u32,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let clear = D3D12_CLEAR_VALUE { Format: desc.Format, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [NONE; 4] } };
    let mut made = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, Some(&clear), &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

fn draw(device: &ID3D12Device) -> windows::core::Result<[Picture; 2]> {
    let none = windows::core::Error::empty;
    let root = root(device)?;
    let make = |pairs| {
        let [mesh, pixel] = programs(pairs).ok_or_else(none)?;
        crate::pipeline::host::mesh_of_our_own(device, &root, &mesh, Some(&pixel))
    };
    let psos = [make(false)?, make(true)?];
    let size = 2 * WIDTH * HEIGHT;
    let from = buffer(device, D3D12_HEAP_TYPE_UPLOAD, (DRAWS * STEP) as u64, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    let back = buffer(device, D3D12_HEAP_TYPE_READBACK, 2 * 16 * size as u64, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let targets = [target(device)?, target(device)?];
    let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
    unsafe {
        let mut at = std::ptr::null_mut();
        from.Map(0, Some(&D3D12_RANGE::default()), Some(&mut at))?;
        for n in 0..DRAWS {
            let bytes = bytes(n);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast::<u8>().add(n * STEP), bytes.len().min(STEP));
        }
        from.Unmap(0, None);
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
        let list: ID3D12GraphicsCommandList6 = device.CreateCommandList(0, kind, &alloc, None)?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let views: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 2, ..Default::default() })?;
        let first = views.GetCPUDescriptorHandleForHeapStart();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let view = |n: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first.ptr + n * step };
        for (n, t) in targets.iter().enumerate() {
            device.CreateRenderTargetView(t, None, view(n));
        }
        let turn = |states: [D3D12_RESOURCE_STATES; 2]| {
            let barriers = targets.each_ref().map(|t| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(t),
                        Subresource: 0,
                        StateBefore: states[0],
                        StateAfter: states[1],
                    }),
                },
            });
            list.ResourceBarrier(&barriers);
        };
        const TARGET: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RENDER_TARGET;
        const SOURCE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
        for (way, pso) in psos.iter().enumerate() {
            if way > 0 {
                turn([SOURCE, TARGET]);
            }
            for n in 0..2 {
                list.ClearRenderTargetView(view(n), &[NONE; 4], None);
            }
            list.OMSetRenderTargets(2, Some(&first), true, None);
            list.SetPipelineState(pso);
            list.SetGraphicsRootSignature(&root);
            for n in 0..DRAWS {
                let (x, y) = (n % ACROSS * SIDE, n / ACROSS * SIDE);
                let side = SIDE as f32;
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x as f32, TopLeftY: y as f32, Width: side, Height: side, MinDepth: 0.0, MaxDepth: 1.0 }]);
                list.RSSetScissorRects(&[RECT { left: x as i32, top: y as i32, right: (x + SIDE) as i32, bottom: (y + SIDE) as i32 }]);
                list.SetGraphicsRootShaderResourceView(0, from.GetGPUVirtualAddress() + (n * STEP) as u64);
                list.DispatchMesh(1, 1, 1);
            }
            turn([TARGET, SOURCE]);
            for (n, t) in targets.iter().enumerate() {
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: ((2 * way + n) * 16 * WIDTH * HEIGHT) as u64,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: WIDTH as u32,
                        Height: HEIGHT as u32,
                        Depth: 1,
                        RowPitch: 16 * WIDTH as u32,
                    },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&back),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let of = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(t),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &of, None);
            }
        }
        list.Close()?;
        queue.ExecuteCommandLists(&[Some(list.cast()?)]);
        queue.Signal(&fence, 1)?;
        if !reached(&fence, 1) {
            std::mem::forget((psos, root, from, back, targets, views));
            std::mem::forget((queue, alloc, list, fence));
            return Err(none());
        }
        device.GetDeviceRemovedReason()?;
        let mut at = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at))?;
        let all = std::slice::from_raw_parts(at.cast::<[f32; 4]>(), 2 * size);
        let pictures = [all[..size].to_vec(), all[size..].to_vec()];
        back.Unmap(0, Some(&D3D12_RANGE::default()));
        Ok(pictures)
    }
}

#[cfg(test)]
pub(super) fn device(software: bool) -> ID3D12Device {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
    let mut device: Option<ID3D12Device> = None;
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
        let adapter: IDXGIAdapter = if software { factory.EnumWarpAdapter().unwrap() } else { factory.EnumAdapters(0).unwrap() };
        D3D12CreateDevice(&adapter, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
    }
    device.unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_are_read_as_the_card_reads_them() {
        assert_eq!([0x3c00, 0xbc00, 0x7bff, 0x0001, 0x3555].map(half), [1.0, -1.0, 65504.0, 5.960_464_5e-8, 0.333_251_95]);
        assert_eq!(bytes(0).len(), BYTES);
    }

    #[test]
    fn a_pixel_off_or_missing_says_no() {
        let whole = || vec![[1.0f32; 4]; 2 * WIDTH * HEIGHT];
        assert_eq!(alike(&whole(), &whole()), Ok(()));
        for bad in [1.0 + 1e-3, f32::NAN, f32::INFINITY] {
            let mut ours = whole();
            ours[WIDTH * HEIGHT - 1][2] = bad;
            let why = alike(&whole(), &ours).unwrap_err();
            assert!(why.contains(SHAPES[SHAPES.len() - 1].0), "{why}");
        }
        let mut less = whole();
        less[WIDTH * HEIGHT][3] = NONE;
        assert!(alike(&whole(), &less).unwrap_err().contains("other pixels"));
        let nothing = vec![[NONE; 4]; 2 * WIDTH * HEIGHT];
        assert!(alike(&nothing, &nothing).unwrap_err().contains("nothing drawn"));
    }

    #[test]
    #[ignore]
    fn this_card() {
        for software in [false, true] {
            let device = device(software);
            let since = std::time::Instant::now();
            let said = right(&device).unwrap();
            println!("software {software}, {} ms: {said:?}", since.elapsed().as_millis());
            let [plain, ours] = draw(&device).unwrap();
            for shape in 0..SHAPES.len() {
                let mut most = [0f32; HALVES];
                let mut drawn = 0;
                for draw in shape * ORDERS.len()..(shape + 1) * ORDERS.len() {
                    let (left, top) = (draw % ACROSS * SIDE, draw / ACROSS * SIDE);
                    for at in (0..SIDE * SIDE).map(|p| (top + p / SIDE) * WIDTH + left + p % SIDE) {
                        let [a, b] = [&plain, &ours].map(|p| [p[at], p[WIDTH * HEIGHT + at]]);
                        drawn += usize::from(a[1][3] != NONE);
                        for n in 0..HALVES {
                            let top = VALUES.iter().map(|v| half(v[n]).abs()).fold(0.0, f32::max);
                            let off = (a[n / 4][n % 4] - b[n / 4][n % 4]).abs() / top;
                            most[n] = if off.is_nan() { off } else { most[n].max(off) };
                        }
                    }
                }
                println!("{:38} {drawn:6} pixels, off {:?}", SHAPES[shape].0, most.map(|m| format!("{m:.1e}")));
            }
            assert_eq!(said.is_ok(), !software);
        }
    }
}
