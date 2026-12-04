use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadBasicInformation};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT_FULL_AMD64, GetThreadContext, IMAGEHLP_LINE64, ReadProcessMemory, RtlLookupFunctionEntry, SYMBOL_INFO,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetThreadTimes, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::crash::{Aligned16, unwind_copy};

const DEPTH: usize = 48;
const COPY_BYTES: usize = 256 << 10;
const COPY_SLACK: usize = 64 << 10;
const LIST_EVERY: Duration = Duration::from_secs(1);
const WRITE_EVERY: Duration = Duration::from_secs(20);
const TOP: usize = 60;
const DEFAULT_THREADS: &str = "leila-submit,leila-list,leila-relay";
const FINISH_WAIT: Duration = Duration::from_secs(3);

static STOP: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq)]
struct Asked {
    hz: u32,
    prefixes: Vec<String>,
    title: bool,
}

fn asked(hz: Option<&str>, threads: Option<&str>) -> Asked {
    let hz = hz.and_then(|v| v.trim().parse::<u32>().ok()).filter(|hz| (1..=10_000).contains(hz)).unwrap_or(1000);
    let list = threads.filter(|v| !v.trim().is_empty()).unwrap_or(DEFAULT_THREADS);
    let mut prefixes: Vec<String> = list.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect();
    let title = prefixes.iter().any(|p| p == "title");
    prefixes.retain(|p| p != "title");
    Asked { hz, prefixes, title }
}

fn group_of(name: &str) -> String {
    let stem = name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches(['-', '_', ' ', '#']);
    if stem.is_empty() { "unnamed".to_owned() } else { stem.to_owned() }
}

fn wanted(name: &str, title_thread: bool, asked: &Asked) -> Option<String> {
    if asked.title && (title_thread || name.starts_with("title-main")) {
        return Some("title".to_owned());
    }
    asked.prefixes.iter().any(|p| name.starts_with(p.as_str())).then(|| group_of(name))
}

fn file_safe(group: &str) -> String {
    group.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

#[derive(Default)]
struct Counts {
    stacks: HashMap<Box<[u64]>, u64>,
    samples: u64,
}

impl Counts {
    fn add(&mut self, frames: &[u64]) {
        self.samples += 1;
        if let Some(n) = self.stacks.get_mut(frames) {
            *n += 1;
        } else {
            self.stacks.insert(frames.into(), 1);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Name {
    function: String,
    line: String,
}

fn named(stack: &[u64], name: &mut impl FnMut(u64) -> Name) -> Vec<Name> {
    stack.iter().enumerate().map(|(i, &a)| name(if i == 0 { a } else { a.saturating_sub(1) })).collect()
}

fn fold<'a>(stacks: impl IntoIterator<Item = (&'a str, &'a [Name], u64)>) -> Vec<String> {
    let mut lines: BTreeMap<String, u64> = BTreeMap::new();
    for (thread, frames, n) in stacks {
        let mut line = clean(thread);
        for f in frames.iter().rev() {
            line.push(';');
            line.push_str(&clean(&f.function));
        }
        *lines.entry(line).or_default() += n;
    }
    lines.into_iter().map(|(line, n)| format!("{line} {n}")).collect()
}

fn clean(s: &str) -> String {
    s.replace(';', ":").replace(['\n', '\r'], " ")
}

#[derive(Debug, Default, PartialEq)]
struct Top {
    samples: u64,
    own: Vec<(String, u64, String)>,
    inside: Vec<(String, u64)>,
}

fn top<'a>(stacks: impl IntoIterator<Item = (&'a [Name], u64)>, n: usize) -> Top {
    let mut samples = 0;
    let mut own: HashMap<&str, (u64, HashMap<&str, u64>)> = HashMap::new();
    let mut inside: HashMap<&str, u64> = HashMap::new();
    let mut seen: Vec<&str> = Vec::with_capacity(DEPTH);
    for (frames, count) in stacks {
        samples += count;
        let Some(leaf) = frames.first() else {
            continue;
        };
        let entry = own.entry(leaf.function.as_str()).or_default();
        entry.0 += count;
        *entry.1.entry(leaf.line.as_str()).or_default() += count;
        seen.clear();
        for f in frames {
            if !seen.contains(&f.function.as_str()) {
                seen.push(&f.function);
                *inside.entry(&f.function).or_default() += count;
            }
        }
    }
    let mut own: Vec<(String, u64, String)> = own
        .into_iter()
        .map(|(f, (n, lines))| {
            let hottest = lines.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))).map(|(l, _)| l).unwrap_or("");
            (f.to_owned(), n, hottest.to_owned())
        })
        .collect();
    own.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    own.truncate(n);
    let mut inside: Vec<(String, u64)> = inside.into_iter().map(|(f, n)| (f.to_owned(), n)).collect();
    inside.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    inside.truncate(n);
    Top { samples, own, inside }
}

