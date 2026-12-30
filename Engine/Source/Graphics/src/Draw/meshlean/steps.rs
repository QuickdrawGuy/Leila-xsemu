use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use leila_shader::emit::lean;

const FIRST: u32 = 4;
const COUNT: usize = (lean::PROBE_MOST - FIRST + 1) as usize;
const VERTICES: u32 = 128;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Curve([f32; COUNT]);

impl Curve {
    pub(super) fn saves(&self, from: u32, to: u32) -> f32 {
        let at = |all: u32| self.0[(all.div_ceil(VERTICES).clamp(FIRST, lean::PROBE_MOST) - FIRST) as usize];
        1.0 - at(to) / at(from)
    }

    pub(super) fn known() -> Curve {
        Curve(std::array::from_fn(|n| {
            let groups = 12_288u32.div_ceil(VERTICES * (n as u32 + FIRST)).saturating_sub(1).clamp(1, 4);
            1.0 / groups as f32
        }))
    }

    fn timed<E>(mut at: impl FnMut(u32) -> Result<f64, E>) -> Result<Option<Curve>, E> {
        let mut times = std::collections::BTreeMap::new();
        for values in [FIRST, 16, 32, 48, lean::PROBE_MOST] {
            times.insert(values, at(values)?);
        }
        loop {
            let known: Vec<_> = times.iter().map(|(&v, &t)| (v, t)).collect();
            let apart = |(a, b): (&(u32, f64), &(u32, f64))| b.0 - a.0 > 1 && (b.1 - a.1).abs() > 0.03 * a.1.max(b.1);
            let open: Vec<_> = known.iter().zip(&known[1..]).filter(|&p| apart(p)).map(|(a, b)| a.0.midpoint(b.0)).collect();
            if open.is_empty() {
                break;
            }
            for values in open {
                times.insert(values, at(values)?);
            }
        }
        if times.values().any(|t| !t.is_finite() || *t <= 0.0) {
            return Ok(None);
        }
        let mut least = f64::INFINITY;
        for t in times.values_mut().rev() {
            least = least.min(*t);
            *t = least;
        }
        let last = times[&lean::PROBE_MOST];
        Ok(Some(Curve(std::array::from_fn(|n| {
            let values = n as u32 + FIRST;
            let (&a, &low) = times.range(..=values).next_back().unwrap_or((&FIRST, &last));
            let (&b, &high) = times.range(values..).next().unwrap_or((&lean::PROBE_MOST, &last));
            let part = if b > a { f64::from(values - a) / f64::from(b - a) } else { 0.0 };
            ((low + (high - low) * part) / last) as f32
        }))))
    }

    fn near(&self, other: &Curve) -> bool {
        self.0.iter().zip(&other.0).all(|(a, b)| (a - b).abs() <= APART)
    }

    fn settled<E>(mut timing: impl FnMut() -> Result<Option<Curve>, E>) -> Result<Option<(Curve, bool)>, E> {
        let mut seen: Vec<Curve> = Vec::new();
        for _ in 0..TIMINGS {
            let Some(curve) = timing()? else { continue };
            if let Some(same) = seen.iter().find(|c| c.near(&curve)) {
                return Ok(Some((Curve(std::array::from_fn(|n| (same.0[n] + curve.0[n]) / 2.0)), true)));
            }
            seen.push(curve);
        }
        let middle = |n: usize| {
            let mut all: Vec<f32> = seen.iter().map(|c| c.0[n]).collect();
            all.sort_by(f32::total_cmp);
            all[all.len() / 2]
        };
        Ok((!seen.is_empty()).then(|| (Curve(std::array::from_fn(middle)), false)))
    }

    pub(super) fn words(&self) -> String {
        self.0.map(|t| t.to_string()).join(" ")
    }

    pub(super) fn read(text: &str) -> Option<Curve> {
        let times: Vec<f32> = text.split_whitespace().map_while(|w| w.parse().ok()).collect();
        let times: [f32; COUNT] = times.try_into().ok()?;
        times.iter().all(|t| t.is_finite() && *t > 0.0).then_some(Curve(times))
    }
}

impl std::fmt::Display for Curve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut said = self.0[0];
        write!(f, "{:.0} % of the time for {FIRST} values", said * 100.0)?;
        for (n, &t) in self.0.iter().enumerate() {
            if t > said * 1.04 {
                write!(f, ", {:.0} % from {}", t * 100.0, n as u32 + FIRST)?;
                said = t;
            }
        }
        Ok(())
    }
}

const APART: f32 = 0.1;
const TIMINGS: usize = 5;
const TURNS: usize = 6;
const GROUPS: u32 = 4000;
const READS: u32 = 24;
const READS_VALUES: u32 = 24;
const READS_AHEAD: u32 = 8;

