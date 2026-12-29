use super::*;
use crate::ray_regen::camera_of;
use windows::core::Interface;

mod recorded;

type V = [f32; 3];
fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul(a: V, k: f32) -> V {
    a.map(|c| c * k)
}
fn sub(a: V, b: V) -> V {
    add(a, mul(b, -1.0))
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn unit(a: V) -> V {
    mul(a, 1.0 / dot(a, a).sqrt().max(1e-12))
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn hash(x: u32, y: u32, z: u32, w: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9e37_79b1)
        ^ y.wrapping_mul(0x85eb_ca77)
        ^ z.wrapping_mul(0xc2b2_ae3d)
        ^ w.wrapping_mul(0x27d4_eb2f);
    h = (h ^ (h >> 15)).wrapping_mul(0x85eb_ca77);
    h = (h ^ (h >> 13)).wrapping_mul(0xc2b2_ae3d);
    h ^ (h >> 16)
}
fn random(x: u32, y: u32, z: u32, w: u32) -> f32 {
    (hash(x, y, z, w) >> 8) as f32 / 16_777_216.0
}

#[derive(Clone, Copy)]
struct Scene {
    camera: Camera,
    car: f32,
}

const FPS: f32 = 19.0;

fn scene(kind: &str, frame: u32, aspect: f32) -> Scene {
    let t = frame as f32 / FPS;
    let (car, angle) = match kind {
        "drive" => (t * 15.0, 0.5),
        "turn" => (0.0, 0.2 + t),
        _ => (0.0, 0.5),
    };
    let eye = [6.0 * angle.sin(), 2.0, car + 6.0 * angle.cos()];
    let back = unit(sub(eye, [0.0, 0.7, car]));
    let right = unit(cross([0.0, 1.0, 0.0], back));
    let up = cross(back, right);
    let mut words = vec![0u32; ray_regen::CAMERA_BYTES / 4];
    let rows = [right, up, back];
    for r in 0..3 {
        for c in 0..3 {
            words[r * 4 + c] = rows[c][r].to_bits();
            words[32 + r * 4 + c] = rows[r][c].to_bits();
        }
        words[48 + r] = eye[r].to_bits();
    }
    for i in [15, 47] {
        words[i] = 1f32.to_bits();
    }
    let (near, far) = (0.1f32, 3000.0f32);
    for (i, v) in
        [(16, 2.0 / aspect), (21, 2.0), (26, near / (far - near)), (27, -1.0), (30, far * near / (far - near))]
    {
        words[i] = v.to_bits();
    }
    Scene { camera: camera_of(&words).unwrap(), car }
}

fn street(from: V, dir: V) -> (Option<f32>, V) {
    let mut best: Option<(f32, u8)> = None;
    let mut meet = |t: f32, what: u8| {
        if t > 1e-3 && best.is_none_or(|b| t < b.0) {
            best = Some((t, what));
        }
    };
    if dir[1] < -1e-4 {
        meet(-from[1] / dir[1], 0);
    }
    for side in [-14.0f32, 14.0] {
        if dir[0] * side > 0.0 {
            let t = (side - from[0]) / dir[0];
            let y = from[1] + t * dir[1];
            if y < 12.0 {
                meet(t, 1);
            }
        }
    }
    let Some((t, what)) = best else {
        let h = dir[1].max(0.0);
        return (None, [0.25 + 0.2 * h, 0.35 + 0.3 * h, 0.6 + 0.5 * h]);
    };
    let p = add(from, mul(dir, t));
    let c = if what == 0 {
        let line = p[0].abs() < 0.15 && p[2].rem_euclid(6.0) < 3.0;
        if line { [0.9; 3] } else { [0.08, 0.08, 0.09] }
    } else {
        let (u, v) = (p[2] / 3.0, p[1] / 3.0);
        let window = u.rem_euclid(1.0) > 0.35 && v.rem_euclid(1.0) > 0.35;
        let k = random((u.floor() as i32) as u32, (v.floor() as i32) as u32, u32::from(p[0] > 0.0), 7);
        match window {
            true if k > 0.7 => [9.0 * k, 6.0 * k, 3.0 * k],
            true => [0.05, 0.07, 0.1],
            false => [0.45, 0.3 + 0.2 * k, 0.25],
        }
    };
    (Some(t), c)
}

const HALF: V = [1.0, 0.75, 2.2];

fn surface(s: &Scene, uv: [f32; 2]) -> Option<(V, V, f32, bool)> {
    let p = &s.camera.projection;
    let w = &s.camera.to_world;
    let row = |k: usize| [w[k][0], w[k][1], w[k][2]];
    let d =
        unit(sub(add(mul(row(0), (uv[0] * 2.0 - 1.0) / p[0][0]), mul(row(1), (1.0 - uv[1] * 2.0) / p[1][1])), row(2)));
    let eye = s.camera.position();
    let centre = [0.0, 0.8, s.car];
    let scale = |v: V| [v[0] / HALF[0], v[1] / HALF[1], v[2] / HALF[2]];
    let (o, e) = (scale(sub(eye, centre)), scale(d));
    let (a, b, c) = (dot(e, e), dot(o, e), dot(o, o) - 1.0);
    let root = b * b - a * c;
    if root > 0.0 {
        let at = add(eye, mul(d, (-b - root.sqrt()) / a));
        return Some((at, unit(scale(scale(sub(at, centre)))), 0.18, true));
    }
    (d[1] < -1e-3).then(|| (add(eye, mul(d, -eye[1] / d[1])), [0.0, 1.0, 0.0], 0.45, false))
}

fn reflected(s: &Scene, at: V, n: V, roughness: f32, r: [f32; 2]) -> (Option<f32>, V) {
    let alpha = (roughness * roughness).max(0.03);
    let cos = ((1.0 - r[0]) / (1.0 + (alpha * alpha - 1.0) * r[0])).sqrt();
    let sin = (1.0 - cos * cos).max(0.0).sqrt();
    let turn = r[1] * std::f32::consts::TAU;
    let side = unit(cross(if n[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] }, n));
    let h = unit(add(mul(n, cos), add(mul(side, sin * turn.cos()), mul(cross(n, side), sin * turn.sin()))));
    let d = unit(sub(at, s.camera.position()));
    let mut out = sub(d, mul(h, 2.0 * dot(d, h)));
    if dot(out, n) < 0.02 {
        out = add(out, mul(n, 0.02 - 2.0 * dot(out, n).min(0.0)));
    }
    street(add(at, mul(n, 1e-3)), unit(out))
}