fn percent(n: u64, of: u64) -> f64 {
    if of == 0 { 0.0 } else { n as f64 * 100.0 / of as f64 }
}

fn top_text(group: &str, threads: &[(String, u64, u64)], top: &Top) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(s, "== {group}: {} samples, {} threads", top.samples, threads.len());
    for (name, samples, cpu_ms) in threads {
        let _ = writeln!(s, "   thread {name}: {samples} samples, {cpu_ms} ms of processor time while sampled");
    }
    let _ = writeln!(s, "-- by samples of their own (innermost frame)");
    for (f, n, line) in &top.own {
        let at = if line.is_empty() { String::new() } else { format!("  [{line}]") };
        let _ = writeln!(s, "{:>7.2}% {n:>9}  {f}{at}", percent(*n, top.samples));
    }
    let _ = writeln!(s, "-- by samples inside them (anywhere on the stack)");
    for (f, n) in &top.inside {
        let _ = writeln!(s, "{:>7.2}% {n:>9}  {f}", percent(*n, top.samples));
    }
    s.push('\n');
    s
}

#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

struct Buffers {
    copy: Vec<u8>,
    frames: Vec<u64>,
    held: Duration,
}

impl Buffers {
    fn new() -> Buffers {
        Buffers { copy: vec![0; COPY_BYTES + COPY_SLACK], frames: Vec::with_capacity(DEPTH + 1), held: Duration::ZERO }
    }
}

fn sample(thread: HANDLE, buffers: &mut Buffers) -> bool {
    buffers.frames.clear();
    let mut info = BasicInfo { exit_status: 0, teb: std::ptr::null(), client_id: [0; 2], affinity: 0, priority: 0, base_priority: 0 };
    let mut context = Aligned16(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    let copy = buffers.copy.as_mut_ptr();
    let mut got = None;
    let began = Instant::now();
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return false;
        }
        let status = NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        );
        const STATUS_PENDING: i32 = 0x103;
        if status == 0
            && info.exit_status == STATUS_PENDING
            && !info.teb.is_null()
            && GetThreadContext(thread, &mut context.0) != 0
        {
            let (high, low) = (info.teb.add(1).read(), info.teb.add(2).read());
            let rsp = context.0.Rsp as usize;
            let want = high.saturating_sub(rsp).min(COPY_BYTES);
            let mut read = 0usize;
            let ok = rsp >= low
                && want > 0
                && ReadProcessMemory(GetCurrentProcess(), rsp as *const c_void, copy.cast(), want, &mut read) != 0;
            got = Some(if ok { want } else { read });
        }
        ResumeThread(thread);
    }
    buffers.held += began.elapsed();
    let Some(len) = got else {
        return false;
    };
    buffers.copy[len..len + COPY_SLACK].fill(0);
    unwind_copy(context.0, &buffers.copy, len, &mut buffers.frames, DEPTH);
    !buffers.frames.is_empty()
}

fn cpu(thread: HANDLE) -> u64 {
    let mut t: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [a, b, c, d] = &mut t;
    if unsafe { GetThreadTimes(thread, a, b, c, d) } == 0 {
        return 0;
    }
    let of = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    of(&t[2]) + of(&t[3])
}

struct Target {
    handle: HANDLE,
    name: String,
    slot: usize,
}

struct Sampled {
    id: u32,
    name: String,
    group: String,
    counts: Counts,
    cpu_first: u64,
    cpu_last: u64,
}

struct Names {
    symbols: Option<Option<Symbols>>,
    known: HashMap<u64, Name>,
}

impl Names {
    fn new() -> Names {
        Names { symbols: None, known: HashMap::new() }
    }

    fn of(&mut self, address: u64) -> Name {
        if let Some(name) = self.known.get(&address) {
            return name.clone();
        }
        let symbols = self.symbols.get_or_insert_with(Symbols::load).as_ref();
        let name = name_of(address, symbols);
        self.known.insert(address, name.clone());
        name
    }
}

