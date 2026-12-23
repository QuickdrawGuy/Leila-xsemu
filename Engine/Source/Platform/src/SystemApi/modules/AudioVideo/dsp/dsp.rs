#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

mod convolution;
mod fft;
mod fft_simd;

use convolution::ConvolutionState;

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;

fn reverb_enabled_value(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn reverb_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = reverb_enabled_value(std::env::var("LEILA_DSP_REVERB").ok().as_deref());
        if !enabled {
            tracing::info!("audio DSP: CPU convolution reverb disabled; passing dry input through");
        }
        enabled
    })
}

fn dry_passthrough(input: &[f32], output: &mut [f32], gains: [f32; 2]) {
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for i in 0..BLOCK_SIZE {
        output[i] = input[i] * (gains[0] + gain_step * i as f32);
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<UnsafeCell<Status>>,
    id: u32,
    asynchronous: bool,
    in_flight: AtomicU32,
    peak_in_flight: AtomicU32,
    convolution: Mutex<Option<ConvolutionState>>,
    spare: Mutex<Vec<Vec<f32>>>,
}

static LATE: AtomicU64 = AtomicU64::new(0);

const MAX_IN_FLIGHT: u32 = 2;

const SPARE_KEPT: usize = 1;

static FULL: AtomicU64 = AtomicU64::new(0);

fn wait_for_room(s: &Stream) {
    let mut spins = 0u32;
    while s.in_flight.load(Ordering::Acquire) >= MAX_IN_FLIGHT {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    if spins > 0 && FULL.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            "audio DSP: a block waited for room, {MAX_IN_FLIGHT} of its stream's blocks still on our threads (said once)"
        );
    }
}

fn asynchronous() -> bool {
    super::apu::asynchronous()
}

fn threads() -> usize {
    super::apu::threads_for(std::thread::available_parallelism().map_or(2, |n| n.get()), 8, 2)
}

pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = std::time::Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > std::time::Duration::from_secs(5) {
            said = true;
            tracing::error!(what, left = count.load(Ordering::Relaxed), "audio: still waiting after 5 s for work on our threads to finish");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

struct Job {
    stream: *const Stream,
    input: Option<Vec<f32>>,
    title_input: *const f32,
    gains: [f32; 2],
    output: *mut f32,
    ticket: u32,
}

unsafe impl Send for Job {}

fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        (0..threads())
            .map(|i| {
                let (tx, rx) = channel::<Job>();
                std::thread::Builder::new()
                    .name(format!("leila-dsp-{i}"))
                    .spawn(move || {
                        match super::audio::audio_worker_start() {
                            Some(raised) => tracing::debug!(raised, "audio DSP thread started"),
                            None => {
                                use windows_sys::Win32::System::Threading::{
                                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
                                };
                                unsafe {
                                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST)
                                };
                            }
                        }
                        while let Ok(job) = rx.recv() {
                            run(job);
                        }
                    })
                    .expect("audio DSP thread");
                Mutex::new(tx)
            })
            .collect()
    })
}

