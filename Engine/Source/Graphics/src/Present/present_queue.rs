use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::dlssfg::{Tried, free_or_new, settle};

pub(crate) struct PresentQueue {
    queue: ID3D12CommandQueue,
    behind: ID3D12Fence,
    behind_sent: Signals,
    after: ID3D12Fence,
    after_sent: Presents,
    owed: AtomicBool,
    idle: ID3D12Fence,
    idle_sent: AtomicU64,
    event: usize,
    plain: Mutex<Plain>,
}

#[derive(Default)]
struct Plain {
    staging: Option<(ID3D12Resource, (u64, u32, i32))>,
    old: Vec<ID3D12Resource>,
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
}

#[derive(Default)]
struct Signals(Mutex<u64>);

impl Signals {
    fn signal(&self, signal: impl FnOnce(u64) -> windows::core::Result<()>) -> windows::core::Result<u64> {
        let mut sent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let value = *sent + 1;
        signal(value)?;
        *sent = value;
        Ok(value)
    }

    fn sent(&self) -> u64 {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
#[test]
fn a_value_whose_signal_failed_is_never_waited_for() {
    use windows::Win32::Foundation::E_FAIL;
    let signals = Signals::default();
    assert_eq!(signals.signal(|_| Ok(())).ok(), Some(1));
    assert!(signals.signal(|_| Err(E_FAIL.into())).is_err());
    assert_eq!(signals.sent(), 1);
    assert_eq!(signals.signal(|_| Ok(())).ok(), Some(2));
}

#[derive(Default)]
struct Presents {
    sent: Signals,
    turn: Mutex<()>,
}

struct PresentTurn<'a> {
    presents: &'a Presents,
    _held: MutexGuard<'a, ()>,
}

impl Presents {
    fn turn(&self) -> PresentTurn<'_> {
        PresentTurn { presents: self, _held: self.turn.lock().unwrap_or_else(|e| e.into_inner()) }
    }

    fn sent(&self) -> u64 {
        self.sent.sent()
    }
}

impl PresentTurn<'_> {
    fn value(&self) -> u64 {
        self.presents.sent.sent() + 1
    }

    fn signal(self, signal: impl FnOnce(u64) -> windows::core::Result<()>) -> windows::core::Result<u64> {
        self.presents.sent.signal(signal)
    }
}

#[cfg(test)]
#[test]
fn presents_on_two_threads_signal_the_values_their_lists_were_given() {
    let presents = Presents::default();
    let given = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                for _ in 0..200 {
                    let turn = presents.turn();
                    let value = turn.value();
                    std::thread::sleep(std::time::Duration::from_micros(50));
                    let sent = turn.signal(|_| Ok(())).expect("sent");
                    given.lock().unwrap().push((value, sent));
                }
            });
        }
    });
    let given = given.into_inner().unwrap();
    let wrong: Vec<_> = given.iter().filter(|(value, sent)| value != sent).collect();
    assert!(
        wrong.is_empty(),
        "{} of {} presents signalled another value than their list's, (list, signal): {:?}",
        wrong.len(),
        given.len(),
        &wrong[..wrong.len().min(4)]
    );
    let mut values: Vec<u64> = given.iter().map(|g| g.0).collect();
    values.sort_unstable();
    values.dedup();
    assert_eq!(values.len(), given.len(), "two lists were given one value");
    assert_eq!(presents.sent(), 400);
}

unsafe impl Send for PresentQueue {}
unsafe impl Sync for PresentQueue {}

static QUEUE: OnceLock<Option<PresentQueue>> = OnceLock::new();

fn wanted(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), None | Some("" | "0"))
}

#[cfg(test)]
#[test]
fn the_present_queue_is_off_unless_asked_for() {
    for value in [None, Some(""), Some("0"), Some(" 0 ")] {
        assert!(!wanted(value), "{value:?}");
    }
    for value in ["1", " 1 ", "fallback"] {
        assert!(wanted(Some(value)), "{value}");
    }
}

pub(crate) fn fallback_forced() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| std::env::var("LEILA_FG_PRESENT_QUEUE").is_ok_and(|v| v.trim() == "fallback"))
}

pub(crate) fn make(device: &ID3D12Device) -> Option<&'static PresentQueue> {
    QUEUE
        .get_or_init(|| {
            let value = std::env::var("LEILA_FG_PRESENT_QUEUE").ok();
            let offload = || {
                !std::env::var("LEILA_FG_OFFLOAD").is_ok_and(|v| v.trim().eq_ignore_ascii_case("auto"))
                    && leila_core::switch::on("LEILA_FG_OFFLOAD")
            };
            if !wanted(value.as_deref()) && !(value.is_none() && offload()) {
                return None;
            }
            match PresentQueue::new(device) {
                Ok(made) => {
                    tracing::info!("presents: on a queue of their own");
                    Some(made)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "presents: no queue of their own; on the graphics queue");
                    None
                }
            }
        })
        .as_ref()
}