fn module_of(address: u64) -> Option<(String, bool)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW, GetModuleHandleW,
    };
    let mut module = std::ptr::null_mut();
    let mut path = [0u16; 260];
    unsafe {
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, address as usize as *const u16, &mut module) == 0 {
            return None;
        }
        let len = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
        let path = String::from_utf16_lossy(&path[..len]);
        let file = path.rsplit('\\').next().unwrap_or("?").to_owned();
        Some((file, module == GetModuleHandleW(std::ptr::null())))
    }
}

fn function_start(address: u64) -> Option<u32> {
    let mut image = 0;
    let entry = unsafe { RtlLookupFunctionEntry(address, &mut image, std::ptr::null_mut()) };
    (!entry.is_null()).then(|| unsafe { (*entry).BeginAddress })
}

fn name_of(address: u64, symbols: Option<&Symbols>) -> Name {
    let unnamed = |s: String| Name { function: s, line: String::new() };
    let Some((file, ours)) = module_of(address) else {
        return unnamed(format!("{address:#x}"));
    };
    let module = file.strip_suffix(".dll").or_else(|| file.strip_suffix(".exe")).unwrap_or(&file).to_owned();
    let by_start = || match function_start(address) {
        Some(start) => format!("{module}!fn_{start:x}"),
        None => module.clone(),
    };
    if crate::threads::title_image_at(address as usize).is_some() {
        return unnamed(by_start());
    }
    let Some((function, offset)) = symbols.and_then(|s| s.name(address)) else {
        return unnamed(by_start());
    };
    if !ours && offset > 0x4000 {
        return unnamed(by_start());
    }
    let function = if ours { function } else { format!("{module}!{function}") };
    let line = symbols.and_then(|s| s.line(address)).unwrap_or_default();
    Name { function, line }
}

struct Symbols {
    process: HANDLE,
    from_address: unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFO) -> i32,
    line_from_address: unsafe extern "system" fn(HANDLE, u64, *mut u32, *mut IMAGEHLP_LINE64) -> i32,
}

#[repr(C)]
struct SymbolBuffer {
    info: SYMBOL_INFO,
    room: [u8; 1024],
}

impl Symbols {
    fn load() -> Option<Symbols> {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SYMOPT_DEFERRED_LOADS, SYMOPT_FAIL_CRITICAL_ERRORS, SYMOPT_LOAD_LINES, SYMOPT_UNDNAME,
        };
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA};
        type Initialize = unsafe extern "system" fn(HANDLE, *const u16, i32) -> i32;
        type Options = unsafe extern "system" fn(u32) -> u32;
        unsafe {
            let module = LoadLibraryExA(c"dbghelp.dll".as_ptr().cast(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let options: Options = std::mem::transmute(GetProcAddress(module, c"SymSetOptions".as_ptr().cast())?);
            let initialize: Initialize = std::mem::transmute(GetProcAddress(module, c"SymInitializeW".as_ptr().cast())?);
            let from_address = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFO) -> i32,
            >(GetProcAddress(module, c"SymFromAddr".as_ptr().cast())?);
            let line_from_address = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(HANDLE, u64, *mut u32, *mut IMAGEHLP_LINE64) -> i32,
            >(GetProcAddress(module, c"SymGetLineFromAddr64".as_ptr().cast())?);
            let mut process = std::ptr::null_mut();
            let me = GetCurrentProcess();
            if DuplicateHandle(me, me, me, &mut process, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
                return None;
            }
            options(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS | SYMOPT_LOAD_LINES | SYMOPT_FAIL_CRITICAL_ERRORS);
            let mut path = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.as_os_str().to_owned())).unwrap_or_default();
            if let Some(more) = std::env::var_os("_NT_SYMBOL_PATH").filter(|v| !v.is_empty()) {
                path.push(";");
                path.push(more);
            }
            let path: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain([0]).collect();
            if initialize(process, path.as_ptr(), 1) == 0 {
                CloseHandle(process);
                return None;
            }
            Some(Symbols { process, from_address, line_from_address })
        }
    }

    fn name(&self, address: u64) -> Option<(String, u64)> {
        let mut buffer: SymbolBuffer = unsafe { std::mem::zeroed() };
        buffer.info.SizeOfStruct = size_of::<SYMBOL_INFO>() as u32;
        buffer.info.MaxNameLen = buffer.room.len() as u32;
        let mut offset = 0;
        if unsafe { (self.from_address)(self.process, address, &mut offset, &mut buffer.info) } == 0 {
            return None;
        }
        let len = (buffer.info.NameLen as usize).min(buffer.room.len());
        let bytes = unsafe { std::slice::from_raw_parts((&raw const buffer.info.Name).cast::<u8>(), len) };
        Some((String::from_utf8_lossy(bytes).into_owned(), offset))
    }

    fn line(&self, address: u64) -> Option<String> {
        let mut line = IMAGEHLP_LINE64 { SizeOfStruct: size_of::<IMAGEHLP_LINE64>() as u32, ..Default::default() };
        let mut offset = 0;
        let file = unsafe {
            if (self.line_from_address)(self.process, address, &mut offset, &mut line) == 0 || line.FileName.is_null() {
                return None;
            }
            std::ffi::CStr::from_ptr(line.FileName.cast()).to_string_lossy().into_owned()
        };
        let mut parts = file.rsplit(['\\', '/']);
        let last = parts.next().unwrap_or_default();
        let short = match parts.next() {
            Some(dir) => format!("{dir}/{last}"),
            None => last.to_owned(),
        };
        Some(format!("{short}:{}", line.LineNumber))
    }
}

