use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, WAIT_FAILED, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

const COUNT: &str = r#"
#define RS "UAV(u0)"
RWByteAddressBuffer sum : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint x = id.x;
    [loop] for (uint i = 0; i < 400000u; i++) x = x * 1664525u + 1013904223u;
    sum.Store(id.x * 4u, x);
}
"#;

const QUIET_MS: u64 = 250;

fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

static LAST: AtomicU64 = AtomicU64::new(0);

const MANY: u32 = 8;

struct PerFrame {
    frame: AtomicU64,
    so_far: AtomicU32,
    last: AtomicU32,
}

impl PerFrame {
    const fn new() -> PerFrame {
        PerFrame { frame: AtomicU64::new(0), so_far: AtomicU32::new(0), last: AtomicU32::new(0) }
    }

    fn sent(&self, frame: u64) {
        if self.frame.swap(frame, Ordering::Relaxed) == frame {
            self.so_far.fetch_add(1, Ordering::Relaxed);
        } else {
            self.last.store(self.so_far.swap(1, Ordering::Relaxed), Ordering::Relaxed);
        }
    }

    fn last(&self) -> u32 {
        self.last.load(Ordering::Relaxed)
    }
}

static PER_FRAME: PerFrame = PerFrame::new();

fn wanted() -> bool {
    wanted_at(LAST.load(Ordering::Relaxed), now_ms(), PER_FRAME.last(), mode())
}

fn wanted_at(last: u64, now: u64, per_frame: u32, mode: Mode) -> bool {
    last != 0
        && now + 1 < last + QUIET_MS
        && per_frame >= MANY
        && (mode != Mode::ByTurns || now / TURN_MS % 2 == 1)
}

const TURN_MS: u64 = 20_000;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    On,
    ByTurns,
}

fn mode() -> Mode {
    fn of(value: Option<&str>) -> Mode {
        match value {
            Some("1") => Mode::On,
            Some("turns") => Mode::ByTurns,
            _ => Mode::Off,
        }
    }
    if let Some(v) = crate::hot::over("LEILA_CARD_AWAKE") {
        return of(Some(&v));
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| of(std::env::var("LEILA_CARD_AWAKE").ok().as_deref()))
}

pub(super) fn sent(device: &ID3D12Device) {
    if mode() == Mode::Off {
        return;
    }
    let now = now_ms();
    PER_FRAME.sent(crate::queue::presented());
    let before = LAST.swap(now + 1, Ordering::Relaxed);
    if mode() == Mode::ByTurns && before.saturating_sub(1) / TURN_MS != now / TURN_MS {
        tracing::info!(on = now / TURN_MS % 2 == 1, "the card is kept awake, by turns");
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::mem::forget(start(device, wanted));
    });
}