pub(crate) fn get() -> Option<&'static PresentQueue> {
    QUEUE.get().and_then(Option::as_ref)
}

impl PresentQueue {
    fn new(device: &ID3D12Device) -> windows::core::Result<PresentQueue> {
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                ..Default::default()
            })?;
            let behind: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let after: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let idle: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(PresentQueue {
                queue,
                behind,
                behind_sent: Signals::default(),
                after,
                after_sent: Presents::default(),
                owed: AtomicBool::new(false),
                idle,
                idle_sent: AtomicU64::new(0),
                event: event.0 as usize,
                plain: Mutex::new(Plain::default()),
            })
        }
    }

    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    fn behind(&self, graphics: &impl Graphics) -> bool {
        let waited = self
            .behind_sent
            .signal(|value| graphics.signal(&self.behind, value))
            .and_then(|value| unsafe { self.queue.Wait(&self.behind, value) });
        if let Err(e) = &waited {
            tracing::warn!(error = %e, "presents: the present does not wait for the graphics queue's work");
        }
        waited.is_ok()
    }

    pub(crate) fn present(&self) -> Present<'_> {
        Present { queue: self, turn: self.after_sent.turn() }
    }

    pub(crate) fn before_copy(&self, graphics: &impl Graphics) -> bool {
        if self.owed.load(Relaxed) {
            if let Err(e) = self.signal_after(self.after_sent.turn()) {
                tracing::warn!(error = %e, "presents: still no signal behind the last present; the frame is not drawn");
                return false;
            }
        }
        let value = self.after_sent.sent();
        if value == 0 {
            return true;
        }
        match graphics.wait(&self.after, value) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "presents: the graphics queue does not wait for the last present; the frame is not drawn");
                false
            }
        }
    }

    fn signal_after(&self, turn: PresentTurn<'_>) -> windows::core::Result<u64> {
        turn.signal(|value| {
            let sent = unsafe { self.queue.Signal(&self.after, value) };
            self.owed.store(sent.is_err(), Relaxed);
            sent
        })
    }

    pub(crate) fn staging(&self, device: &ID3D12Device, buffer: &ID3D12Resource) -> Option<ID3D12Resource> {
        let desc = unsafe { buffer.GetDesc() };
        let key = (desc.Width, desc.Height, desc.Format.0);
        let mut plain = self.plain.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((staging, made_for)) = &plain.staging
            && *made_for == key
        {
            return Some(staging.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Alignment: 0,
            Flags: desc.Flags | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        let created = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_PRESENT, None, &mut made)
        };
        match (created, made) {
            (Ok(()), Some(made)) => {
                crate::hostmem::feature_texture(device, &made, crate::hostmem::Pool::Textures);
                crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
                if let Some((earlier, _)) = plain.staging.replace((made.clone(), key)) {
                    plain.old.push(earlier);
                }
                Some(made)
            }
            (created, _) => {
                tracing::warn!(error = ?created.err(), "presents: no picture of their own for the title's present; the frame is not shown");
                None
            }
        }
    }

    #[must_use]
    pub(crate) fn idle(&self) -> bool {
        let value = self.idle_sent.fetch_add(1, Relaxed) + 1;
        let event = HANDLE(self.event as *mut c_void);
        let until = std::time::Instant::now() + IDLE_WAIT;
        let (signalled, completed) = unsafe {
            let signalled = self.queue.Signal(&self.idle, value).is_ok();
            while signalled && self.idle.GetCompletedValue() < value {
                let left = until.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
                if left == 0 || self.idle.SetEventOnCompletion(value, event).is_err() {
                    break;
                }
                WaitForSingleObject(event, left);
            }
            (signalled, self.idle.GetCompletedValue())
        };
        let ran = run_to(signalled, completed, value);
        if ran {
            self.plain.lock().unwrap_or_else(|e| e.into_inner()).old.clear();
        } else {
            tracing::warn!(
                signalled,
                completed,
                value,
                "presents: their queue has not run all it was sent; the title's present's earlier pictures are kept"
            );
        }
        ran
    }
}

const IDLE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn run_to(signalled: bool, completed: u64, value: u64) -> bool {
    signalled && completed >= value
}

#[cfg(test)]
#[test]
fn the_earlier_pictures_go_only_once_the_queue_has_run_to_the_idle_signal() {
    assert!(!run_to(true, 6, 7));
    assert!(!run_to(true, 0, 1));
    assert!(run_to(true, 7, 7));
    assert!(run_to(true, 9, 7));
    assert!(run_to(true, u64::MAX, 7));
    assert!(!run_to(false, 7, 7));
    assert!(!run_to(false, u64::MAX, 7));
}

