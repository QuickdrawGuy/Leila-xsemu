#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use opus_pure::OpusDecoder;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

const E_FAIL: i32 = 0x8000_4005_u32 as i32;

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    per_stream: u32,
    asynchronous: bool,
    shared: Arc<Shared>,
    state: Mutex<State>,
}

struct Shared {
    event: usize,
    options: u32,
    process: u32,
    chunk: usize,
    streams: Vec<Mutex<Option<Box<Stream>>>>,
    spare: Mutex<Vec<(usize, Box<Stream>)>>,
    in_flight: AtomicU32,
    owed: AtomicU32,
}

struct State {
    queued: Vec<u32>,
    results: VecDeque<Arc<Slot>>,
    commands: u32,
    dequeued: u32,
}

struct Slot {
    signal: bool,
    done: AtomicBool,
    result: Mutex<ApuResult>,
}

impl Slot {
    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

enum Command {
    Activate { channels: u32, start_pitch: f32 },
    Deactivate,
    Reset { decoder_only: bool },
    Notify,
    Process(Process),
}

struct Job {
    shared: Arc<Shared>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    connection: usize,
    stream: usize,
    signal: bool,
    wake_owed: bool,
    command: Command,
    slot: Arc<Slot>,
}

unsafe impl Send for Job {}

pub(crate) fn audio_pool_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var("LEILA_AUDIO_POOL") {
            Err(_) => true,
            Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        };
        if !on {
            tracing::info!("audio: stream and voice buffer reuse off (LEILA_AUDIO_POOL)");
        }
        on
    })
}

pub(crate) fn asynchronous() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !cfg!(test) && std::env::var("LEILA_AUDIO_ASYNC").map_or(true, |v| v.trim() != "0");
        tracing::info!(on, "audio: Opus decode and DSP convolution on our own threads (LEILA_AUDIO_ASYNC)");
        on
    })
}

fn threads() -> usize {
    threads_for(std::thread::available_parallelism().map_or(4, |n| n.get()), 4, 4)
}

pub(crate) fn threads_for(cpus: usize, per: usize, most: usize) -> usize {
    (cpus / per).clamp(1, most)
}

fn workers() -> &'static [Mutex<Sender<Job>>] {
    static WORKERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        (0..threads())
            .map(|i| {
                let (tx, rx) = channel::<Job>();
                std::thread::Builder::new()
                    .name(format!("leila-apu-{i}"))
                    .spawn(move || {
                        match super::audio::audio_worker_start() {
                            Some(raised) => tracing::debug!(raised, "audio decoder thread started"),
                            None => raise_priority(),
                        }
                        while let Ok(job) = rx.recv() {
                            run(job);
                        }
                    })
                    .expect("audio decoder thread");
                Mutex::new(tx)
            })
            .collect()
    })
}

fn raise_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

thread_local! {
    static PCM: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

fn run(job: Job) {
    let Job { shared, connection, stream, signal, wake_owed, command, slot } = job;
    let before = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(&shared, connection, stream, command, before)));
    let result = ran.unwrap_or_else(|_| {
        tracing::error!(stream, "audio decoder: a command panicked; it fails and its stream is deactivated");
        *shared.streams[stream].lock().unwrap_or_else(|e| e.into_inner()) = None;
        ApuResult { error: E_FAIL, ..before }
    });
    report(&result.id, shared.process, &result);
    *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = result;
    if signal {
        shared.owed.fetch_add(1, Ordering::AcqRel);
    }
    slot.done.store(true, Ordering::Release);
    if shared.event != 0 && (signal || (wake_owed && shared.owed.load(Ordering::Acquire) != 0)) {
        unsafe { SetEvent(shared.event as HANDLE) };
    }
    shared.in_flight.fetch_sub(1, Ordering::AcqRel);
}