struct Sampler {
    asked: Asked,
    dir: PathBuf,
    targets: HashMap<u32, Target>,
    threads: Vec<Sampled>,
    buffers: Buffers,
    names: Names,
    started: Instant,
    rounds: u64,
    cost: Duration,
}

impl Sampler {
    fn new(asked: Asked, dir: PathBuf) -> Sampler {
        Sampler {
            asked,
            dir,
            targets: HashMap::new(),
            threads: Vec::new(),
            buffers: Buffers::new(),
            names: Names::new(),
            started: Instant::now(),
            rounds: 0,
            cost: Duration::ZERO,
        }
    }

    fn list(&mut self) {
        let ids: HashSet<u32> = threads_but_this().into_iter().collect();
        self.targets.retain(|id, t| {
            let keep = ids.contains(id);
            if !keep {
                unsafe { CloseHandle(t.handle) };
            }
            keep
        });
        for &id in &ids {
            let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
            if handle.is_null() {
                continue;
            }
            let name = thread_name(handle);
            if let Some(t) = self.targets.get(&id)
                && t.name == name
            {
                self.threads[t.slot].cpu_last = cpu(t.handle);
                unsafe { CloseHandle(handle) };
                continue;
            }
            let title = crate::threads::title_image_at(start_of(handle)).is_some();
            let Some(group) = wanted(&name, title, &self.asked) else {
                if let Some(old) = self.targets.remove(&id) {
                    unsafe { CloseHandle(old.handle) };
                }
                unsafe { CloseHandle(handle) };
                continue;
            };
            let shown = if name.is_empty() { format!("thread-{id}") } else { name.clone() };
            let now = cpu(handle);
            self.threads.push(Sampled { id, name: shown, group, counts: Counts::default(), cpu_first: now, cpu_last: now });
            if let Some(old) = self.targets.insert(id, Target { handle, name, slot: self.threads.len() - 1 }) {
                unsafe { CloseHandle(old.handle) };
            }
        }
    }

    fn round(&mut self) {
        let began = Instant::now();
        for t in self.targets.values() {
            if sample(t.handle, &mut self.buffers) {
                self.threads[t.slot].counts.add(&self.buffers.frames);
            }
        }
        self.cost += began.elapsed();
        self.rounds += 1;
    }