fn encode_normal(n: V) -> u32 {
    let s = n[0].abs() + n[1].abs() + n[2].abs();
    let (x, y) = (n[0] / s, n[1] / s);
    let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
    let e = if n[2] < 0.0 { [(1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y)] } else { [x, y] };
    let q = e.map(|v| (((v + 1.0) * 2047.5).round() as u32).min(4095));
    q[0] | (q[1] << 12)
}

fn seen_at(camera: &Camera, p: V) -> ([f32; 2], f32) {
    let m = &camera.to_view;
    let v: V = std::array::from_fn(|j| p[0] * m[0][j] + p[1] * m[1][j] + p[2] * m[2][j] + m[3][j]);
    let q = &camera.projection;
    ([v[0] * q[0][0] / -v[2] * 0.5 + 0.5, 0.5 - v[1] * q[1][1] / -v[2] * 0.5], v[2])
}

fn small(v: f32, bits: u32) -> u32 {
    let b = v.clamp(0.0, 64512.0).to_bits();
    let e = (b >> 23) as i32 - 127 + 15;
    if e <= 0 { 0 } else { ((e as u32) << bits) | ((b >> (23 - bits)) & ((1 << bits) - 1)) }
}
fn large(v: u32, bits: u32) -> f32 {
    let (e, m) = (v >> bits, v & ((1 << bits) - 1));
    let m = m as f32 / (1u32 << bits) as f32;
    if e == 0 { m * 2f32.powi(-14) } else { (1.0 + m) * 2f32.powi(e as i32 - 15) }
}
fn pack(c: V) -> u32 {
    small(c[0], 6) | small(c[1], 6) << 11 | small(c[2], 5) << 22
}
fn unpack(v: u32) -> V {
    [large(v & 0x7ff, 6), large((v >> 11) & 0x7ff, 6), large(v >> 22, 5)]
}