pub(crate) struct Awake {
    stop: std::sync::Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn replay(device: &ID3D12Device) -> Option<Awake> {
    start_with_drain(device, || true, 1000)
}

fn start(device: &ID3D12Device, wanted: impl Fn() -> bool + Send + 'static) -> Option<Awake> {
    start_with_drain(device, wanted, INFINITE)
}

fn start_with_drain(device: &ID3D12Device, wanted: impl Fn() -> bool + Send + 'static, drain_ms: u32) -> Option<Awake> {
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (device, ended) = (device.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("leila-card-awake".into())
        .spawn(move || {
            if let Err(e) = run(&device, &wanted, &ended, drain_ms) {
                tracing::warn!(error = %e, "the card is not kept awake");
            }
        })
        .ok()?;
    Some(Awake {
        stop,
        thread: Some(thread),
    })
}

fn run(device: &ID3D12Device, wanted: &dyn Fn() -> bool, stop: &AtomicBool, drain_ms: u32) -> windows::core::Result<()> {
    let code = super::compile(COUNT, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ..Default::default()
        })?;
        let mut sum: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut sum,
        )?;
        let sum = sum.ok_or_else(windows::core::Error::empty)?;
        crate::cardledger::made(device, &sum, crate::cardledger::Kind::OtherLocal);
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let mut lists = Vec::new();
        for _ in 0..2 {
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, &pso)?;
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(0, sum.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.Close()?;
            lists.push(Some(list.cast::<ID3D12CommandList>()?));
        }
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut value = 0u64;
        let mut result = Ok(());
        while !stop.load(Ordering::Relaxed) && result.is_ok() {
            if !wanted() {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            if value >= 2 && fence.GetCompletedValue() + 2 <= value {
                result = fence.SetEventOnCompletion(value - 1, event);
                if result.is_ok() {
                    WaitForSingleObject(event, 1000);
                    result = device.GetDeviceRemovedReason();
                }
                continue;
            }
            queue.ExecuteCommandLists(&lists[(value % 2) as usize..][..1]);
            value += 1;
            result = queue.Signal(&fence, value);
        }
        if result.is_ok() && fence.GetCompletedValue() < value {
            result = fence.SetEventOnCompletion(value, event).and_then(|()| {
                match WaitForSingleObject(event, drain_ms) {
                    WAIT_TIMEOUT => Err(windows::core::Error::new(
                        windows::core::HRESULT::from_win32(WAIT_TIMEOUT.0),
                        "the replay card-awake queue did not finish within 1000 ms",
                    )),
                    WAIT_FAILED => Err(windows::core::Error::from_thread()),
                    _ => device.GetDeviceRemovedReason(),
                }
            });
        }
        let _ = CloseHandle(event);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submissions_are_counted_frame_by_frame() {
        let counts = PerFrame::new();
        assert_eq!(counts.last(), 0, "no whole frame yet");
        for _ in 0..3 {
            counts.sent(1);
        }
        assert_eq!(counts.last(), 0, "the first frame is not over");
        counts.sent(2);
        assert_eq!(counts.last(), 3);
        assert!(counts.last() < MANY, "a menu's frame");
        for _ in 0..29 {
            counts.sent(2);
        }
        counts.sent(3);
        assert_eq!(counts.last(), 30);
        assert!(counts.last() >= MANY, "a frame of the game");
        counts.sent(5);
        assert_eq!(counts.last(), 1);
    }

    #[test]
    fn the_card_is_kept_awake_only_through_busy_frames() {
        let (last, now) = (1_000, 1_100);
        assert!(wanted_at(last, now, 30, Mode::On), "a frame of the game");
        assert!(!wanted_at(last, now, 3, Mode::On), "a menu's frame");
        assert!(!wanted_at(last, now, MANY - 1, Mode::On));
        assert!(wanted_at(last, now, MANY, Mode::On));
        assert!(!wanted_at(last, last + QUIET_MS, 30, Mode::On), "quiet");
        assert!(!wanted_at(0, now, 30, Mode::On), "nothing submitted yet");
        assert!(!wanted_at(last, now, 30, Mode::ByTurns));
        assert!(wanted_at(TURN_MS + 10, TURN_MS + 20, 30, Mode::ByTurns));
    }

    #[test]
    fn mapped_card_memory_is_written_by_the_cpu_and_read_by_the_card() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let awake = start(&host.device, || true);
        assert!(awake.is_some());
        let Some((buffer, data)) = host.mapped_card_buffer(4096, true) else {
            return;
        };
        let (seen, back) = host.shared_buffer(4096).unwrap();
        let read = unsafe {
            for i in 0..4096 {
                data.add(i).write((i * 7 + i / 251) as u8);
            }
            let device = &host.device;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.CopyBufferRegion(&seen, 0, &buffer, 0, 4096);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            std::slice::from_raw_parts(back, 4096).to_vec()
        };
        assert!(read.iter().enumerate().all(|(i, &b)| b == (i * 7 + i / 251) as u8));
        drop(awake);
    }
}