pub(crate) trait Graphics {
    fn signal(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()>;
    fn wait(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()>;
}

#[cfg(test)]
impl Graphics for ID3D12CommandQueue {
    fn signal(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        unsafe { self.Signal(fence, value) }
    }

    fn wait(&self, fence: &ID3D12Fence, value: u64) -> windows::core::Result<()> {
        unsafe { self.Wait(fence, value) }
    }
}

pub(crate) struct Present<'a> {
    queue: &'a PresentQueue,
    turn: PresentTurn<'a>,
}

impl Present<'_> {
    pub(crate) fn copy_to_back(
        &self,
        device: &ID3D12Device,
        graphics: &impl Graphics,
        buffer: &ID3D12Resource,
        staging: &ID3D12Resource,
    ) -> bool {
        if !self.queue.behind(graphics) {
            return false;
        }
        let value = self.turn.value();
        let done = unsafe { self.queue.after.GetCompletedValue() };
        let mut plain = self.queue.plain.lock().unwrap_or_else(|e| e.into_inner());
        let new = || {
            let made = unsafe {
                (|| -> windows::core::Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)> {
                    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                    list.Close()?;
                    Ok((allocator, list, 0))
                })()
            };
            made.inspect_err(|e| tracing::warn!(error = %e, "presents: no list for the title's present")).ok()
        };
        let Some(index) = free_or_new(&mut plain.lists, done, |l| &mut l.2, new) else { return false };
        let (allocator, list, _) = &mut plain.lists[index];
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(&*allocator, None)?;
                list.ResourceBarrier(&[
                    crate::host::transition(staging, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    crate::host::transition(buffer, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(buffer, staging);
                list.ResourceBarrier(&[
                    crate::host::transition(staging, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                    crate::host::transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
                ]);
                list.Close()?;
                self.queue.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                Ok(())
            })()
        };
        let tried = match ran {
            Ok(()) => Tried::Sent(value),
            Err(e) => {
                tracing::warn!(error = %e, "presents: the title's picture was not copied into the swap chain's buffer; the list is dropped");
                Tried::Unsent
            }
        };
        settle(&mut plain.lists, index, tried, |l| &mut l.2);
        tried == Tried::Sent(value)
    }

    pub(crate) fn presented(self) {
        let Present { queue, turn } = self;
        if let Err(e) = queue.signal_after(turn) {
            tracing::warn!(error = %e, "presents: no signal behind a present; nothing is drawn for the next one until it is sent");
        }
    }
}

#[cfg(test)]
#[test]
fn a_queue_that_has_not_run_keeps_the_earlier_pictures_until_it_has() {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIFactory4;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter};

    let made = unsafe {
        (|| -> windows::core::Result<ID3D12Device> {
            let adapter: IDXGIAdapter =
                CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?.EnumWarpAdapter()?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            Ok(device.expect("a device"))
        })()
    };
    let device = match made {
        Ok(device) => device,
        Err(e) => {
            eprintln!("no device on the software adapter ({e}): not checked here");
            return;
        }
    };
    let own = PresentQueue::new(&device).expect("a queue");
    let picture = || {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: 64 << 10,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        unsafe {
            let state = D3D12_RESOURCE_STATE_COMMON;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
        }
        .expect("a buffer");
        made.expect("a buffer")
    };
    let kept = || own.plain.lock().unwrap().old.len();

    own.plain.lock().unwrap().old.push(picture());
    let from = std::time::Instant::now();
    assert!(own.idle(), "the queue ran");
    assert_eq!(kept(), 0, "the queue ran: the earlier picture goes");
    assert!(from.elapsed() < IDLE_WAIT, "no full wait for a queue that ran: {:?}", from.elapsed());

    let graphics: ID3D12CommandQueue = unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
    }
    .expect("a queue");
    assert!(own.before_copy(&graphics), "nothing presented yet: nothing to wait for");
    assert_eq!(own.after_sent.sent(), 0);
    own.owed.store(true, Relaxed);
    assert!(own.before_copy(&graphics), "the signal is sent now");
    assert!(!own.owed.load(Relaxed));
    assert_eq!(own.after_sent.sent(), 1, "the value the present's list was given");

    let gate: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("a fence");
    unsafe { own.queue.Wait(&gate, 1) }.expect("a wait");
    own.plain.lock().unwrap().old.push(picture());
    let from = std::time::Instant::now();
    let ran = own.idle();
    let nearly = IDLE_WAIT - std::time::Duration::from_millis(100);
    assert!(from.elapsed() >= nearly, "it waited its whole time: {:?}", from.elapsed());
    assert!(!ran, "the wait ran out: the caller may not make the buffers again");
    assert_eq!(kept(), 1, "the wait ran out: the earlier picture is kept");
    assert!(!own.idle());
    assert_eq!(kept(), 1, "and kept again while the queue is still held up");

    unsafe { gate.Signal(1) }.expect("a signal");
    own.plain.lock().unwrap().old.push(picture());
    let from = std::time::Instant::now();
    assert!(own.idle(), "the queue ran");
    assert_eq!(kept(), 0, "the queue ran: the earlier pictures go");
    assert!(from.elapsed() < IDLE_WAIT, "no full wait once the queue runs: {:?}", from.elapsed());
}