    fn write(&mut self) -> std::io::Result<()> {
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, t) in self.threads.iter().enumerate().filter(|(_, t)| t.counts.samples > 0) {
            groups.entry(t.group.clone()).or_default().push(i);
        }
        let seconds = self.started.elapsed().as_secs_f64();
        let mut report = format!(
            "Leila sampling profile (LEILA_PROFILE=1): {:.1} s, asked {} Hz, {} rounds ({:.0} a second)\n\
             sampling cost: {:.1} us a round on the sampler's own thread ({:.1}% of one core); \
             threads held suspended {:.2} us a sample on average\n\
             stacks are innermost first, to {DEPTH} frames; a waiting thread is counted like a running one\n\n",
            seconds,
            self.asked.hz,
            self.rounds,
            self.rounds as f64 / seconds.max(1e-9),
            self.cost.as_secs_f64() * 1e6 / self.rounds.max(1) as f64,
            self.cost.as_secs_f64() * 100.0 / seconds.max(1e-9),
            self.buffers.held.as_secs_f64() * 1e6 / self.threads.iter().map(|t| t.counts.samples).sum::<u64>().max(1) as f64,
        );
        for (group, members) in &groups {
            let mut named_stacks: Vec<(usize, Vec<Name>, u64)> = Vec::new();
            for &i in members {
                for (stack, &n) in &self.threads[i].counts.stacks {
                    let names = named(stack, &mut |a| self.names.of(a));
                    named_stacks.push((i, names, n));
                }
            }
            let folded = fold(named_stacks.iter().map(|(i, names, n)| (self.threads[*i].name.as_str(), names.as_slice(), *n)));
            let mut out = std::io::BufWriter::new(std::fs::File::create(self.dir.join(format!("profile-{}.folded", file_safe(group))))?);
            for line in folded {
                writeln!(out, "{line}")?;
            }
            out.flush()?;
            let top = top(named_stacks.iter().map(|(_, names, n)| (names.as_slice(), *n)), TOP);
            let threads: Vec<(String, u64, u64)> = members
                .iter()
                .map(|&i| {
                    let t = &self.threads[i];
                    (format!("{} ({})", t.name, t.id), t.counts.samples, (t.cpu_last - t.cpu_first) / 10_000)
                })
                .collect();
            report.push_str(&top_text(group, &threads, &top));
        }
        std::fs::write(self.dir.join("profile-top.txt"), report)
    }

    fn run(mut self) {
        raise_priority();
        let period = Duration::from_secs_f64(1.0 / f64::from(self.asked.hz));
        let mut next = Instant::now();
        let mut list_at = next;
        let mut write_at = next + WRITE_EVERY;
        loop {
            let stopping = STOP.load(Ordering::SeqCst);
            let now = Instant::now();
            if stopping || now >= write_at {
                if let Err(e) = self.write() {
                    tracing::warn!(dir = %self.dir.display(), error = %e, "the sampling profile was not written");
                }
                write_at = Instant::now() + WRITE_EVERY;
                if stopping {
                    break;
                }
            }
            if now >= list_at {
                self.list();
                list_at = now + LIST_EVERY;
            }
            self.round();
            next += period;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
        for t in self.targets.values() {
            unsafe { CloseHandle(t.handle) };
        }
        DONE.store(true, Ordering::SeqCst);
    }
}

fn raise_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