struct Frame {
    scene: Scene,
    hit: Vec<[f32; 2]>,
    radiance: Vec<u32>,
    mask: Vec<u32>,
    normals: Vec<u32>,
    depth: Vec<f32>,
    vectors: Vec<[f32; 2]>,
}

fn over(height: u32, work: impl Fn(u32) + Sync) {
    let next = AtomicU32::new(0);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let Some(y) = Some(next.fetch_add(1, Relaxed)).filter(|&y| y < height) {
                    work(y);
                }
            });
        }
    });
}

fn rows<T: Send + Clone>(size: [u32; 2], empty: T, work: impl Fn(u32, u32) -> T + Sync) -> Vec<T> {
    let out: Vec<Mutex<Vec<T>>> = (0..size[1]).map(|_| Mutex::new(Vec::new())).collect();
    over(size[1], |y| *out[y as usize].lock().unwrap() = (0..size[0]).map(|x| work(x, y)).collect());
    let mut all = Vec::with_capacity((size[0] * size[1]) as usize);
    for row in out {
        all.append(&mut row.into_inner().unwrap());
    }
    all.resize((size[0] * size[1]) as usize, empty);
    all
}

fn frame(kind: &str, index: u32, take: u32, size: [u32; 2], missing: f32) -> Frame {
    let dice = index + take * 1000;
    let full = size.map(|n| n * 2);
    let aspect = full[0] as f32 / full[1] as f32;
    let (now, was) = (scene(kind, index, aspect), scene(kind, index.max(1) - 1, aspect));
    let uv = |x: u32, y: u32| [(x as f32 + 0.5) / full[0] as f32, (y as f32 + 0.5) / full[1] as f32];
    let whole = rows(full, (0u32, 0f32, [0f32; 2]), |x, y| {
        let here = uv(x, y);
        let Some((p, n, r, car)) = surface(&now, here) else { return (0, 0.0, [0.0; 2]) };
        let z = seen_at(&now.camera, p).1;
        let q = &now.camera.projection;
        let there = seen_at(&was.camera, if car { [p[0], p[1], p[2] - now.car + was.car] } else { p }).0;
        (
            encode_normal(n) | ((r * 255.0).round() as u32) << 24,
            (z * q[2][2] + q[3][2]) / -z,
            [there[0] - here[0], there[1] - here[1]],
        )
    });
    let half = rows(size, (0u32, [0f32; 2], 0u32), |x, y| {
        let inside = hash(x, y, index, 1) & 3;
        let Some((p, n, r, _)) = surface(&now, uv(x * 2 + (inside & 1), y * 2 + (inside >> 1))) else {
            return (u32::MAX, [0.0; 2], 0);
        };
        if random(x, y, dice, 5) < missing {
            return (inside << 24 | 0x2000_0000, [0.0; 2], 0);
        }
        let (d, c) = reflected(&now, p, n, r, [random(x, y, dice, 2), random(x, y, dice, 3)]);
        (inside << 24, [d.unwrap_or(-1.0), 1.0], pack(c))
    });
    Frame {
        scene: now,
        hit: half.iter().map(|h| h.1).collect(),
        radiance: half.iter().map(|h| h.2).collect(),
        mask: half.iter().map(|h| h.0).collect(),
        normals: whole.iter().map(|w| w.0).collect(),
        depth: whole.iter().map(|w| w.1).collect(),
        vectors: whole.iter().map(|w| w.2).collect(),
    }
}

fn truth(f: &Frame, size: [u32; 2], rays: u32) -> Vec<V> {
    rows(size, [0.0; 3], |x, y| {
        let mask = f.mask[(y * size[0] + x) as usize];
        if mask == u32::MAX {
            return [0.0; 3];
        }
        let uv = [(x * 2 + (mask >> 24 & 1)) as f32 + 0.5, (y * 2 + (mask >> 25 & 1)) as f32 + 0.5];
        let Some((p, n, r, _)) = surface(&f.scene, [uv[0] / (size[0] * 2) as f32, uv[1] / (size[1] * 2) as f32]) else {
            return [0.0; 3];
        };
        let sum = (0..rays).fold([0.0; 3], |sum, k| {
            let c =
                reflected(&f.scene, p, n, r, [(k as f32 + random(x, y, k, 11)) / rays as f32, random(x, y, k, 12)]).1;
            add(sum, mul(c, 1.0 / (1.0 + light(c))))
        });
        let c = mul(sum, 1.0 / rays as f32);
        mul(c, 1.0 / (1.0 - light(c)))
    })
}