#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    let active = *unsafe { &*dsp }.active.lock().unwrap_or_else(|e| e.into_inner());
    if active != 0 {
        tracing::warn!(active, "audio DSP: disconnected with streams still active; the connection is kept for them");
        return S_OK;
    }
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    static IDS: AtomicU32 = AtomicU32::new(0);
    let convolution = ConvolutionState::from_desc(desc);
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(UnsafeCell::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        })),
        id: IDS.fetch_add(1, Ordering::Relaxed),
        asynchronous: convolution.is_some() && asynchronous(),
        in_flight: AtomicU32::new(0),
        peak_in_flight: AtomicU32::new(0),
        convolution: Mutex::new(convolution),
        spare: Mutex::new(Vec::new()),
    });
    unsafe {
        status.write(new.status.get().cast_const());
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    wait_until_none(unsafe { &(*stream).in_flight }, "audio DSP: deactivate");
    let stream = unsafe { Box::from_raw(stream) };
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    let (s, command) = unsafe { (&*stream, &*command) };
    let status = s.status.get();
    let next = unsafe { std::ptr::read_volatile(&raw const (*status).submitted) }.wrapping_add(1);
    if s.asynchronous {
        wait_for_room(s);
    }
    let input = (s.asynchronous && !command.output.is_null() && !command.input.is_null()).then(|| {
        let raw = unsafe { std::slice::from_raw_parts(command.input, BLOCK_SIZE) };
        let mut block = s.spare.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default();
        block.clear();
        block.extend_from_slice(raw);
        block
    });
    let job = Job { stream: s, input, title_input: command.input, gains: command.gains, output: command.output, ticket: next };
    unsafe { std::ptr::write_volatile(&raw mut (*status).submitted, next) };
    if !ticket.is_null() {
        unsafe { ticket.write(next) };
    }
    if s.asynchronous {
        let before = s.in_flight.fetch_add(1, Ordering::AcqRel);
        s.peak_in_flight.fetch_max(before + 1, Ordering::Relaxed);
        if before != 0 {
            let late = LATE.fetch_add(1, Ordering::Relaxed);
            if late < 5 {
                tracing::warn!(
                    ticket = next,
                    "audio DSP: a block submitted while the stream's one before still runs on our threads (the title may see it complete late)"
                );
            }
        }
        let workers = workers();
        let sent = workers[s.id as usize % workers.len()].lock().unwrap_or_else(|e| e.into_inner()).send(job);
        if let Err(back) = sent {
            run(back.0);
        }
    } else {
        run(job);
    }
    S_OK
}