fn threads_but_this() -> Vec<u32> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
    let (me, process, snapshot) =
        unsafe { (GetCurrentThreadId(), GetCurrentProcessId(), CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    ids
}

fn thread_name(thread: HANDLE) -> String {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    let mut name = std::ptr::null_mut();
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

fn start_of(thread: HANDLE) -> usize {
    use windows_sys::Wdk::System::Threading::ThreadQuerySetWin32StartAddress;
    let mut start = 0usize;
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

unsafe extern "C" {
    fn atexit(f: extern "C" fn()) -> i32;
}

extern "C" fn finish_at_exit() {
    finish();
}

pub fn sample_on_request(dir: impl FnOnce() -> Option<PathBuf>) {
    if !std::env::var_os("LEILA_PROFILE").is_some_and(|v| v == "1") {
        return;
    }
    let Some(dir) = dir() else {
        tracing::warn!("LEILA_PROFILE=1: no directory for the profile; not sampling");
        return;
    };
    if let Err(e) = check_dir(&dir) {
        tracing::warn!(dir = %dir.display(), error = %e, "LEILA_PROFILE=1: not sampling");
        return;
    }
    let asked = asked(
        std::env::var("LEILA_PROFILE_HZ").ok().as_deref(),
        std::env::var("LEILA_PROFILE_THREADS").ok().as_deref(),
    );
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!(hz = asked.hz, threads = ?asked.prefixes, title = asked.title, dir = %dir.display(), "sampling profiler on");
    if let Err(e) = std::thread::Builder::new().name("leila-sampler".to_owned()).spawn(move || Sampler::new(asked, dir).run()) {
        RUNNING.store(false, Ordering::SeqCst);
        tracing::warn!(error = %e, "LEILA_PROFILE=1: no sampler thread");
        return;
    }
    unsafe { atexit(finish_at_exit) };
}

fn check_dir(dir: &Path) -> anyhow::Result<()> {
    leila_core::ensure_outside_repo(dir)?;
    std::fs::create_dir_all(dir)?;
    Ok(())
}

pub(crate) fn finish() {
    if !RUNNING.load(Ordering::SeqCst) || FINISHED.swap(true, Ordering::SeqCst) {
        return;
    }
    STOP.store(true, Ordering::SeqCst);
    let until = Instant::now() + FINISH_WAIT;
    while !DONE.load(Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(function: &str) -> Name {
        Name { function: function.to_owned(), line: String::new() }
    }

    #[test]
    fn asked_reads_rate_and_prefixes() {
        let a = asked(None, None);
        assert_eq!(a.hz, 1000);
        assert_eq!(a.prefixes, ["leila-submit", "leila-list", "leila-relay"]);
        assert!(!a.title);
        let a = asked(Some(" 250 "), Some("leila-list, title ,,leila-heap"));
        assert_eq!(a, Asked { hz: 250, prefixes: vec!["leila-list".into(), "leila-heap".into()], title: true });
        assert_eq!(asked(Some("0"), Some("  ")).hz, 1000);
        assert_eq!(asked(Some("20000"), None).hz, 1000);
        assert_eq!(asked(Some("x"), None).prefixes.len(), 3);
    }

    #[test]
    fn groups_drop_the_trailing_number() {
        assert_eq!(group_of("leila-list-3"), "leila-list");
        assert_eq!(group_of("leila-pipelines-12"), "leila-pipelines");
        assert_eq!(group_of("leila-submit"), "leila-submit");
        assert_eq!(group_of("Worker #4"), "Worker");
        assert_eq!(group_of(""), "unnamed");
        assert_eq!(group_of("7"), "unnamed");
        assert_eq!(file_safe("a b/c-d_e"), "a_b_c-d_e");
    }

    #[test]
    fn threads_are_chosen_by_prefix_or_as_title() {
        let a = asked(None, Some("leila-list,title"));
        assert_eq!(wanted("leila-list-2", false, &a).as_deref(), Some("leila-list"));
        assert_eq!(wanted("leila-submit", false, &a), None);
        assert_eq!(wanted("RenderThread", true, &a).as_deref(), Some("title"));
        assert_eq!(wanted("title-main", false, &a).as_deref(), Some("title"));
        let b = asked(None, None);
        assert_eq!(wanted("RenderThread", true, &b), None);
        assert_eq!(wanted("leila-relay", false, &b).as_deref(), Some("leila-relay"));
    }

    #[test]
    fn counts_add_up_by_whole_stack() {
        let mut c = Counts::default();
        c.add(&[1, 2, 3]);
        c.add(&[1, 2, 3]);
        c.add(&[1, 2]);
        c.add(&[9, 2, 3]);
        assert_eq!(c.samples, 4);
        assert_eq!(c.stacks.len(), 3);
        assert_eq!(c.stacks[&[1u64, 2, 3][..]], 2);
    }

    #[test]
    fn return_addresses_are_named_by_the_call() {
        let mut asked_for = Vec::new();
        let names = named(&[100, 200, 300], &mut |a| {
            asked_for.push(a);
            n(&a.to_string())
        });
        assert_eq!(asked_for, [100, 199, 299]);
        assert_eq!(names[0].function, "100");
    }

    #[test]
    fn folded_stacks_run_outermost_first_and_merge() {
        let a = [n("leaf"), n("mid"), n("main")];
        let b = [n("leaf"), n("mid"), n("main")];
        let c = [n("other;x"), n("main")];
        let lines = fold([("leila-list-0", &a[..], 3), ("leila-list-0", &b[..], 2), ("leila-list-1", &c[..], 1)]);
        assert_eq!(lines, ["leila-list-0;main;mid;leaf 5", "leila-list-1;main;other:x 1"]);
    }

    #[test]
    fn top_counts_own_and_inside_samples() {
        let mut hot = n("hot");
        hot.line = "src/a.rs:10".into();
        let mut hot2 = n("hot");
        hot2.line = "src/a.rs:12".into();
        let s1 = [hot.clone(), n("mid"), n("main")];
        let s2 = [hot2, n("mid"), n("main")];
        let s3 = [n("cold"), n("main")];
        let s4 = [n("mid"), n("mid"), n("main")];
        let t = top([(&s1[..], 6), (&s2[..], 1), (&s3[..], 2), (&s4[..], 1)], 60);
        assert_eq!(t.samples, 10);
        assert_eq!(t.own[0], ("hot".to_owned(), 7, "src/a.rs:10".to_owned()));
        assert_eq!(t.own[1].0, "cold");
        assert_eq!(t.own[2], ("mid".to_owned(), 1, String::new()));
        assert_eq!(t.inside[0], ("main".to_owned(), 10));
        assert_eq!(t.inside[1], ("mid".to_owned(), 8));
        assert_eq!(t.inside[2], ("hot".to_owned(), 7));
        let short = top([(&s1[..], 6), (&s3[..], 2)], 1);
        assert_eq!(short.own.len(), 1);
        assert_eq!(short.inside.len(), 1);
        let text = top_text("leila-list", &[("leila-list-0 (12)".into(), 10, 5)], &t);
        assert!(text.contains(" 70.00%         7  hot  [src/a.rs:10]"), "{text}");
        assert!(text.contains("100.00%        10  main"), "{text}");
    }

    #[inline(never)]
    fn spin_for_the_sampler(stop: &AtomicBool) -> u64 {
        let mut x = 1u64;
        while !stop.load(Ordering::Relaxed) {
            for _ in 0..1000 {
                x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
            }
        }
        x
    }

    #[test]
    fn a_busy_thread_is_found_at_the_top() {
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (began_tx, began_rx) = std::sync::mpsc::channel();
        let busy = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("leila-busy-7".to_owned())
                .spawn(move || {
                    let _ = began_tx.send(());
                    spin_for_the_sampler(&stop)
                })
                .unwrap()
        };
        let _ = began_rx.recv();
        let Some(symbols) = Symbols::load() else {
            eprintln!("dbghelp did not load; skipped");
            stop.store(true, Ordering::Relaxed);
            busy.join().unwrap();
            return;
        };
        let own = name_of(spin_for_the_sampler as *const () as u64, Some(&symbols));
        if !own.function.contains("spin_for_the_sampler") {
            eprintln!("no symbols for this test program ({}); skipped", own.function);
            stop.store(true, Ordering::Relaxed);
            busy.join().unwrap();
            return;
        }
        let mut sampler = Sampler::new(asked(Some("1000"), Some("leila-busy")), PathBuf::new());
        sampler.names.symbols = Some(Some(symbols));
        sampler.list();
        raise_priority();
        assert!(sampler.threads.iter().any(|t| t.name == "leila-busy-7" && t.group == "leila-busy"));
        let began = Instant::now();
        for _ in 0..200 {
            sampler.round();
            std::thread::sleep(Duration::from_millis(1));
        }
        let spent = began.elapsed();
        stop.store(true, Ordering::Relaxed);
        busy.join().unwrap();
        let t = sampler.threads.iter().find(|t| t.name == "leila-busy-7").unwrap();
        assert!(t.counts.samples >= 150, "{} samples", t.counts.samples);
        let mut stacks = Vec::new();
        for (stack, &count) in &t.counts.stacks {
            stacks.push((named(stack, &mut |a| sampler.names.of(a)), count));
        }
        let found = top(stacks.iter().map(|(s, c)| (s.as_slice(), *c)), TOP);
        eprintln!(
            "{} samples in {spent:?}: {:.1} us a sample, {:.2} us suspended; own {:?}; inside {:?}",
            found.samples,
            sampler.cost.as_secs_f64() * 1e6 / sampler.rounds as f64,
            sampler.buffers.held.as_secs_f64() * 1e6 / t.counts.samples as f64,
            &found.own[..found.own.len().min(3)],
            &found.inside[..found.inside.len().min(5)]
        );
        let inside = found.inside.iter().find(|(f, _)| f.contains("spin_for_the_sampler")).map_or(0, |(_, n)| *n);
        assert!(inside * 10 >= found.samples * 9, "spin_for_the_sampler in {inside} of {} samples", found.samples);
        let folded = fold(stacks.iter().map(|(s, c)| ("leila-busy-7", s.as_slice(), *c)));
        assert!(folded.iter().all(|l| l.starts_with("leila-busy-7;")));
        assert!(folded.iter().any(|l| l.contains("spin_for_the_sampler")));
    }
}