struct Resolve {
    colour: Vec<V>,
    frames: Vec<u32>,
}

fn light(c: V) -> f32 {
    c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722
}

fn resolve(was: &Resolve, input: &[V], f: &Frame, before: &Scene, size: [u32; 2]) -> Resolve {
    let at = |x: i32, y: i32| {
        (y.clamp(0, size[1] as i32 - 1) as u32 * size[0] + x.clamp(0, size[0] as i32 - 1) as u32) as usize
    };
    let tone = |c: V| mul(c, 1.0 / (1.0 + light(c)));
    let all = rows(size, ([0.0; 3], 0), |x, y| {
        let i = (y * size[0] + x) as usize;
        let mask = f.mask[i];
        if mask == u32::MAX {
            return ([0.0; 3], 0);
        }
        let (mut m1, mut m2, mut w) = ([0f32; 3], [0f32; 3], 0f32);
        for dy in -2..=2i32 {
            for dx in -2..=2i32 {
                let k = at(x as i32 + dx, y as i32 + dy);
                if f.mask[k] & 0x2000_0000 == 0 {
                    let c = tone(input[k]);
                    let g = 1.0 / (1.0 + 20.0 * (dx * dx + dy * dy) as f32);
                    m1 = add(m1, mul(c, g));
                    m2 = add(m2, mul([c[0] * c[0], c[1] * c[1], c[2] * c[2]], g));
                    w += g;
                }
            }
        }
        m1 = mul(m1, 1.0 / w.max(1e-6));
        let spread: V = std::array::from_fn(|k| (m2[k] / w.max(1e-6) - m1[k] * m1[k]).max(0.0).sqrt());
        let now = if mask & 0x2000_0000 == 0 { tone(input[i]) } else { m1 };
        let uv = [(x as f32 + 0.5) / size[0] as f32, (y as f32 + 0.5) / size[1] as f32];
        let Some((p, n, _, car)) = surface(&f.scene, uv) else { return (now, 1) };
        let d = unit(sub(p, f.scene.camera.position()));
        let r = sub(d, mul(n, 2.0 * dot(d, n)));
        let t = street(add(p, mul(n, 1e-3)), unit(r)).0.unwrap_or(10_000.0);
        let step = if car { f.scene.car - before.car } else { 0.0 };
        let pw = sub(p, [0.0, 0.0, step]);
        let h = add(p, mul(r, t));
        let bend = if car {
            let side = |dx: f32, dy: f32| {
                surface(&f.scene, [uv[0] + dx / size[0] as f32, uv[1] + dy / size[1] as f32]).filter(|s| s.3)
            };
            let both = [(side(-1.5, 0.0), side(1.5, 0.0)), (side(0.0, -1.5), side(0.0, 1.5))];
            let bends = both.iter().filter_map(|(a, b)| a.zip(*b)).map(|(a, b)| {
                let dp = sub(b.0, a.0);
                dot(sub(b.1, a.1), dp) / dot(dp, dp).max(1e-8)
            });
            let n = bends.clone().count().max(1) as f32;
            bends.sum::<f32>() / n
        } else {
            0.0
        };
        let image = add(pw, mul(sub(sub(h, mul(n, 2.0 * dot(sub(h, pw), n))), pw), 1.0 / (1.0 + 2.0 * bend * t)));
        let there = seen_at(&before.camera, image).0;
        let (hx, hy) =
            ((there[0] * size[0] as f32 - 0.5).round() as i32, (there[1] * size[1] as f32 - 0.5).round() as i32);
        let inside = hx >= 0 && hy >= 0 && hx < size[0] as i32 && hy < size[1] as i32;
        let k = at(hx, hy);
        if !inside || was.frames[k] == 0 {
            return (now, 1);
        }
        let frames = (was.frames[k] + 1).min(7);
        let mut old = was.colour[k];
        let sigma = spread[1].max(1e-4);
        let trust = (2.0 - (old[1] - m1[1]).abs() / (2.0 * sigma)).clamp(0.0, 1.0);
        let moved = ((there[0] - uv[0]).powi(2) + (there[1] - uv[1]).powi(2)).sqrt();
        let free = (1.0 - 50.0 * moved).clamp(0.0, 1.0) * trust;
        for c in 0..3 {
            let held = old[c].clamp(m1[c] - 1.5 * spread[c], m1[c] + 1.5 * spread[c]);
            old[c] = held + (old[c] - held) * free;
        }
        let weight = (trust * (1.0 - 1.0 / f32::from(1u16 << (frames - 1)).min(31.0))).max(0.25);
        (add(now, mul(sub(old, now), weight)), frames)
    });
    Resolve { colour: all.iter().map(|a| a.0).collect(), frames: all.iter().map(|a| a.1).collect() }
}

struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    count: std::cell::Cell<u64>,
}

impl Card {
    fn new() -> Option<Card> {
        let mut device: Option<ID3D12Device> = None;
        unsafe {
            D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            let device = device?;
            let queue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .ok()?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
            let list = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            Some(Card { device, queue, allocator, list, fence, count: 0.into() })
        }
    }

    fn finish(&self) {
        unsafe {
            self.list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
            let n = self.count.get() + 1;
            self.count.set(n);
            self.queue.Signal(&self.fence, n).unwrap();
            while self.fence.GetCompletedValue() < n {
                std::thread::yield_now();
            }
            self.allocator.Reset().unwrap();
            self.list.Reset(&self.allocator, None).unwrap();
        }
    }

    fn buffer(&self, kind: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let mut b: Option<ID3D12Resource> = None;
        unsafe {
            self.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: bytes,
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
        }
        b.unwrap()
    }
}

struct Filled {
    texture: ID3D12Resource,
    upload: ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    texel: u32,
}

impl Filled {
    fn new(card: &Card, size: [u32; 2], format: DXGI_FORMAT, texel: u32) -> Filled {
        let pitch = (size[0] * texel).next_multiple_of(256);
        Filled {
            texture: texture(&card.device, size, format).unwrap(),
            upload: card.buffer(D3D12_HEAP_TYPE_UPLOAD, u64::from(pitch * size[1]), D3D12_RESOURCE_STATE_GENERIC_READ),
            size,
            format,
            texel,
        }
    }