fn run(job: Job) {
    let Job { stream, input, title_input, gains, output, ticket } = job;
    let s = unsafe { &*stream };
    let mut result = S_OK;
    if !output.is_null() {
        let mut convolution = s.convolution.lock().unwrap_or_else(|e| e.into_inner());
        let given = match input.as_deref() {
            Some(copied) => Some(copied),
            None if !title_input.is_null() && convolution.is_some() => Some(unsafe { std::slice::from_raw_parts(title_input, BLOCK_SIZE) }),
            None => None,
        };
        match (convolution.as_mut(), given) {
            (Some(conv), Some(input)) => {
                let output = unsafe { std::slice::from_raw_parts_mut(output, BLOCK_SIZE) };
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if reverb_enabled() {
                        conv.process(input, output, gains);
                    } else {
                        dry_passthrough(input, output, gains);
                    }
                }));
                if ran.is_err() {
                    tracing::error!("audio DSP: a block panicked; it is silent and its stream's convolution is turned off");
                    output.fill(0.0);
                    *convolution = None;
                    result = E_FAIL;
                }
            }
            _ => {
                let samples = (s.frames * s.channels) as usize;
                unsafe { std::ptr::write_bytes(output, 0, samples) };
            }
        }
    }
    if let Some(block) = input {
        let mut spare = s.spare.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < SPARE_KEPT {
            spare.push(block);
        }
    }
    let status = s.status.get();
    unsafe {
        std::ptr::write_volatile(&raw mut (*status).result, result);
        fence(Ordering::Release);
        std::ptr::write_volatile(&raw mut (*status).completed, ticket);
    }
    if s.asynchronous {
        s.in_flight.fetch_sub(1, Ordering::Release);
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
pub(super) fn test_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind,
        options: 0,
        frames,
        channels,
        ir_floats: ir.len() as u32,
        ir: if ir.is_empty() {
            std::ptr::null()
        } else {
            ir.as_ptr()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::fft::{FFT_SIZE, IFFT_SCALE};
    use super::*;

    #[test]
    fn reverb_switch_defaults_on_and_accepts_off_values() {
        assert!(reverb_enabled_value(None));
        assert!(reverb_enabled_value(Some("1")));
        assert!(reverb_enabled_value(Some("true")));
        assert!(!reverb_enabled_value(Some("0")));
        assert!(!reverb_enabled_value(Some("off")));
        assert!(!reverb_enabled_value(Some(" false ")));
    }

    #[test]
    fn dry_bypass_preserves_input_and_gain_ramp() {
        let input = vec![1.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];
        dry_passthrough(&input, &mut output, [0.25, 0.75]);
        assert!((output[0] - 0.25).abs() < 1e-6);
        assert!((output[BLOCK_SIZE - 1] - (0.25 + 0.5 * 1023.0 / 1024.0)).abs() < 1e-6);
    }

    #[test]
    fn disconnecting_with_a_stream_active_keeps_the_connection_for_it() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(dsp_mem.as_mut_ptr().cast(), dsp_mem.len() as u32, 1, 4, 2, &mut dsp);
        assert_eq!(hr, S_OK);
        let ir = vec![0.5f32; FFT_SIZE];
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(*unsafe { &*dsp }.active.lock().unwrap(), 0);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn our_threads_follow_the_cpu() {
        assert_eq!(super::super::apu::threads_for(2, 4, 4), 1);
        assert_eq!(super::super::apu::threads_for(6, 4, 4), 1);
        assert_eq!(super::super::apu::threads_for(12, 4, 4), 3);
        assert_eq!(super::super::apu::threads_for(32, 4, 4), 4);
        assert_eq!(super::super::apu::threads_for(8, 8, 2), 1);
        assert_eq!(super::super::apu::threads_for(32, 8, 2), 2);
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        let dummy_ir = vec![1.0f32; FFT_SIZE];
        for (kind, frames, channels, ir) in [
            (CONVOLUTION, BLOCK_SIZE as u32, 2, &[][..]),
            (CONVOLUTION, 0x200, 1, dummy_ir.as_slice()),
            (2, BLOCK_SIZE as u32, 1, &[][..]),
        ] {
            let desc = test_desc(kind, frames, channels, ir);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = (frames * channels) as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples + 16];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output[..samples].iter().all(|&s| s == 0.0));
            assert!(output[samples..].iter().all(|&s| s == 1.0));

            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn active_mono_convolution_runs_through_submit_command() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                4,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];
        let cmd = Command {
            gains: [0.25, 0.75],
            input: input.as_ptr(),
            output: output.as_mut_ptr(),
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        let status = unsafe { &*status_ptr };
        assert_eq!(
            (status.submitted, status.completed, status.result),
            (1, 1, S_OK)
        );

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected = 2.0
                * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                * IFFT_SCALE
                * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: {sample} vs {expected}"
            );
        }

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn convolves_on_our_threads_as_at_once() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(XDspConnectWithMaximumStreamLimit(base.as_mut_ptr().cast(), 0x10_0000, 24, 8, 2, &mut dsp), S_OK);
        let ir: Vec<f32> = (0..8 * FFT_SIZE)
            .map(|i| ((i * 37 % 101) as f32 / 101.0 - 0.5) * (-(i as f32) / 4000.0).exp())
            .collect();
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let blocks = 40;
        let mut outputs = Vec::new();
        for on_threads in [false, true] {
            let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
            assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
            unsafe { (*stream).asynchronous = on_threads };
            assert!(unsafe { &(*stream).convolution }.lock().unwrap().is_some(), "not convolved");
            let mut all = Vec::new();
            for b in 0..blocks {
                let mut block: Vec<f32> = (0..BLOCK_SIZE)
                    .map(|i| (((i + 13 * b) * 7919 % 211) as f32 / 211.0 - 0.5) * if b % 9 == 4 { 0.0 } else { 1.0 })
                    .collect();
                let command = Command {
                    gains: [(b % 3) as f32 / 2.0, ((b + 1) % 3) as f32 / 2.0],
                    input: block.as_ptr(),
                    output: block.as_mut_ptr(),
                    reserved: 0,
                };
                let mut ticket = 0;
                assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
                assert_eq!(ticket, b as u32 + 1);
                let since = std::time::Instant::now();
                while unsafe { std::ptr::read_volatile(&raw const (*status).completed) } != ticket {
                    assert!(since.elapsed().as_secs() < 10, "block {b} never completed");
                    std::thread::yield_now();
                }
                fence(Ordering::Acquire);
                all.extend_from_slice(&block);
            }
            assert_eq!(XDspDeactivate(stream), S_OK);
            assert!(all.iter().any(|v| v.abs() > 1e-4), "silent");
            outputs.push(all);
        }
        assert!(
            outputs[0].iter().map(|v| v.to_bits()).eq(outputs[1].iter().map(|v| v.to_bits())),
            "differs on our threads"
        );
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn a_burst_of_blocks_stays_bounded_and_in_order() {
        let mut base = vec![0u8; 0x10_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(XDspConnectWithMaximumStreamLimit(base.as_mut_ptr().cast(), 0x10_0000, 24, 8, 2, &mut dsp), S_OK);
        let ir: Vec<f32> = (0..64 * FFT_SIZE)
            .map(|i| ((i * 53 % 97) as f32 / 97.0 - 0.5) * (-(i as f32) / 30000.0).exp())
            .collect();
        let desc = test_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let blocks = 16;
        let input = |b: usize| -> Vec<f32> {
            (0..BLOCK_SIZE).map(|i| ((i + 29 * b) * 6007 % 157) as f32 / 157.0 - 0.5).collect()
        };
        let mut outputs = Vec::new();
        for on_threads in [false, true] {
            let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
            assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
            unsafe { (*stream).asynchronous = on_threads };
            let inputs: Vec<Vec<f32>> = (0..blocks).map(input).collect();
            let mut outs: Vec<Vec<f32>> = (0..blocks).map(|_| vec![0.0; BLOCK_SIZE]).collect();
            for (b, (inp, out)) in inputs.iter().zip(outs.iter_mut()).enumerate() {
                let command = Command { gains: [1.0, 0.5], input: inp.as_ptr(), output: out.as_mut_ptr(), reserved: 0 };
                let mut ticket = 0;
                assert_eq!(XDspSubmitCommand(stream, &command, &mut ticket), S_OK);
                assert_eq!(ticket, b as u32 + 1);
            }
            let since = std::time::Instant::now();
            while unsafe { std::ptr::read_volatile(&raw const (*status).completed) } != blocks as u32 {
                assert!(since.elapsed().as_secs() < 30, "the burst never completed");
                std::thread::yield_now();
            }
            fence(Ordering::Acquire);
            let s = unsafe { &*stream };
            if on_threads {
                let peak = s.peak_in_flight.load(Ordering::Relaxed);
                assert!(peak <= MAX_IN_FLIGHT, "{peak} blocks in flight at once");
                let spare = s.spare.lock().unwrap();
                assert!(spare.len() <= SPARE_KEPT, "{} input copies kept", spare.len());
                let kept: usize = spare.iter().map(Vec::capacity).sum();
                assert!(kept <= SPARE_KEPT * BLOCK_SIZE, "{kept} samples kept");
            }
            assert_eq!(XDspDeactivate(stream), S_OK);
            let all: Vec<f32> = outs.concat();
            assert!(all.iter().any(|v| v.abs() > 1e-4), "silent");
            outputs.push(all);
        }
        assert!(
            outputs[0].iter().map(|v| v.to_bits()).eq(outputs[1].iter().map(|v| v.to_bits())),
            "a burst on our threads differs from each block at once"
        );
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(StreamDesc, 28, {
            kind: 0,
            options: 4,
            frames: 8,
            channels: 12,
            ir_floats: 16,
            ir: 20,
        });
        assert_layout!(Status, 16, {
            submitted: 0,
            completed: 4,
            reserved: 8,
            result: 12,
        });
        assert_layout!(Command, 32, {
            gains: 0,
            input: 8,
            output: 16,
            reserved: 24,
        });
    }
}
