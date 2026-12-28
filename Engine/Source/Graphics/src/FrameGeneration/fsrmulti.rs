use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, ID3D12GraphicsCommandList,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use crate::ffx;
use crate::fsrfg::{Context, Frame};
use crate::mvfg::{Carried, Guides};

pub(crate) const MOST: u32 = 3;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FSR_MULTI");
        tracing::info!(on, "frame generation: FSR 4x, experimental (LEILA_FSR_MULTI)");
        on
    })
}

pub(crate) fn beside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FSR_MULTI_BESIDE");
        tracing::info!(on, "frame generation: FSR 4x on the compute queue (LEILA_FSR_MULTI_BESIDE)");
        on
    })
}

static OUT: AtomicBool = AtomicBool::new(false);

pub(crate) fn out() -> bool {
    OUT.load(Relaxed)
}

pub(crate) fn give_up(why: &str) {
    if !OUT.swap(true, Relaxed) {
        tracing::warn!("FSR frame generation: 4x cannot be made ({why}); 2x for the rest of the run");
    }
}

pub(crate) fn count(count: u32, most: u32) -> u32 {
    if count >= MOST && most >= MOST { MOST } else { count.min(1) }
}

type Axes = [[f32; 3]; 4];

fn halfway(a: &Axes, b: &Axes) -> Axes {
    let mut mid = [[0.0f32; 3]; 4];
    for (k, to) in mid.iter_mut().enumerate() {
        for (c, v) in to.iter_mut().enumerate() {
            *v = (a[k][c] + b[k][c]) * 0.5;
        }
        if k > 0 {
            let length = to.iter().map(|v| v * v).sum::<f32>().sqrt();
            *to = if length > 0.1 { to.map(|v| v / length) } else { b[k] };
        }
    }
    mid
}

pub(crate) struct Outer {
    second: Context,
    guides: Guides,
    last: Option<Axes>,
}