pub(super) fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

pub(super) fn root(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    let param = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: leila_shader::emit::ROOT_CBV_SPACE },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    crate::host::root_signature_from_params(device, &[param])
}

pub(super) fn reached(fence: &ID3D12Fence, value: u64) -> bool {
    let since = std::time::Instant::now();
    while unsafe { fence.GetCompletedValue() } < value {
        if since.elapsed().as_secs() >= 2 {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    true
}

struct Timer {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList6,
    stamps: ID3D12QueryHeap,
    back: ID3D12Resource,
    from: ID3D12Resource,
    fence: ID3D12Fence,
    sent: u64,
    ticks: f64,
}

pub(super) fn time(device: &ID3D12Device) -> windows::core::Result<(Curve, bool)> {
    let mut timer = Timer::new(device)?;
    timer.once(lean::PROBE_MOST)?;
    Curve::settled(|| Curve::timed(|values| timer.once(values)))?.ok_or_else(windows::core::Error::empty)
}

pub(super) fn reads_save(device: &ID3D12Device) -> windows::core::Result<f32> {
    let mut timer = Timer::new(device)?;
    timer.of(&lean::probe(READS_VALUES, READS_AHEAD, false))?;
    let mut parts = [0.0; 3];
    for part in &mut parts {
        let after = timer.of(&lean::probe(READS_VALUES, READS_AHEAD, false))?;
        let ahead = timer.of(&lean::probe(READS_VALUES, READS_AHEAD, true))?;
        *part = if after > 0.0 { (1.0 - ahead / after) as f32 } else { 0.0 };
    }
    parts.sort_by(f32::total_cmp);
    Ok(parts[1])
}

impl Timer {
    fn new(device: &ID3D12Device) -> windows::core::Result<Timer> {
        let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let stamps = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: TURNS as u32 + 1, NodeMask: 0 };
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() })?;
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList6 = device.CreateCommandList(0, kind, &alloc, None)?;
            list.Close()?;
            let mut heap = None;
            device.CreateQueryHeap(&stamps, &mut heap)?;
            let from = buffer(device, D3D12_HEAP_TYPE_DEFAULT, 4096, D3D12_RESOURCE_STATE_COMMON)?;
            Ok(Timer {
                device: device.clone(),
                root: root(device)?,
                ticks: queue.GetTimestampFrequency()?.max(1) as f64,
                queue,
                alloc,
                list,
                stamps: heap.ok_or_else(windows::core::Error::empty)?,
                back: buffer(device, D3D12_HEAP_TYPE_READBACK, 8 * (TURNS as u64 + 1), D3D12_RESOURCE_STATE_COPY_DEST)?,
                from,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                sent: 0,
            })
        }
    }

    fn once(&mut self, values: u32) -> windows::core::Result<f64> {
        self.of(&lean::probe(values, READS, false))
    }

    fn of(&mut self, mesh: &[u8]) -> windows::core::Result<f64> {
        let pso = crate::pipeline::host::mesh_of_our_own(&self.device, &self.root, mesh, None)?;
        let wait = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        unsafe {
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, &pso)?;
            self.list.SetGraphicsRootSignature(&self.root);
            self.list.SetGraphicsRootShaderResourceView(0, self.from.GetGPUVirtualAddress());
            self.list.RSSetViewports(&[D3D12_VIEWPORT { Width: 64.0, Height: 64.0, MaxDepth: 1.0, ..Default::default() }]);
            self.list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { right: 64, bottom: 64, ..Default::default() }]);
            self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for turn in 1..=TURNS as u32 {
                self.list.DispatchMesh(GROUPS, 1, 1);
                self.list.ResourceBarrier(std::slice::from_ref(&wait));
                self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, turn);
            }
            self.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, TURNS as u32 + 1, &self.back, 0);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.sent += 1;
            self.queue.Signal(&self.fence, self.sent)?;
            if !reached(&self.fence, self.sent) {
                std::mem::forget((pso, self.alloc.clone(), self.list.clone(), self.root.clone(), self.stamps.clone()));
                std::mem::forget((self.from.clone(), self.back.clone(), self.queue.clone(), self.fence.clone()));
                return Err(windows::core::Error::empty());
            }
            let mut at = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at))?;
            let stamps = at.cast::<[u64; TURNS + 1]>().read_volatile();
            self.back.Unmap(0, Some(&D3D12_RANGE::default()));
            let least = stamps.windows(2).map(|w| w[1].saturating_sub(w[0])).min().unwrap_or(0);
            Ok(least as f64 * 1e3 / self.ticks)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stepped(values: u32) -> f64 {
        [(48, 1.0), (32, 0.5), (24, 0.34)].iter().find(|s| values >= s.0).map_or(0.25, |s| s.1)
    }

    #[test]
    fn the_steps_are_found_with_few_timings() {
        let mut asked = 0;
        let curve = Curve::timed(|v| {
            asked += 1;
            Ok::<_, ()>(stepped(v))
        });
        let curve = curve.unwrap().unwrap();
        assert!(asked < 20, "{asked}");
        for (n, t) in curve.0.iter().enumerate() {
            assert!((f64::from(*t) - stepped(n as u32 + FIRST)).abs() < 1e-3, "{n}");
        }
        assert!(curve.saves(128 * 50, 128 * 47) > 0.49);
        assert!(curve.saves(128 * 47, 128 * 33) < 0.01);
        assert!(curve.saves(64 * 48, 64 * 46) > 0.2, "half the vertices, twice the values");
        assert_eq!(curve.to_string(), "25 % of the time for 4 values, 34 % from 24, 50 % from 32, 100 % from 48");
    }

    #[test]
    fn a_card_without_steps_gains_nothing() {
        let curve = Curve::timed(|v| Ok::<_, ()>(1.0 + f64::from(v % 3) * 0.01)).unwrap().unwrap();
        assert!(curve.saves(128 * 64, 0) < super::super::LEAN_SAVES);
        assert!(Curve::timed(|_| Ok::<_, ()>(0.0)).unwrap().is_none());
        assert_eq!(Curve::timed(|_| Err(3)).unwrap_err(), 3);
    }

    #[test]
    fn a_time_made_longer_by_other_work_moves_no_step_down() {
        let curve = Curve::timed(|v| Ok::<_, ()>(if v == 16 { 5.0 } else { stepped(v) })).unwrap().unwrap();
        assert!((curve.0[(16 - FIRST) as usize] - 0.25).abs() < 0.1);
        assert!(curve.saves(128 * 50, 128 * 47) > 0.45);
    }

    #[test]
    fn the_known_steps_are_those_measured() {
        let c = Curve::known();
        let groups = |v: u32| (1.0 / c.0[(v - FIRST) as usize]).round() as u32;
        assert_eq!([22, 24, 30, 32, 47, 48, 62].map(groups), [4, 3, 3, 2, 2, 1, 1]);
        assert_eq!(Curve::read(&c.words()).map(|r| r.words()), Some(c.words()));
    }

    #[test]
    fn a_disturbed_timing_is_not_settled_on() {
        let whole = |f: &dyn Fn(u32) -> f64| Curve::timed(|v| Ok::<_, ()>(f(v)));
        let mut n = 0;
        let mut turn = || {
            n += 1;
            n
        };
        let once = Curve::settled(|| if turn() == 1 { whole(&|v| if v >= 32 { 1.0 } else { stepped(v) }) } else { whole(&stepped) });
        let (curve, sure) = once.unwrap().unwrap();
        assert!(sure && curve.near(&whole(&stepped).unwrap().unwrap()));
        assert_eq!(turn(), 4, "asked three times");
        let mut n = 0.0;
        let never = Curve::settled(|| {
            n += 1.0;
            whole(&|v| if v < 30 { 0.15 * n } else { 1.0 })
        });
        let (curve, sure) = never.unwrap().unwrap();
        assert!(!sure && (curve.0[0] - 0.45).abs() < 1e-3, "the middle one: {}", curve.0[0]);
        assert_eq!(Curve::settled(|| Ok::<_, ()>(None)), Ok(None));
        assert_eq!(Curve::settled(|| Err(3)), Err(3));
    }

    #[test]
    #[ignore]
    fn this_card() {
        let device = super::super::drawing::device(false);
        for _ in 0..3 {
            let since = std::time::Instant::now();
            let (curve, sure) = time(&device).unwrap();
            println!("{} ms, sure {sure}: {curve}\n{}", since.elapsed().as_millis(), curve.words());
        }
        let mut timer = Timer::new(&device).unwrap();
        println!("a turn: {:?} ms", [4, 16, 32, 64].map(|v| timer.once(v).unwrap()));
        leila_shader::emit::set_host_max_wave(32);
        println!("reads ahead save {:.3?}", [0; 3].map(|_| reads_save(&device).unwrap()));
        let mut of = |n, ahead| timer.of(&lean::probe(READS_VALUES, n, ahead)).unwrap();
        println!("by reads: {:.4?} ms", [4, 6, 8, 12, 24].map(|n| [of(n, false), of(n, true)]));
    }
}