fn execute(shared: &Shared, connection: usize, stream: usize, command: Command, before: ApuResult) -> ApuResult {
    let mut result = before;
    {
        let mut slot = shared.streams[stream].lock().unwrap_or_else(|e| e.into_inner());
        match command {
            Command::Activate { channels, start_pitch } => {
                tracing::debug!(stream, channels, process = shared.process, "audio stream activated");
                if slot.is_some() {
                    result.error = ALREADY_ACTIVE;
                } else {
                    let kept = if audio_pool_on() {
                        let mut spare = shared.spare.lock().unwrap_or_else(|e| e.into_inner());
                        let at = kept_for(&spare, stream, channels as usize, threads(), super::soundlean::on());
                        let kept = at.map(|at| spare.swap_remove(at).1);
                        drop(spare);
                        kept.map(|mut s| {
                            s.restart(start_pitch);
                            s
                        })
                    } else {
                        None
                    };
                    if let Some(s) = kept {
                        *slot = Some(s);
                        result.error = S_OK;
                    } else {
                        match Stream::new(shared.process, channels, start_pitch) {
                            Some(s) => {
                                *slot = Some(Box::new(s));
                                result.error = S_OK;
                            }
                            None => {
                                tracing::warn!(stream, channels, process = shared.process, "audio decoder: a stream of these channels is not taken");
                                result.error = E_INVALIDARG;
                            }
                        }
                    }
                }
            }
            Command::Deactivate => {
                if let Some(s) = slot.take()
                    && audio_pool_on()
                {
                    shared.spare.lock().unwrap_or_else(|e| e.into_inner()).push((stream, s));
                }
                #[cfg(feature = "diagnostics")]
                opus_log(connection, stream, None);
            }
            Command::Reset { decoder_only } => {
                if let Some(s) = slot.as_mut() {
                    s.reset(decoder_only);
                }
            }
            Command::Notify => {}
            Command::Process(command) => {
                PCM.with_borrow_mut(|pcm| match slot.as_deref_mut() {
                    Some(Stream { decoder: Some(d), converter: None }) => {
                        process(d, shared.options, &command, pcm, &mut result);
                    }
                    Some(s) => s.convert(shared.options, shared.chunk, &command, pcm, &mut result),
                    None => result.error = INVALID_STREAM,
                });
                #[cfg(feature = "diagnostics")]
                opus_log(connection, stream, Some(result.frames));
            }
        }
    }
    let _ = connection;
    result
}

fn kept_for(
    spare: &[(usize, Box<Stream>)],
    stream: usize,
    channels: usize,
    threads: usize,
    near: bool,
) -> Option<usize> {
    let any = || spare.iter().rposition(|(_, s)| s.channels() == channels);
    if !near {
        return any();
    }
    let same = spare.iter().rposition(|(was, s)| was % threads == stream % threads && s.channels() == channels);
    let at = same.or_else(any);
    super::soundlean::count(&super::soundlean::DECODERS_TAKEN, usize::from(at.is_some()));
    super::soundlean::count(&super::soundlean::DECODERS_NEAR, usize::from(same.is_some()));
    at
}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        per_stream: input.commands_per_stream,
        asynchronous: asynchronous(),
        shared: Arc::new(Shared {
            event: event as usize,
            options: input.options,
            process: input.process,
            chunk: input.frames_per_output as usize,
            streams: (0..streams).map(|_| Mutex::new(None)).collect(),
            spare: Mutex::new(Vec::with_capacity(streams)),
            in_flight: AtomicU32::new(0),
            owed: AtomicU32::new(0),
        }),
        state: Mutex::new(State {
            queued: vec![0; streams],
            results: VecDeque::new(),
            commands: 0,
            dequeued: 0,
        }),
    });
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    let connection = unsafe { Box::from_raw(handle) };
    super::dsp::wait_until_none(&connection.shared.in_flight, "audio decoder: disconnect");
    if connection.shared.event != 0 {
        unsafe { CloseHandle(connection.shared.event as HANDLE) };
    }
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    super::audio::sound_thread_seen();
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let mut state = lock(connection);
    let stream = id.stream as usize;
    if stream >= state.queued.len() {
        return INVALID_STREAM;
    }
    if state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    let command = match id.kind {
        ACTIVATE => {
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            Command::Activate { channels: activate.channels, start_pitch: activate.start_pitch }
        }
        DEACTIVATE => Command::Deactivate,
        RESET => Command::Reset { decoder_only: id.options & RESET_DECODER != 0 },
        NOTIFY => Command::Notify,
        PROCESS => Command::Process(unsafe { command.cast::<Process>().read_unaligned() }),
        _ => return INVALID_COMMAND,
    };
    let slot = Arc::new(Slot {
        signal: id.options & SIGNAL != 0,
        done: AtomicBool::new(false),
        result: Mutex::new(ApuResult {
            id,
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 0,
            output_length: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: 0,
            input: std::ptr::null(),
        }),
    });
    let job = Job {
        shared: connection.shared.clone(),
        connection: handle as usize,
        stream,
        signal: id.options & SIGNAL != 0,
        wake_owed: connection.asynchronous,
        command,
        slot: slot.clone(),
    };
    state.queued[stream] += 1;
    state.commands = state.commands.wrapping_add(1);
    state.results.push_back(slot);
    if !total.is_null() {
        unsafe { total.write(state.commands) };
    }
    connection.shared.in_flight.fetch_add(1, Ordering::AcqRel);
    if connection.asynchronous {
        let workers = workers();
        let sent = workers[stream % workers.len()].lock().unwrap_or_else(|e| e.into_inner()).send(job);
        if let Err(std::sync::mpsc::SendError(job)) = sent {
            run(job);
        }
    } else {
        run(job);
    }
    drop(state);
    S_OK
}