impl Outer {
    pub(crate) fn takes(vectors_jittered: bool, vectors_at_output: bool) -> bool {
        !vectors_jittered && !vectors_at_output
    }

    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2], flags: u32) -> Result<Outer, String> {
        let second = Context::make(ffx::Library::Amd, size, format, render, flags)?;
        Ok(Outer { second, guides: Guides::make(render)?, last: None })
    }

    pub(crate) fn memory(&self) -> u64 {
        self.second.memory + self.guides.memory
    }

    pub(crate) fn generate(
        &mut self,
        first: &Context,
        list: &ID3D12GraphicsCommandList,
        f: &Frame,
        depth_inverted: bool,
    ) -> Result<(), String> {
        let [early, middle, late] = f.outputs else {
            return Err(format!("{} outputs given, {MOST} taken", f.outputs.len()));
        };
        let real: Axes = [f.position, f.up, f.right, f.forward];
        let before = if f.reset { real } else { self.last.unwrap_or(real) };
        self.last = Some(real);
        let [position, up, right, forward] = halfway(&before, &real);
        first.generate(list, &Frame { outputs: std::slice::from_ref(middle), hudless: None, ..*f })?;
        self.guides.carry(
            list,
            &Carried {
                depth: f.depth,
                vectors: f.vectors,
                render: f.render,
                vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
                planes: f.planes,
                depth_inverted,
                t: 0.5,
            },
        )?;
        let (read, write) = (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        unsafe { list.ResourceBarrier(&[crate::host::transition(middle, write, read)]) };
        let made = self
            .second
            .generate(
                list,
                &Frame {
                    depth: &self.guides.depth,
                    vectors: &self.guides.vectors,
                    picture: middle,
                    outputs: std::slice::from_ref(early),
                    vectors_scale: [1.0, 1.0],
                    frame_ms: f.frame_ms * 0.5,
                    position,
                    up,
                    right,
                    forward,
                    hudless: None,
                    ..*f
                },
            )
            .and_then(|()| {
                self.second.generate(
                    list,
                    &Frame {
                        outputs: std::slice::from_ref(late),
                        vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 0.5 } else { v * 0.5 }),
                        frame_ms: f.frame_ms * 0.5,
                        reset: false,
                        hudless: None,
                        ..*f
                    },
                )
            });
        unsafe { list.ResourceBarrier(&[crate::host::transition(middle, read, write)]) };
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn the_count_is_one_or_three() {
        assert_eq!([0, 1, 2, 3, 4, 5].map(|n| count(n, MOST)), [0, 1, 1, 3, 3, 3]);
        assert_eq!([0, 1, 2, 3, 4, 5].map(|n| count(n, 1)), [0, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn the_camera_halfway_keeps_axes_of_unit_length() {
        let a = [[0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let b = [[2.0, 4.0, 6.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]];
        let mid = halfway(&a, &b);
        assert_eq!(mid[0], [1.0, 2.0, 3.0]);
        for axis in &mid[1..] {
            assert!((axis.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-5);
        }
        assert!((mid[3][0] + mid[3][1]).abs() < 1e-5);
        let turned = [[0.0; 3], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        assert_eq!(halfway(&a, &turned)[1], [0.0, 0.0, -1.0]);
    }

    const SIZE: [u32; 2] = [1920, 1080];
    const RENDER: [u32; 2] = [1280, 720];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    const NEAR: f32 = 0.1;

    fn hash(x: i32, y: i32, s: u32) -> f32 {
        let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ s.wrapping_mul(0xC2B2_AE3D);
        h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
        h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
        ((h ^ (h >> 15)) & 0xffff) as f32 / 65535.0
    }

    fn noise(x: f32, y: f32, s: u32) -> f32 {
        let (ix, iy) = (x.floor(), y.floor());
        let ease = |t: f32| t * t * (3.0 - 2.0 * t);
        let (fx, fy) = (ease(x - ix), ease(y - iy));
        let (ix, iy) = (ix as i32, iy as i32);
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        mix(mix(hash(ix, iy, s), hash(ix + 1, iy, s), fx), mix(hash(ix, iy + 1, s), hash(ix + 1, iy + 1, s), fx), fy)
    }

    fn scene(x: f32, y: f32, t: f32) -> ([f32; 3], f32, [f32; 2]) {
        let layers: [([f32; 2], f32); 4] = [([21.0, 5.0], 60.0), ([32.0, 5.0], 12.0), ([-26.0, 9.0], 5.0), ([44.0, 6.0], 3.0)];
        let at = |k: usize| (x - layers[k].0[0] * t, y - layers[k].0[1] * t);
        let hit = [3usize, 2, 1].into_iter().find(|&k| {
            let (u, v) = at(k);
            match k {
                3 => u.rem_euclid(230.0) < 9.0 && v.rem_euclid(700.0) < 420.0,
                2 => (u.rem_euclid(640.0) - 320.0).hypot(v.rem_euclid(520.0) - 260.0) < 95.0,
                _ => u.rem_euclid(820.0) < 150.0,
            }
        });
        let k = hit.unwrap_or(0);
        let (u, v) = at(k);
        let s = k as u32 * 7;
        let detail = 0.45 * noise(u / 64.0, v / 64.0, s) + 0.35 * noise(u / 17.0, v / 17.0, s + 1) + 0.2 * noise(u / 5.0, v / 5.0, s + 2);
        let tint = [[0.5, 0.7, 0.9], [0.9, 0.7, 0.4], [0.9, 0.35, 0.3], [0.25, 0.3, 0.2]][k];
        (tint.map(|c: f32| (c * (0.35 + 0.9 * detail)).min(1.0)), layers[k].1, layers[k].0)
    }

    fn rows<T: Send + Clone + Default>(size: [u32; 2], f: impl Fn(u32, u32) -> T + Sync) -> Vec<T> {
        let width = size[0] as usize;
        let mut all = vec![T::default(); width * size[1] as usize];
        let next = std::sync::Mutex::new(all.chunks_mut(width).enumerate());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    loop {
                        let Some((y, row)) = next.lock().unwrap().next() else { break };
                        for (x, to) in row.iter_mut().enumerate() {
                            *to = f(x as u32, y as u32);
                        }
                    }
                });
            }
        });
        all
    }

    fn picture(t: f32) -> Vec<[u8; 4]> {
        rows(SIZE, |x, y| {
            let mut sum = [0.0f32; 3];
            for (dx, dy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let colour = scene(x as f32 + dx, y as f32 + dy, t).0;
                for c in 0..3 {
                    sum[c] += colour[c] / 4.0;
                }
            }
            let to = |v: f32| (v * 255.0 + 0.5) as u8;
            [to(sum[0]), to(sum[1]), to(sum[2]), 255]
        })
    }

    fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: flags,
            ..Default::default()
        };
        make(device, D3D12_HEAP_TYPE_DEFAULT, &desc, state)
    }

    fn make(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made).unwrap() };
        made.unwrap()
    }

    fn buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        make(device, heap, &desc, state)
    }

    const PITCH: u64 = 256;

    fn placed(size: [u32; 2], format: DXGI_FORMAT, bytes: u32) -> D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        let row = u64::from(size[0] * bytes).next_multiple_of(PITCH) as u32;
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size[0], Height: size[1], Depth: 1, RowPitch: row },
        }
    }

    fn copy(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, buffer: &ID3D12Resource, foot: D3D12_PLACED_SUBRESOURCE_FOOTPRINT, up: bool) {
        let image = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let rows = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(buffer.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: foot },
        };
        let (to, from) = if up { (&image, &rows) } else { (&rows, &image) };
        unsafe { list.CopyTextureRegion(to, 0, 0, 0, from, None) };
    }

    fn write<T: Copy>(buffer: &ID3D12Resource, foot: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, from: &[T]) {
        let width = foot.Footprint.Width as usize;
        let mut to = std::ptr::null_mut();
        unsafe {
            buffer.Map(0, None, Some(&mut to)).unwrap();
            for (y, row) in from.chunks(width).enumerate() {
                std::ptr::copy_nonoverlapping(row.as_ptr().cast::<u8>(), to.cast::<u8>().add(y * foot.Footprint.RowPitch as usize), std::mem::size_of_val(row));
            }
            buffer.Unmap(0, None);
        }
    }

    fn read(buffer: &ID3D12Resource, foot: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> Vec<[u8; 4]> {
        let (width, height) = (foot.Footprint.Width as usize, foot.Footprint.Height as usize);
        let mut from = std::ptr::null_mut();
        let mut all = vec![[0u8; 4]; width * height];
        unsafe {
            buffer.Map(0, None, Some(&mut from)).unwrap();
            for (y, row) in all.chunks_mut(width).enumerate() {
                std::ptr::copy_nonoverlapping(from.cast::<u8>().add(y * foot.Footprint.RowPitch as usize), row.as_mut_ptr().cast(), width * 4);
            }
            buffer.Unmap(0, None);
        }
        all
    }

    fn db(made: &[[u8; 4]], truth: &[[u8; 4]], only: Option<&[bool]>) -> f64 {
        let (mut sum, mut n) = (0.0f64, 0u64);
        for (i, (a, b)) in made.iter().zip(truth).enumerate() {
            if only.is_none_or(|o| o[i]) {
                sum += (0..3).map(|c| f64::from(i32::from(a[c]) - i32::from(b[c])).powi(2)).sum::<f64>();
                n += 3;
            }
        }
        10.0 * (255.0f64 * 255.0 / (sum / n.max(1) as f64).max(1e-9)).log10()
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter and AMD's runtime (LEILA_FSR_PATH)"]
    fn four_times_against_the_truth() {
        const FRAMES: usize = 18;
        const WARM: usize = 12;
        let host = crate::host::host().expect("a D3D12 device");
        let device = &host.device;
        ffx::prepare(ffx::Library::Amd).expect("AMD's runtime");
        let flags = crate::fsrfg::flags(true, false, false, FORMAT);
        let first = Context::make(ffx::Library::Amd, SIZE, FORMAT, RENDER, flags).expect("a context");
        let mut outer = Outer::make(SIZE, FORMAT, RENDER, flags).expect("a second context");
        let moved = crate::mvfg::Context::make(SIZE, FORMAT, RENDER).expect("MVFG");
        println!("FSR {}: first {} MB, for 4x {} MB more", first.provider, first.memory >> 20, outer.memory() >> 20);
        let (none, unordered) = (D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let (reading, writing) = (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let real = texture(device, SIZE, FORMAT, none, reading);
        let depth = texture(device, RENDER, DXGI_FORMAT_R32_FLOAT, none, reading);
        let vectors = texture(device, RENDER, DXGI_FORMAT_R16G16_FLOAT, none, reading);
        let outputs: Vec<_> = (0..6).map(|_| texture(device, SIZE, FORMAT, unordered, writing)).collect();
        let feet = [placed(SIZE, FORMAT, 4), placed(RENDER, DXGI_FORMAT_R32_FLOAT, 4), placed(RENDER, DXGI_FORMAT_R16G16_FLOAT, 4)];
        let bytes = |f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| u64::from(f.Footprint.RowPitch * f.Footprint.Height);
        let ups = feet.map(|f| buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes(&f), D3D12_RESOURCE_STATE_GENERIC_READ));
        let backs: Vec<_> = (0..6).map(|_| buffer(device, D3D12_HEAP_TYPE_READBACK, bytes(&feet[0]), D3D12_RESOURCE_STATE_COPY_DEST)).collect();
        let times = buffer(device, D3D12_HEAP_TYPE_READBACK, 64, D3D12_RESOURCE_STATE_COPY_DEST);
        let (allocator, list, fence, stamps, tick) = unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut stamps: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 8, NodeMask: 0 }, &mut stamps).unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            (allocator, list, fence, stamps.unwrap(), queue.GetTimestampFrequency().unwrap() as f64)
        };
        let mut errors = vec![[[0.0f64; 2]; 3]; 4];
        let mut before = Vec::new();
        for n in 0..FRAMES {
            let t = n as f32;
            let now = picture(t);
            let ratio = SIZE[0] as f32 / RENDER[0] as f32;
            let point = |x: u32, y: u32| scene((x as f32 + 0.5) * ratio, (y as f32 + 0.5) * ratio, t);
            write(&ups[0], &feet[0], &now);
            write(&ups[1], &feet[1], &rows(RENDER, |x, y| NEAR / point(x, y).1));
            write(&ups[2], &feet[2], &rows(RENDER, |x, y| point(x, y).2.map(|v| half(-v / ratio))));
            let f = Frame {
                swap_chain: std::ptr::null_mut(),
                depth: &depth,
                vectors: &vectors,
                picture: &real,
                outputs: &outputs[..3],
                size: SIZE,
                format: FORMAT,
                render: RENDER,
                jitter: [0.0; 2],
                vectors_scale: [1.0; 2],
                planes: [f32::MAX, NEAR],
                fov: 0.9,
                frame_ms: 40.0,
                reset: n == 0,
                position: [t * 0.1, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 0.0, 1.0],
                hudless: None,
            };
            unsafe {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                let ours = [&real, &depth, &vectors];
                list.ResourceBarrier(&ours.map(|r| crate::host::transition(r, reading, D3D12_RESOURCE_STATE_COPY_DEST)));
                for k in 0..3 {
                    copy(&list, ours[k], &ups[k], feet[k], true);
                }
                list.ResourceBarrier(&ours.map(|r| crate::host::transition(r, D3D12_RESOURCE_STATE_COPY_DEST, reading)));
                outer.generate(&first, &list, &f, true).unwrap();
                let m = crate::mvfg::Frame {
                    depth: &depth,
                    vectors: &vectors,
                    picture: &real,
                    outputs: &outputs[3..],
                    size: SIZE,
                    format: FORMAT,
                    render: RENDER,
                    vectors_scale: [1.0; 2],
                    planes: f.planes,
                    depth_inverted: true,
                    reset: n == 0,
                };
                moved.generate(&list, &m).unwrap();
                for (out, back) in outputs.iter().zip(&backs) {
                    list.ResourceBarrier(&[crate::host::transition(out, writing, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    copy(&list, out, back, feet[0], false);
                    list.ResourceBarrier(&[crate::host::transition(out, D3D12_RESOURCE_STATE_COPY_SOURCE, writing)]);
                }
                list.Close().unwrap();
                host.run_own(&list, &fence, n as u64 + 1).unwrap();
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while fence.GetCompletedValue() < n as u64 + 1 {
                    assert!(std::time::Instant::now() < until, "the list did not run");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            if n >= WARM {
                let made: Vec<_> = backs.iter().map(|b| read(b, &feet[0])).collect();
                for place in 0..3 {
                    let when = t - 1.0 + (place as f32 + 1.0) / 4.0;
                    let truth = picture(when);
                    let edge = rows(SIZE, |x, y| {
                        let (x, y) = (x as f32, y as f32);
                        let here = scene(x, y, when).1;
                        [(-40.0, 0.0), (40.0, 0.0), (0.0, -10.0), (0.0, 10.0)].iter().any(|(dx, dy)| scene(x + dx, y + dy, when).1 != here)
                    });
                    let nearest = if place == 2 { &now } else { &before };
                    let blend: Vec<[u8; 4]> = now
                        .iter()
                        .zip(&before)
                        .map(|(a, b): (&[u8; 4], &[u8; 4])| std::array::from_fn(|c| ((u16::from(a[c]) + u16::from(b[c])) / 2) as u8))
                        .collect();
                    for (k, m) in [&made[place], &made[place + 3], nearest, &blend].into_iter().enumerate() {
                        errors[k][place][0] += db(m, &truth, None) / (FRAMES - WARM) as f64;
                        errors[k][place][1] += db(m, &truth, Some(&edge)) / (FRAMES - WARM) as f64;
                    }
                    if n + 1 == FRAMES && let Ok(folder) = std::env::var("LEILA_TEST_OUT") {
                        for (name, m) in [("fsr", &made[place]), ("mvfg", &made[place + 3]), ("truth", &truth)] {
                            let raw: Vec<u8> = m.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                            let head = format!("P6\n{} {}\n255\n", SIZE[0], SIZE[1]).into_bytes();
                            std::fs::write(format!("{folder}/{name}-{place}.ppm"), [head, raw].concat()).unwrap();
                        }
                    }
                }
            }
            before = now;
        }
        if let Ok(said) = windows::core::Interface::cast::<ID3D12InfoQueue>(device) {
            let mut wrong = 0;
            unsafe {
                for i in 0..said.GetNumStoredMessages() {
                    let mut length = 0;
                    let _ = said.GetMessage(i, None, &mut length);
                    let mut held = vec![0u64; length.div_ceil(8)];
                    let message = held.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if said.GetMessage(i, Some(message), &mut length).is_err() {
                        continue;
                    }
                    let m = &*message;
                    if m.Severity == D3D12_MESSAGE_SEVERITY_ERROR || m.Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION {
                        wrong += 1;
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                        println!("debug layer: {}", String::from_utf8_lossy(text));
                    }
                }
            }
            println!("debug layer: on, {wrong} errors");
            assert_eq!(wrong, 0);
        }
        const RUNS: usize = 400;
        let mut spent = vec![Vec::new(); 4];
        for n in 0..RUNS {
            let f = Frame {
                swap_chain: std::ptr::null_mut(),
                depth: &depth,
                vectors: &vectors,
                picture: &real,
                outputs: &outputs[..3],
                size: SIZE,
                format: FORMAT,
                render: RENDER,
                jitter: [0.0; 2],
                vectors_scale: [1.0; 2],
                planes: [f32::MAX, NEAR],
                fov: 0.9,
                frame_ms: 40.0,
                reset: false,
                position: [0.0; 3],
                up: [0.0, 1.0, 0.0],
                right: [1.0, 0.0, 0.0],
                forward: [0.0, 0.0, 1.0],
                hudless: None,
            };
            let m = |count: usize| crate::mvfg::Frame {
                depth: &depth,
                vectors: &vectors,
                picture: &real,
                outputs: &outputs[3..3 + count],
                size: SIZE,
                format: FORMAT,
                render: RENDER,
                vectors_scale: [1.0; 2],
                planes: f.planes,
                depth_inverted: true,
                reset: false,
            };
            let value = (FRAMES + n) as u64 + 1;
            let s = unsafe {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                let stamp = |k| list.EndQuery(&stamps, D3D12_QUERY_TYPE_TIMESTAMP, k);
                stamp(0);
                first.generate(&list, &Frame { outputs: &outputs[1..2], ..f }).unwrap();
                stamp(1);
                outer.generate(&first, &list, &f, true).unwrap();
                stamp(2);
                moved.generate(&list, &m(1)).unwrap();
                stamp(3);
                moved.generate(&list, &m(3)).unwrap();
                stamp(4);
                list.ResolveQueryData(&stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 5, &times, 0);
                list.Close().unwrap();
                host.run_own(&list, &fence, value).unwrap();
                while fence.GetCompletedValue() < value {
                    std::hint::spin_loop();
                }
                let mut at = std::ptr::null_mut();
                times.Map(0, None, Some(&mut at)).unwrap();
                let s = std::slice::from_raw_parts(at.cast::<u64>(), 5).to_vec();
                times.Unmap(0, None);
                s
            };
            if n >= RUNS / 2 {
                for k in 0..4 {
                    spent[k].push((s[k + 1] - s[k]) as f64 / tick * 1000.0);
                }
            }
        }
        for (name, all) in ["FSR 2x", "FSR 4x", "MVFG 2x", "MVFG 4x"].iter().zip(&mut spent) {
            all.sort_by(f64::total_cmp);
            println!("card, {name}: {:.2} ms (least {:.2}, most {:.2})", all[all.len() / 2], all[0], all[all.len() - 1]);
        }
        for (name, e) in ["FSR", "MVFG", "nearest real picture", "blend"].iter().zip(&errors) {
            println!("{name}: all / edges in dB at 1/4 {:.2} / {:.2}, 2/4 {:.2} / {:.2}, 3/4 {:.2} / {:.2}", e[0][0], e[0][1], e[1][0], e[1][1], e[2][0], e[2][1]);
        }
        for place in 0..3 {
            assert!(errors[0][place][0] > errors[2][place][0] + 3.0, "place {place}: no better than showing a real picture again");
        }
    }

    fn half(v: f32) -> u16 {
        if v == 0.0 {
            return 0;
        }
        let bits = v.to_bits();
        let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        assert!((1..31).contains(&exponent));
        ((bits >> 16) & 0x8000) as u16 | (exponent as u16) << 10 | ((bits >> 13) & 0x3ff) as u16
    }
}