    fn places(&self, buffer: &ID3D12Resource) -> [D3D12_TEXTURE_COPY_LOCATION; 2] {
        let pitch = (self.size[0] * self.texel).next_multiple_of(256);
        unsafe {
            [
                D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
                D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: self.format,
                                Width: self.size[0],
                                Height: self.size[1],
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                },
            ]
        }
    }

    fn fill<T: Copy>(&self, card: &Card, data: &[T]) {
        assert_eq!(size_of::<T>(), self.texel as usize);
        let pitch = (self.size[0] * self.texel).next_multiple_of(256) as usize;
        let mut to = std::ptr::null_mut();
        unsafe {
            self.upload.Map(0, None, Some(&mut to)).unwrap();
            for (y, row) in data.chunks_exact(self.size[0] as usize).enumerate() {
                std::ptr::copy_nonoverlapping(
                    row.as_ptr().cast::<u8>(),
                    to.cast::<u8>().add(y * pitch),
                    size_of_val(row),
                );
            }
            self.upload.Unmap(0, None);
            let [texture, buffer] = self.places(&self.upload);
            card.list.ResourceBarrier(&[transition(&self.texture, REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            card.list.CopyTextureRegion(&texture, 0, 0, 0, &buffer, None);
            card.list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
        }
    }

    fn read(&self, card: &Card, back: &ID3D12Resource) -> Vec<u32> {
        let pitch = (self.size[0] * self.texel).next_multiple_of(256) as usize;
        let mut from = std::ptr::null_mut();
        unsafe {
            let [texture, buffer] = self.places(back);
            card.list.ResourceBarrier(&[transition(&self.texture, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            card.list.CopyTextureRegion(&buffer, 0, 0, 0, &texture, None);
            card.list.ResourceBarrier(&[transition(&self.texture, D3D12_RESOURCE_STATE_COPY_SOURCE, REST)]);
            card.finish();
            back.Map(0, None, Some(&mut from)).unwrap();
            let mut all = Vec::with_capacity((self.size[0] * self.size[1]) as usize);
            for y in 0..self.size[1] as usize {
                all.extend_from_slice(std::slice::from_raw_parts(
                    from.cast::<u8>().add(y * pitch).cast::<u32>(),
                    self.size[0] as usize,
                ));
            }
            back.Unmap(0, None);
            all
        }
    }
}

struct Rig {
    card: Card,
    shared: Shared,
    textures: Textures,
    hit: Filled,
    radiance: Filled,
    mask: Filled,
    normals: Filled,
    depth: Filled,
    vectors: Filled,
    back: ID3D12Resource,
    stamps: ID3D12QueryHeap,
    ticks: ID3D12Resource,
    turn: std::cell::Cell<usize>,
}

impl Rig {
    fn new(size: [u32; 2]) -> Option<Rig> {
        let card = Card::new()?;
        let source =
            std::env::var("SMOOTH_HLSL").ok().map_or(SOURCE.to_owned(), |p| std::fs::read_to_string(p).unwrap());
        let shared = Shared::new(&card.device, &source).unwrap();
        let textures = Textures::new(&card.device, size).unwrap();
        let full = size.map(|n| n * 2);
        let mut stamps: Option<ID3D12QueryHeap> = None;
        unsafe {
            card.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 },
                &mut stamps,
            )
        }
        .unwrap();
        Some(Rig {
            shared,
            textures,
            hit: Filled::new(&card, size, DXGI_FORMAT_R32G32_FLOAT, 8),
            radiance: Filled::new(&card, size, DXGI_FORMAT_R11G11B10_FLOAT, 4),
            mask: Filled::new(&card, size, DXGI_FORMAT_R32_UINT, 4),
            normals: Filled::new(&card, full, DXGI_FORMAT_R8G8B8A8_UNORM, 4),
            depth: Filled::new(&card, full, DXGI_FORMAT_R32_FLOAT, 4),
            vectors: Filled::new(&card, full, DXGI_FORMAT_R32G32_FLOAT, 8),
            back: card.buffer(
                D3D12_HEAP_TYPE_READBACK,
                u64::from((size[0] * 4).next_multiple_of(256) * size[1]),
                D3D12_RESOURCE_STATE_COPY_DEST,
            ),
            ticks: card.buffer(D3D12_HEAP_TYPE_READBACK, 16, D3D12_RESOURCE_STATE_COPY_DEST),
            stamps: stamps.unwrap(),
            turn: 0.into(),
            card,
        })
    }

    fn run(&self, f: &Frame, before: Option<&Scene>, times: usize) -> (Vec<V>, f64) {
        let size = self.textures.size;
        self.hit.fill(&self.card, &f.hit);
        self.radiance.fill(&self.card, &f.radiance);
        self.mask.fill(&self.card, &f.mask);
        self.normals.fill(&self.card, &f.normals);
        self.depth.fill(&self.card, &f.depth);
        self.vectors.fill(&self.card, &f.vectors);
        let turn = self.turn.get();
        self.turn.set(turn + times);
        let mut constants =
            Constants::new(size, size.map(|n| n * 2), &f.scene.camera, before.map(|b| &b.camera), turn as u32);
        constants.flags |= VECTORS | OWN_NORMALS;
        constants.vectors_scale = [1.0, 1.0];
        let inputs = Inputs {
            hit: (&self.hit.texture, self.hit.format),
            radiance: &self.radiance.texture,
            normals: &self.normals.texture,
            depth: (&self.depth.texture, self.depth.format),
            mask: &self.mask.texture,
            vectors: Some((&self.vectors.texture, self.vectors.format)),
        };
        let l = &self.card.list;
        self.card.finish();
        unsafe {
            l.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for again in 0..times {
                record(
                    &self.card.device,
                    l,
                    &self.shared,
                    &self.textures,
                    (turn + again) & 1,
                    &inputs,
                    &constants,
                    |there| {
                        let (from, to) = if there {
                            (REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
                        } else {
                            (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST)
                        };
                        l.ResourceBarrier(&[transition(&self.radiance.texture, from, to)]);
                    },
                );
            }
            l.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            l.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.ticks, 0);
        }
        let out = self.radiance.read(&self.card, &self.back).into_iter().map(unpack).collect();
        let mut from = std::ptr::null_mut();
        let ms = unsafe {
            self.ticks.Map(0, None, Some(&mut from)).unwrap();
            let t = std::ptr::read_unaligned(from.cast::<[u64; 2]>());
            self.ticks.Unmap(0, None);
            (t[1] - t[0]) as f64 * 1000.0 / times as f64 / self.card.queue.GetTimestampFrequency().unwrap() as f64
        };
        (out, ms)
    }
}

fn error(f: &Frame, takes: [&[V]; 2], want: &[V], size: [u32; 2], car: bool) -> [f32; 3] {
    let shown = |c: V| light(c) / (1.0 + light(c));
    let here = rows(size, false, |x, y| {
        let uv = [(x as f32 + 0.5) / size[0] as f32, (y as f32 + 0.5) / size[1] as f32];
        f.mask[(y * size[0] + x) as usize] != u32::MAX && surface(&f.scene, uv).is_some_and(|s| s.3 == car)
    });
    let (mut whole, mut grain, mut n, mut a, mut b) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for i in (0..here.len()).filter(|&i| here[i]) {
        let [one, two] = takes.map(|t| f64::from(shown(t[i])));
        let true_one = f64::from(shown(want[i]));
        whole += ((one - true_one).powi(2) + (two - true_one).powi(2)) / 2.0;
        grain += (one - two).powi(2) / 2.0;
        a += f64::from(light(takes[0][i]) + light(takes[1][i])) / 2.0;
        b += f64::from(light(want[i]));
        n += 1.0;
    }
    [(whole / n).sqrt() as f32, (grain / n).sqrt() as f32, (a / b) as f32]
}

fn save(name: &str, image: &[V], size: [u32; 2]) {
    let Ok(dir) = std::env::var("SMOOTH_OUT") else { return };
    let mut out = format!("P6\n{} {}\n255\n", size[0], size[1]).into_bytes();
    for c in image {
        out.extend(c.map(|v| ((v / (1.0 + v)).max(0.0).powf(1.0 / 2.2) * 255.0).round() as u8));
    }
    std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), out).unwrap();
}

type Outcome = [[f32; 3]; 2];

fn play(kind: &str, take: u32, size: [u32; 2], frames: u32, missing: f32) -> Option<(Frame, [Vec<V>; 4])> {
    let rig = Rig::new(size)?;
    let mut before: Option<Scene> = None;
    let empty = || Resolve {
        colour: vec![[0.0; 3]; (size[0] * size[1]) as usize],
        frames: vec![0; (size[0] * size[1]) as usize],
    };
    let (mut alone, mut after) = (empty(), empty());
    let back = |r: &Resolve| r.colour.iter().map(|&c| mul(c, 1.0 / (1.0 - light(c)).max(1e-3))).collect::<Vec<V>>();
    let mut last = None;
    for index in 0..frames {
        let f = frame(kind, index, take, size, missing);
        let raw: Vec<V> = f.radiance.iter().map(|&c| unpack(c)).collect();
        let (ours, _) = rig.run(&f, before.as_ref(), 1);
        let was = before.unwrap_or(f.scene);
        alone = resolve(&alone, &raw, &f, &was, size);
        after = resolve(&after, &ours, &f, &was, size);
        before = Some(f.scene);
        last = Some((f, raw, ours));
    }
    last.map(|(f, raw, ours)| (f, [raw, back(&alone), ours, back(&after)]))
}

fn compare(kind: &str, size: [u32; 2], frames: u32, missing: f32) -> Option<[Outcome; 2]> {
    let (f, one) = play(kind, 0, size, frames, missing)?;
    let (_, two) = play(kind, 1, size, frames, missing)?;
    let want = truth(&f, size, 192);
    for (name, image) in ["raw", "title", "ours", "both"].into_iter().zip(&one).chain([("truth", &want)]) {
        save(&format!("{kind}-{name}"), image, size);
    }
    Some([(true, "car"), (false, "road")].map(|(car, on)| {
        let o: Outcome = [1, 3].map(|k| error(&f, [&one[k], &two[k]], &want, size, car));
        println!("{kind}, {on}: [error, grain, light] the title's step alone {:.4?}, after ours {:.4?}", o[0], o[1]);
        o
    }))
}

#[test]
fn both_passes_compile_and_the_constants_lie_as_the_shader_has_them() {
    assert!(CONSTANTS < 63, "root constants and a table fit a root signature");
    assert_eq!(std::mem::offset_of!(Constants, to_world), 12 * 4);
    assert_eq!(std::mem::offset_of!(Constants, before), 28 * 4);
    assert_eq!(std::mem::offset_of!(Constants, vectors_scale), 44 * 4);
    assert!(!SOURCE.contains("//"), "its text is in the executable");
    for pass in 0..2 {
        let code = crate::host::compile(
            &format!("#define PASS {pass}\n{SOURCE}"),
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        );
        assert!(code.as_ref().is_ok_and(|c| !c.is_empty()), "pass {pass}: {code:?}");
    }
}

#[test]
fn what_the_title_shows_is_checked() {
    let card = Card::new();
    let Some(card) = card else { return };
    let of = |size, format| Shape::of(&texture(&card.device, size, format).unwrap());
    assert!(check_mask(of([64, 32], DXGI_FORMAT_R32_UINT), [64, 32]).is_ok());
    assert!(check_mask(of([64, 32], DXGI_FORMAT_R32_FLOAT), [64, 32]).is_err());
    assert!(check_mask(of([64, 64], DXGI_FORMAT_R32_UINT), [64, 32]).is_err());
    assert!(check_normals(of([64, 32], DXGI_FORMAT_R8G8B8A8_UNORM), [64, 32]));
    assert!(!check_normals(of([64, 32], DXGI_FORMAT_R16G16_FLOAT), [64, 32]));
    assert!(!check_normals(of([32, 32], DXGI_FORMAT_R8G8B8A8_UNORM), [64, 32]));
}

#[test]
fn made_up_frames_come_out_with_less_noise() {
    let size = std::env::var("SMOOTH_SIZE").map_or([240, 136], |_| [480, 272]);
    let mut all = Vec::new();
    for (kind, most) in [("drive", 0.75), ("turn", 0.75), ("still", 1.0)] {
        let Some(o) = compare(kind, size, 24, 0.2) else { return };
        all.push((kind, most, o));
    }
    for (kind, most, outcomes) in all {
        for (o, on) in outcomes.iter().zip(["car", "road"]) {
            let [title, both] = o;
            assert!(both[1] < title[1] * most, "{kind}, {on}: the grain is {} of {}", both[1], title[1]);
            assert!(both[0] < title[0] * 1.05, "{kind}, {on}: the whole error is {} of {}", both[0], title[0]);
            let off = (both[2] - 1.0).abs().min((both[2] / title[2] - 1.0).abs());
            assert!(off < 0.05, "{kind}, {on}: light {} where the title's step has {}", both[2], title[2]);
        }
    }
}

#[test]
fn the_cards_time() {
    if std::env::var("SMOOTH_TIME").is_err() {
        return;
    }
    for size in [[688, 392], [960, 540], [1280, 720]] {
        let Some(rig) = Rig::new(size) else { return };
        let mut before: Option<Scene> = None;
        let frames: Vec<Frame> = (0..4).map(|k| frame("drive", k, 0, size, 0.2)).collect();
        let mut times: Vec<f64> = Vec::new();
        for k in 0..80 {
            let f = &frames[k % 4];
            times.push(rig.run(f, before.as_ref(), if k < 20 { 1 } else { 41 }).1);
            before = Some(f.scene);
        }
        times.drain(..20);
        times.sort_by(f64::total_cmp);
        println!(
            "{}x{}: median {:.3} ms, worst of nine in ten {:.3} ms, {} KiB",
            size[0],
            size[1],
            times[30],
            times[54],
            size[0] * size[1] * 32 / 1024
        );
    }
}