fn first_time(seen: &AtomicBool) -> bool {
    !seen.load(Ordering::Relaxed) && !seen.swap(true, Ordering::Relaxed)
}

fn report(id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (id.kind, id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 && first_time(&DECODED) {
            tracing::info!(process, frames, bytes, "audio decoder: first packet decoded");
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

struct Stream {
    decoder: Option<OpusDecoder>,
    converter: Option<Converter>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusDecoder::new(48_000, channels).ok()?),
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream { decoder, converter })
    }

    fn channels(&self) -> usize {
        match (&self.decoder, &self.converter) {
            (Some(d), _) => d.channels(),
            (None, Some(c)) => c.channels,
            (None, None) => 0,
        }
    }

    fn restart(&mut self, start_pitch: f32) {
        if let Some(d) = &mut self.decoder {
            let _ = d.reset_state();
        }
        if let Some(c) = &mut self.converter {
            c.restart(start_pitch);
        }
    }

    fn reset(&mut self, decoder_only: bool) {
        if let Some(d) = &mut self.decoder {
            let _ = d.reset_state();
        }
        if let Some(c) = &mut self.converter
            && !decoder_only
        {
            c.reset();
        }
    }

    fn convert(
        &mut self,
        options: u32,
        chunk: usize,
        command: &Process,
        pcm: &mut Vec<f32>,
        result: &mut ApuResult,
    ) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input_length > 0 && input.is_null()) {
            result.error = E_INVALIDARG;
            return;
        }
        if input_length > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
            match &mut self.decoder {
                Some(decoder) => {
                    let Some(kept) = decode_into_scratch(
                        decoder,
                        bytes,
                        pcm,
                        command.first_frame,
                        command.frame_count as usize,
                    ) else {
                        result.error = BAD_PACKET;
                        return;
                    };
                    converter.input.extend_from_slice(kept);
                }
                None => {
                    let chunks = bytes.as_chunks::<4>().0;
                    let count = chunks.len() / channels;
                    converter.input.reserve(count * channels);
                    if options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                        for i in 0..count {
                            converter.input.push(f32::from_le_bytes(chunks[i]));
                            converter.input.push(f32::from_le_bytes(chunks[count + i]));
                        }
                    } else {
                        converter.input.extend(
                            chunks[..count * channels]
                                .iter()
                                .map(|b| f32::from_le_bytes(*b)),
                        );
                    }
                }
            }
        }
        let total_input_frames = converter.input_frames();
        let used = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = used.min(total_input_frames);

        let deinterleaved = options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let ready = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if ready >= chunk { chunk } else if flush { ready } else { 0 };
        let room = output_length as usize / 4;
        give = give.min(if deinterleaved { room.saturating_sub(chunk).min(chunk) } else { room / channels });
        let write = |at: usize, v: f32| unsafe { output.add(at * 4).cast::<[u8; 4]>().write_unaligned(v.to_le_bytes()) };
        if deinterleaved {
            let mut out = converter.output.drain(..give * 2);
            for i in 0..give {
                if let (Some(l), Some(r)) = (out.next(), out.next()) {
                    write(i, l);
                    write(chunk + i, r);
                }
            }
        } else {
            for (i, sample) in converter.output.drain(..give * channels).enumerate() {
                write(i, sample);
            }
        }
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk { MORE_OUTPUT_AVAILABLE } else { NEED_MORE_INPUT };
        let kept = converter.input_frames() as u64;
        result.state_data = (left as u64).min(0xffff) | (used_here as u64).min(0xffff) << 16 | kept.min(0xffff) << 48;
    }
}

const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

const PITCHES: std::ops::RangeInclusive<f32> = 0.125..=8.0;

struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    input: Vec<f32>,
    input_head: usize,
    pos: f64,
    output: VecDeque<f32>,
}

impl Converter {
    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = if start_pitch.is_finite() { start_pitch.clamp(*PITCHES.start(), *PITCHES.end()) } else { 1.0 };
        Converter {
            channels,
            start_pitch,
            pitch: start_pitch,
            input: Vec::new(),
            input_head: 0,
            pos: 0.0,
            output: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.pitch = self.start_pitch;
        self.input.clear();
        self.input_head = 0;
        self.pos = 0.0;
        self.output.clear();
    }

    fn restart(&mut self, start_pitch: f32) {
        self.start_pitch = if start_pitch.is_finite() {
            start_pitch.clamp(*PITCHES.start(), *PITCHES.end())
        } else {
            1.0
        };
        self.reset();
    }

    fn input_frames(&self) -> usize {
        (self.input.len() - self.input_head) / self.channels
    }

    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let active = &self.input[self.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { self.pitch };
        let ramp = ramp.abs();
        if self.pitch == 1.0 && target == 1.0 && ramp == 0.0 && self.pos.to_bits() == 0 && frames > 1 {
            let used = frames - 1;
            Self::append_unity(&mut self.output, active, used * channels, channels);
            self.input_head += used * channels;
            self.compact_input();
            return used;
        }
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                self.output.push_back(a + (b - a) * t);
            }
            self.pos += f64::from(self.pitch);
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let used = (self.pos as usize).min(frames);
        self.input_head += used * channels;
        self.pos -= used as f64;
        self.compact_input();
        used
    }

    #[inline(never)]
    fn append_unity(output: &mut VecDeque<f32>, active: &[f32], samples: usize, channels: usize) {
        output.extend(
            active[..samples]
                .iter()
                .zip(&active[channels..])
                .map(|(&a, &b)| a + (b - a) * 0.0),
        );
    }

    fn compact_input(&mut self) {
        if self.input_head == 0 {
            return;
        }
        let remaining = self.input.len() - self.input_head;
        if remaining == 0 {
            self.input.clear();
            self.input_head = 0;
        } else if self.input_head * 2 >= self.input.len() {
            self.input.copy_within(self.input_head.., 0);
            self.input.truncate(remaining);
            self.input_head = 0;
        }
    }
}

#[cfg(feature = "diagnostics")]
fn opus_log(connection: usize, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(ms) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let key = (connection, stream);
    let Some(frames) = frames else {
        log.1.remove(&key);
        return;
    };
    *log.1.entry(key).or_default() += u64::from(frames);
    if log.0.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

fn decode_into_scratch<'a>(
    decoder: &mut OpusDecoder,
    packet: &[u8],
    pcm: &'a mut Vec<f32>,
    first_frame: u32,
    max_frames: usize,
) -> Option<&'a [f32]> {
    let channels = decoder.channels();
    let needed = MAX_FRAMES * channels;
    if pcm.len() < needed {
        pcm.resize(needed, 0.0);
    }
    let decoded = decoder.decode(packet, MAX_FRAMES, &mut pcm[..needed]).ok()?;
    let first = (first_frame as usize).min(decoded);
    let count = (decoded - first).min(max_frames);
    Some(&pcm[first * channels..(first + count) * channels])
}

fn process(
    decoder: &mut OpusDecoder,
    options: u32,
    command: &Process,
    pcm: &mut Vec<f32>,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let max_frames = (command.frame_count as usize).min(output_length as usize / (4 * channels));
    let Some(kept) = decode_into_scratch(decoder, packet, pcm, command.first_frame, max_frames) else {
        result.error = BAD_PACKET;
        return;
    };
    let frames = kept.len() / channels;
    let bytes = kept.len() * 4;
    if bytes > 0 {
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let mut state = lock(unsafe { &*handle });
    if !state.results.front().is_some_and(|s| s.is_done()) {
        return PENDING_RESULTS;
    }
    let Some(slot) = state.results.pop_front() else {
        return PENDING_RESULTS;
    };
    if slot.signal {
        unsafe { &*handle }.shared.owed.fetch_sub(1, Ordering::AcqRel);
    }
    let result = *slot.result.lock().unwrap_or_else(|e| e.into_inner());
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        unsafe { total.write(state.dequeued) };
    }
    state.results.iter().take_while(|s| s.is_done()).count() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn a_kept_decoder_goes_to_its_own_thread_first() {
        let kept = |list: &[(usize, u32)]| -> Vec<(usize, Box<Stream>)> {
            list.iter().map(|&(was, channels)| (was, Box::new(Stream::new(DECODE_OPUS, channels, 1.0).unwrap()))).collect()
        };
        let spare = kept(&[(1, 1), (5, 2), (9, 1), (2, 1), (3, 2)]);
        assert_eq!(kept_for(&spare, 13, 1, 4, false), Some(3));
        assert_eq!(kept_for(&spare, 13, 2, 4, false), Some(4));
        assert_eq!(kept_for(&spare, 13, 1, 4, true), Some(2));
        assert_eq!(kept_for(&spare, 13, 2, 4, true), Some(1));
        assert_eq!(kept_for(&spare, 4, 1, 4, true), Some(3));
        assert_eq!(kept_for(&[], 4, 1, 4, true), None);
        println!("a stream is {} bytes, a slot of one {}", size_of::<Stream>(), size_of::<Mutex<Option<Box<Stream>>>>());
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        let mut c = Converter::new(1, 1.0);
        c.input.extend((0..100).map(|i| i as f32));
        assert_eq!(c.run(1.0, 0.0), 99);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), (0..99).map(|i| i as f32).collect::<Vec<_>>());
        let mut c = Converter::new(2, 2.0);
        c.input.extend((0..200).flat_map(|i| [i as f32, -(i as f32)]));
        c.run(2.0, 0.0);
        assert_eq!(c.output.len() / 2, 100);
        assert_eq!((c.output[2], c.output[3]), (2.0, -2.0));
        let mut c = Converter::new(1, 0.5);
        c.input.extend([0.0, 1.0, 2.0]);
        c.run(0.5, 0.0);
        assert_eq!(c.output.iter().copied().collect::<Vec<_>>(), [0.0, 0.5, 1.0, 1.5]);
        let mut c = Converter::new(1, 1.0);
        c.input.extend(std::iter::repeat_n(0.0, 50));
        c.run(1.5, 0.01);
        assert!((c.pitch - 1.4).abs() < 0.02 || c.pitch == 1.5, "{}", c.pitch);
        c.input.extend(std::iter::repeat_n(0.0, 500));
        c.run(1.5, 0.01);
        assert_eq!(c.pitch, 1.5);
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn reference_run(converter: &mut Converter, target: f32, ramp: f32) -> usize {
        let channels = converter.channels;
        let active = &converter.input[converter.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() { target.clamp(*PITCHES.start(), *PITCHES.end()) } else { converter.pitch };
        let ramp = ramp.abs();
        while (converter.pos as usize) + 1 < frames {
            let i = converter.pos as usize;
            let t = (converter.pos - i as f64) as f32;
            for c in 0..channels {
                let (a, b) = (active[i * channels + c], active[(i + 1) * channels + c]);
                converter.output.push_back(a + (b - a) * t);
            }
            converter.pos += f64::from(converter.pitch);
            converter.pitch = if ramp == 0.0 {
                target
            } else if converter.pitch < target {
                (converter.pitch + ramp).min(target)
            } else {
                (converter.pitch - ramp).max(target)
            };
        }
        let used = (converter.pos as usize).min(frames);
        converter.input_head += used * channels;
        converter.pos -= used as f64;
        converter.compact_input();
        used
    }

    #[test]
    fn unity_span_matches_general_conversion_and_retained_state() {
        for channels in [1, 2] {
            for phase in [0.0f64, -0.0, 0.5, 1.25, 7.0] {
                for start_pitch in [0.125, 0.5, 1.0, 8.0] {
                    let mut got = Converter::new(channels, start_pitch);
                    let mut expected = Converter::new(channels, start_pitch);
                    got.pos = phase;
                    expected.pos = phase;
                    let values = [0.0, -0.0, f32::from_bits(1), -f32::from_bits(1),
                        0.25, -0.75, f32::MAX, -f32::MAX, f32::INFINITY,
                        f32::NEG_INFINITY, f32::from_bits(0x7fc01234),
                        f32::from_bits(0x7f801234)];
                    for step in 0..32 {
                        let frames = [0, 1, 2, 256, 960, 1024, 3, 0][step % 8];
                        let input = (0..frames * channels).map(|i| values[(i + step) % values.len()]);
                        got.input.extend(input.clone());
                        expected.input.extend(input);
                        let (target, ramp) = match step % 8 {
                            0..=3 => (1.0, 0.0),
                            4 => (0.5, 0.0),
                            5 => (1.0, 0.125),
                            6 => (f32::NAN, 0.0),
                            _ => (1.0, f32::NAN),
                        };
                        assert_eq!(got.run(target, ramp), reference_run(&mut expected, target, ramp));
                        assert_eq!(got.pitch.to_bits(), expected.pitch.to_bits());
                        assert_eq!(got.pos.to_bits(), expected.pos.to_bits());
                        assert_eq!(got.input_frames(), expected.input_frames());
                        assert!(got.input[got.input_head..].iter().zip(&expected.input[expected.input_head..])
                            .all(|(a,b)| a.to_bits() == b.to_bits()));
                        assert_eq!(got.output.len(), expected.output.len());
                        assert!(got.output.iter().zip(&expected.output).all(|(a,b)| a.to_bits() == b.to_bits()),
                            "channels={channels} phase={phase:?} start_pitch={start_pitch} step={step}");
                        let take = if step % 3 == 0 { got.output.len() / 2 } else { got.output.len() };
                        got.output.drain(..take);
                        expected.output.drain(..take);
                        if step % 13 == 12 {
                            got.reset();
                            expected.reset();
                        }
                    }
                }
            }
        }
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: chunk, options };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        (handle, output.memory.cast())
    }

    fn run(handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        }
    }

    #[test]
    fn pcm_converts_in_whole_outputs() {
        let bad = ConnectInput { process: CONVERT_PCM, streams: 1, commands_per_stream: 1, memory: 0x1000, frames_per_output: 300, options: 0 };
        let mut out = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut h = std::ptr::null_mut();
        assert_eq!(XApuConnect(&bad, &mut out, &mut h), E_INVALIDARG);

        for deinterleaved in [false, true] {
            let options = if deinterleaved { DEINTERLEAVED_OUTPUT } else { 0 };
            let (handle, base) = connect(CONVERT_PCM, 256, options);
            let start = activate(0, 2, 1.0);
            let error = run(handle, (&raw const start).cast()).error;
            assert_eq!(error, S_OK);
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
            unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            let first = run(handle, (&raw const command).cast());
            let (error, given, state, data) = (first.error, first.frames, first.state, first.state_data);
            assert_eq!((error, given, state & NEED_MORE_INPUT), (S_OK, 0, NEED_MORE_INPUT));
            assert_eq!(data & 0xffff, 199, "converted and kept");
            let second = run(handle, (&raw const command).cast());
            let (given, state, data) = (second.frames, second.state, second.state_data);
            assert_eq!((given, state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(data & 0xffff, 143);
            let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512) };
            let frame = |i: usize| if deinterleaved { (pcm[i], pcm[256 + i]) } else { (pcm[2 * i], pcm[2 * i + 1]) };
            for i in [0, 1, 199, 200, 255] {
                assert_eq!(frame(i), ((i % 200) as f32, -((i % 200) as f32)), "frame {i}");
            }
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(handle, (&raw const command).cast());
            let given = flushed.frames;
            assert_eq!(given, 143);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let start = activate(1, 1, 2.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        let result = run(handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decode_convert_opus_drains_and_flushes_empty_input_without_plc() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let (handle, base) = connect(DECODE_CONVERT_OPUS, 256, 0);
        let start = activate(1, 1, 1.0);
        let error = run(handle, (&raw const start).cast()).error;
        assert_eq!(error, S_OK);
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let mut command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: n as u32,
            input: base,
            output_length: 256 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        let first = run(handle, (&raw const command).cast());
        let (error, frames, state, kept_after_first) = (
            first.error,
            first.frames,
            first.state,
            (first.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_ne!(state & MORE_OUTPUT_AVAILABLE, 0);
        assert!(kept_after_first >= 512, "expected multiple buffered chunks, got {kept_after_first}");

        command.input = std::ptr::null();
        command.input_length = 0;
        let drain_null = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_second) = (
            drain_null.error,
            drain_null.frames,
            (drain_null.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_second, kept_after_first - 256);

        command.input = base;
        let drain_empty = run(handle, (&raw const command).cast());
        let (error, frames, kept_after_third) = (
            drain_empty.error,
            drain_empty.frames,
            (drain_empty.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames), (S_OK, 256));
        assert_eq!(kept_after_third, kept_after_second - 256);

        command.id.options = FLUSH;
        command.input = std::ptr::null();
        let flushed = run(handle, (&raw const command).cast());
        let (error, frames, left) = (
            flushed.error,
            flushed.frames,
            (flushed.state_data & 0xffff) as u32,
        );
        assert_eq!((error, frames, left), (S_OK, kept_after_third, 0));

        command.id.options = 0;
        command.input_length = 4;
        let bad = run(handle, (&raw const command).cast());
        assert_eq!({ bad.error }, E_INVALIDARG);

        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), 2);

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001);

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32),
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, res.as_mut_ptr()), S_OK);
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    #[test]
    fn converter_compacts_input_lazily_and_reuses_capacity() {
        let mut conv = Converter::new(2, 1.0);
        for f in 0..8 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        let cap_before = conv.input.capacity();
        let used = conv.run(1.0, 0.0);
        assert_eq!(used, 7);
        assert_eq!(conv.input_head, 0, ">= half consumed should trigger compaction");
        assert_eq!(conv.input_frames(), 1);
        assert_eq!(&conv.input, &[7.0, -7.0]);
        assert_eq!(conv.input.capacity(), cap_before);

        for f in 8..20 {
            conv.input.push(f as f32);
            conv.input.push(-(f as f32));
        }
        conv.input_head = 0;
        conv.input_head = 4;
        conv.compact_input();
        assert_eq!(conv.input_head, 4, "prefix under half stays unshifted");
        assert_eq!(conv.input_frames(), 11);

        conv.reset();
        assert_eq!(conv.input_head, 0);
        assert_eq!(conv.input_frames(), 0);
        assert!(conv.output.is_empty());
    }

    #[test]
    fn a_kept_stream_starts_as_new() {
        let (handle, base) = connect(CONVERT_PCM, 256, 0);
        let frames = 200usize;
        let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
        unsafe { std::ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4) };
        let command = Process {
            id: id(PROCESS, 0),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: frames as u32,
            input_length: (samples.len() * 4) as u32,
            input: base,
            output_length: 256 * 2 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        let start = activate(0, 2, 0.5);
        let err = run(handle, (&raw const start).cast()).error;
        assert_eq!(err, S_OK);
        let err = run(handle, (&raw const command).cast()).error;
        assert_eq!(err, S_OK);
        let stop = id(DEACTIVATE, 0);
        let err = run(handle, (&raw const stop).cast()).error;
        assert_eq!(err, S_OK);
        let again = activate(0, 2, 1.0);
        let err = run(handle, (&raw const again).cast()).error;
        assert_eq!(err, S_OK);
        let err = run(handle, (&raw const command).cast()).error;
        assert_eq!(err, S_OK);
        let mut flush = command;
        flush.id.options = FLUSH;
        flush.input_length = 0;
        let flushed = run(handle, (&raw const flush).cast());
        let (error, frames) = (flushed.error, flushed.frames);
        assert_eq!(error, S_OK);
        assert_eq!(frames, 199, "pitch-1 conversion of the new activation only");
        let pcm = unsafe { std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 199 * 2) };
        assert_eq!((pcm[0], pcm[1]), (0.0, 0.0));
        assert_eq!((pcm[198 * 2], pcm[198 * 2 + 1]), (198.0, -198.0));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decode_into_scratch_reuses_buffer_without_shrinking() {
        let tone: Vec<f32> = (0..960)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let mut decoder = OpusDecoder::new(48_000, 1).unwrap();
        let mut scratch = Vec::new();
        let first_len = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 0, 960)
            .expect("first decode")
            .len();
        assert_eq!(first_len, 960);
        let cap = scratch.capacity();
        let ptr = scratch.as_ptr();
        assert!(cap >= MAX_FRAMES);

        let second = decode_into_scratch(&mut decoder, &packet[..n], &mut scratch, 10, 100)
            .expect("second decode");
        assert_eq!(second.len(), 100);
        assert_eq!(scratch.capacity(), cap);
        assert_eq!(scratch.as_ptr(), ptr, "scratch buffer should be reused in place");
    }

    #[test]
    fn decodes_on_our_threads_in_command_order() {
        let tone: Vec<f32> =
            (0..960 * 2).map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        let decode = |asynchronous: bool| -> (Vec<(u32, u32, i32, u32)>, Vec<u8>) {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 8,
                commands_per_stream: 4,
                memory: 0x8_0000,
                frames_per_output: 0,
                options: 0,
            };
            let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            unsafe { (*handle).asynchronous = asynchronous };
            let base = output.memory.cast::<u8>();
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            for stream in 0..8u32 {
                let a = activate(stream, 2, 1.0);
                assert_eq!(XApuEnqueueCommand(handle, (&raw const a).cast(), std::ptr::null_mut()), S_OK);
                let process = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count: 960,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: base.wrapping_add(0x1000 + stream as usize * 0x2000),
                };
                assert_eq!(XApuEnqueueCommand(handle, (&raw const process).cast(), std::ptr::null_mut()), S_OK);
            }
            let mut got = Vec::new();
            let started = std::time::Instant::now();
            while got.len() < 16 {
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                match XApuDequeueResult(handle, res.as_mut_ptr()) {
                    S_OK => {
                        let r = unsafe { res.assume_init() };
                        got.push((r.id.kind, r.id.stream, r.error, r.frames));
                    }
                    PENDING_RESULTS => {
                        assert!(started.elapsed().as_secs() < 10, "results never came");
                        std::thread::yield_now();
                    }
                    e => panic!("dequeue {e:#x}"),
                }
            }
            let out = unsafe { std::slice::from_raw_parts(base.add(0x1000), 8 * 0x2000) }.to_vec();
            assert_eq!(XApuDisconnect(handle), S_OK);
            (got, out)
        };
        let (on_title, out_title) = decode(false);
        let (on_ours, out_ours) = decode(true);
        let expected: Vec<_> = (0..8u32).flat_map(|s| [(ACTIVATE, s, S_OK, 0), (PROCESS, s, S_OK, 960)]).collect();
        assert_eq!(on_title, expected);
        assert_eq!(on_ours, expected);
        assert!(out_title == out_ours, "the same frames decoded on either thread");
    }
    #[test]
    fn a_signalled_result_behind_a_slower_one_still_wakes_the_title() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let input = ConnectInput { process: DECODE_OPUS, streams: 2, commands_per_stream: 4, memory: 0x1_0000, frames_per_output: 0, options: RESULT_EVENT };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let connection = unsafe { &*handle };
        let event = connection.shared.event as HANDLE;
        let set = || unsafe { WaitForSingleObject(event, 0) } == 0;
        let queue = |stream: u32, signal: bool| {
            let mut command = id(NOTIFY, stream);
            command.options = if signal { SIGNAL } else { 0 };
            let slot = Arc::new(Slot {
                signal,
                done: AtomicBool::new(false),
                result: Mutex::new(ApuResult {
                    id: command,
                    state: 0,
                    state_data: 0,
                    usec: 0,
                    error: S_OK,
                    frames: 0,
                    output_length: 0,
                    output: std::ptr::null_mut(),
                    pitch: 1.0,
                    input_length: 0,
                    input: std::ptr::null(),
                }),
            });
            let mut state = lock(connection);
            state.queued[stream as usize] += 1;
            state.results.push_back(slot.clone());
            connection.shared.in_flight.fetch_add(1, Ordering::AcqRel);
            Job { shared: connection.shared.clone(), connection: 0, stream: stream as usize, signal, wake_owed: true, command: Command::Notify, slot }
        };
        let dequeue = || {
            let mut out = std::mem::MaybeUninit::<ApuResult>::zeroed();
            XApuDequeueResult(handle, out.as_mut_ptr())
        };
        let slow = queue(0, false);
        let fast = queue(1, true);
        super::run(fast);
        assert!(set(), "the signalled command sets the event");
        assert_eq!(dequeue(), PENDING_RESULTS, "its result waits behind the unfinished one");
        super::run(slow);
        assert!(set(), "the one ahead finishing wakes the title again, a signalled result being owed");
        assert_eq!(dequeue(), S_OK);
        assert_eq!(dequeue(), S_OK);
        assert_eq!(connection.shared.owed.load(Ordering::Acquire), 0);
        let after = queue(0, false);
        super::run(after);
        assert!(!set(), "nothing owed: an unsignalled command does not wake it");
        assert_eq!(dequeue(), S_OK);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }

    #[test]
    fn first_time_is_true_only_for_the_first_caller() {
        use std::sync::atomic::AtomicBool;
        let seen = AtomicBool::new(false);
        assert!(super::first_time(&seen));
        assert!(!super::first_time(&seen));
        assert!(!super::first_time(&seen));
        assert!(!super::first_time(&AtomicBool::new(true)));
    }
}
