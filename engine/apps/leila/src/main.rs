mod census;
mod inspect;
#[cfg(windows)]
mod play;
#[cfg(windows)]
mod preload_ui;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
mod run;
mod shader;
#[cfg(windows)]
mod starter;
mod translate;
#[cfg(windows)]
mod warm;

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[cfg(windows)]
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKVersion: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(614);

fn agility_version(dll: &[u8]) -> Option<u32> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let at = dll.windows(4).position(|w| w == signature)?;
    let most = u32::from_le_bytes(dll.get(at + 8..at + 12)?.try_into().ok()?);
    let (major, minor) = (most >> 16, most & 0xffff);
    (major == 1 && minor >= 600).then_some(minor)
}

fn exported_sdk_version(dll: &[u8]) -> Option<u32> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(dll.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(dll.get(at..at + 4)?.try_into().ok()?));
    let pe = u32_at(0x3c)? as usize;
    (dll.get(pe..pe + 4)? == b"PE\0\0").then_some(())?;
    let sections = usize::from(u16_at(pe + 6)?);
    let optional = pe + 24;
    let table = optional + usize::from(u16_at(pe + 20)?);
    (u16_at(optional)? == 0x20b).then_some(())?;
    let offset = |rva: u32| -> Option<usize> {
        (0..sections).find_map(|i| {
            let s = table + i * 40;
            let (size, va, raw_size, raw) = (u32_at(s + 8)?, u32_at(s + 12)?, u32_at(s + 16)?, u32_at(s + 20)?);
            (va <= rva && rva < va + size.max(raw_size)).then(|| (rva - va + raw) as usize)
        })
    };
    let exports = offset(u32_at(optional + 112)?)?;
    let count = u32_at(exports + 24)? as usize;
    let functions_at = offset(u32_at(exports + 28)?)?;
    let names_at = offset(u32_at(exports + 32)?)?;
    let ordinals_at = offset(u32_at(exports + 36)?)?;
    (0..count).find_map(|i| {
        let name = offset(u32_at(names_at + 4 * i)?)?;
        if dll.get(name..name + 16)? != b"D3D12SDKVersion\0" {
            return None;
        }
        let ordinal = usize::from(u16_at(ordinals_at + 2 * i)?);
        u32_at(offset(u32_at(functions_at + 4 * ordinal)?)?)
    })
}

#[cfg(windows)]
fn os_runtime() -> u32 {
    let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    std::fs::read(system.join("System32").join("D3D12Core.dll"))
        .ok()
        .and_then(|dll| exported_sdk_version(&dll))
        .map_or(4, |v| v.min(614))
}

#[cfg(windows)]
pub(crate) fn windows_build() -> Option<u32> {
    if let Some(build) = std::env::var("LEILA_WINDOWS_BUILD").ok().and_then(|v| v.trim().parse().ok()) {
        return Some(build);
    }
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info = OsVersionInfo { size: size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
    (unsafe { RtlGetVersion(&mut info) } == 0).then_some(info.build)
}

#[cfg(windows)]
pub(crate) fn on_wine() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut core::ffi::c_void;
        fn GetProcAddress(module: *mut core::ffi::c_void, name: *const u8) -> *const core::ffi::c_void;
    }
    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    unsafe {
        let module = GetModuleHandleW(ntdll.as_ptr());
        !module.is_null() && !GetProcAddress(module, c"wine_get_version".as_ptr().cast()).is_null()
    }
}

#[cfg(windows)]
pub(crate) fn match_d3d12_core() {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(core) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("D3D12").join("D3D12Core.dll")))
    else {
        return;
    };
    let Ok(bytes) = std::fs::read(&core) else {
        D3D12SDKVersion.store(os_runtime(), Relaxed);
        return;
    };
    match agility_version(&bytes) {
        Some(v) => {
            if v != 614 {
                println!("{} is the D3D12 Agility SDK 1.{v}: asking Windows for that version.", core.display());
            }
            D3D12SDKVersion.store(v, Relaxed);
        }
        None => {
            D3D12SDKVersion.store(os_runtime(), Relaxed);
            println!("{} is not a D3D12 Agility SDK runtime Windows can use: Windows' own is used.", core.display());
        }
    }
}

#[cfg(windows)]
#[repr(transparent)]
pub struct SdkPath(*const std::ffi::c_char);
#[cfg(windows)]
unsafe impl Sync for SdkPath {}

#[cfg(windows)]
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr());

#[cfg(windows)]
#[repr(C)]
pub struct DelayLoadInfo {
    _size: u32,
    _descriptor: *const std::ffi::c_void,
    _function: *mut *const std::ffi::c_void,
    dll: *const std::ffi::c_char,
}

#[cfg(windows)]
const DLI_NOTE_PRE_LOAD_LIBRARY: u32 = 1;

#[cfg(windows)]
static WINDOWS_COPY_BESIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn is_d3d12(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"d3d12.dll")
}

#[cfg(windows)]
fn loads_system32s(notify: u32, name: &[u8], windows_copy_beside: bool) -> bool {
    windows_copy_beside && notify == DLI_NOTE_PRE_LOAD_LIBRARY && is_d3d12(name)
}

#[cfg(windows)]
fn windows_d3d12_version(dll: &[u8]) -> Option<[u32; 4]> {
    let signature = 0xFEEF_04BD_u32.to_le_bytes();
    let at = dll.windows(4).position(|w| w == signature)?;
    let word = |o: usize| Some(u32::from_le_bytes(dll.get(at + o..at + o + 4)?.try_into().ok()?));
    let (most, least) = (word(8)?, word(12)?);
    let company: Vec<u8> = "Microsoft Corporation".encode_utf16().flat_map(u16::to_le_bytes).collect();
    (most >> 16 == 10 && memchr::memmem::find(dll, &company).is_some())
        .then_some([most >> 16, most & 0xffff, least >> 16, least & 0xffff])
}

#[cfg(windows)]
unsafe extern "system" fn delay_load_hook(notify: u32, info: *const DelayLoadInfo) -> *mut std::ffi::c_void {
    if info.is_null() {
        return std::ptr::null_mut();
    }
    let dll = unsafe { (*info).dll };
    if dll.is_null() {
        return std::ptr::null_mut();
    }
    let name = unsafe { std::ffi::CStr::from_ptr(dll) }.to_bytes();
    let beside = WINDOWS_COPY_BESIDE.load(std::sync::atomic::Ordering::Relaxed);
    if !loads_system32s(notify, name, beside) {
        return std::ptr::null_mut();
    }
    system32_d3d12()
}

#[cfg(windows)]
fn system32_d3d12() -> *mut std::ffi::c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut std::ffi::c_void, flags: u32) -> *mut std::ffi::c_void;
    }
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    let name: Vec<u16> = "d3d12.dll".encode_utf16().chain([0]).collect();
    unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

#[cfg(windows)]
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
pub static __pfnDliNotifyHook2: Option<unsafe extern "system" fn(u32, *const DelayLoadInfo) -> *mut std::ffi::c_void> =
    Some(delay_load_hook);

#[cfg(windows)]
fn check_d3d12_beside() {
    let Some(beside) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("d3d12.dll"))) else {
        return;
    };
    let Some(v) = std::fs::read(&beside).ok().as_deref().and_then(windows_d3d12_version) else {
        return;
    };
    WINDOWS_COPY_BESIDE.store(true, std::sync::atomic::Ordering::Relaxed);
    println!(
        "{} is a copy of Windows' own Direct3D 12 ({}.{}.{}.{}): not used, Windows' own from System32 is. \
         Loaded from there, an older one held the shader model at 6.5, and even this PC's own failed; \
         it can be deleted.",
        beside.display(),
        v[0],
        v[1],
        v[2],
        v[3]
    );
}

#[derive(Parser)]
#[command(
    name = "leila",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    Inspect {
        file: PathBuf,
        #[arg(long)]
        imports: bool,
        #[arg(long)]
        exports: bool,
    },
    Census {
        paths: Vec<PathBuf>,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        missing: bool,
    },
    LibExports {
        lib: PathBuf,
        #[arg(long)]
        list: bool,
    },
    ShaderInfo {
        paths: Vec<PathBuf>,
        #[arg(long)]
        verbose: bool,
        #[arg(long)]
        disasm: bool,
    },
    Translate {
        paths: Vec<PathBuf>,
        #[arg(long)]
        validate: bool,
        #[arg(long)]
        pipelines: bool,
        #[arg(long)]
        list: bool,
        #[arg(long)]
        jobs: Option<NonZeroUsize>,
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    Shaders {
        paths: Vec<PathBuf>,
        #[arg(long)]
        jobs: Option<NonZeroUsize>,
    },
    #[cfg(windows)]
    Warm {
        #[arg(long)]
        jobs: Option<usize>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        again: bool,
        #[arg(long)]
        used: bool,
        #[arg(long, hide = true)]
        these: Option<String>,
    },
    #[cfg(windows)]
    Preload {
        paths: Vec<PathBuf>,
        #[arg(long)]
        jobs: Option<usize>,
        #[arg(long, conflicts_with = "all")]
        used: bool,
        #[arg(long)]
        all: bool,
    },
    #[cfg(windows)]
    ClearShaders,
    #[cfg(windows)]
    Play(play::Play),
    #[cfg(windows)]
    GetDlss,
    #[cfg(windows)]
    GetFsr,
    #[cfg(windows)]
    GetD3d12,
    #[cfg(windows)]
    GetMfg,
    #[cfg(windows)]
    Pads {
        #[arg(long, default_value_t = 60)]
        seconds: u64,
    },
    #[cfg(windows)]
    #[command(hide = true)]
    ShaderModel,
    #[cfg(windows)]
    #[command(hide = true)]
    PlayDefaults,
    #[cfg(windows)]
    #[command(hide = true)]
    HardwareRt,
    Run {
        exe: PathBuf,
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        execute: bool,
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(replay::Replay),
    Config,
    #[cfg(windows)]
    UpscalerCheck {
        #[arg(long, conflicts_with_all = ["present", "validate_framegen"])]
        validate: bool,
        #[arg(long, conflicts_with = "present")]
        validate_framegen: bool,
        #[arg(long, requires = "validate_framegen")]
        combined: bool,
        #[arg(long, requires = "validate_framegen")]
        lifecycle: bool,
        #[arg(long, default_value_t = 90, requires = "validate_framegen", value_parser = clap::value_parser!(u32).range(30..=18000))]
        frames: u32,
        #[arg(long, default_value_t = 20, requires = "validate_framegen", value_parser = clap::value_parser!(u32).range(0..=300))]
        focus_wait: u32,
        #[arg(long, default_value_t = 12, requires = "validate", value_parser = clap::value_parser!(u32).range(4..=48))]
        iterations: u32,
        #[arg(long, default_value = "2560x1440")]
        output: String,
        #[arg(long)]
        device: bool,
        #[arg(long)]
        present: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn with_play(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let first = args.get(1).map(|a| a.to_string_lossy().into_owned());
    let to_play = match first.as_deref() {
        None => true,
        Some("-h" | "--help" | "-V" | "--version") => false,
        Some(a) => a.starts_with('-'),
    };
    if to_play && cfg!(windows) {
        args.insert(1.min(args.len()), "play".into());
    }
    args
}

fn main() -> Result<()> {
    let only_looking = std::env::args().skip(1).any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version" | "help"));
    leila_core::renamed::carry_over_with(!only_looking);
    if !only_looking {
        for line in unsafe { leila_core::folders::apply() } {
            println!("{line}");
        }
    }
    #[cfg(windows)]
    if !only_looking
        && let Some(low) = unsafe { leila_core::config::home_fallback() }
    {
        println!(
            r"Leila: %LOCALAPPDATA%\leila-engine cannot be written by this program (access denied), so its settings, logs and caches are kept in {} instead. Set LEILA_HOME to choose another folder.",
            low.display()
        );
    }
    #[cfg(windows)]
    match_d3d12_core();
    #[cfg(windows)]
    check_d3d12_beside();
    #[cfg(windows)]
    leila_hle::reserve_upload_space();
    #[cfg(windows)]
    leila_hle::modules::xmem::reserve_title_spare();
    #[cfg(all(windows, feature = "diagnostics"))]
    if std::env::var_os("LEILA_AUDIO_CAPTURE").is_some() {
        leila_core::logging::init("info");
        if leila_hle::modules::audio::capture::child() {
            return Ok(());
        }
    }
    let bare = std::env::args_os().len() == 1;
    let cli = match Cli::try_parse_from(with_play(std::env::args_os().collect())) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            #[cfg(windows)]
            if e.use_stderr() && play::console_is_ours() {
                println!("Press Enter to close.");
                let _ = std::io::stdin().read_line(&mut String::new());
            }
            std::process::exit(e.exit_code());
        }
    };
    #[cfg(windows)]
    if let Command::Play(options) = &cli.command {
        let preload = options.preload || std::env::var_os("LEILA_PRELOAD").is_some_and(|v| v == "1");
        let clear = std::env::var_os("LEILA_CLEAR_SHADERS").is_some_and(|v| v == "1");
        let named_cache = leila_core::folders::cache_named();
        let own_console = play::console_is_ours();
        let done = play::one_at_a_time()
            .and_then(|()| play::prepare(options))
            .inspect_err(play::record_startup_error)
            .and_then(|ready| {
            play::clear_stale_shaders(named_cache);
            if clear && let Err(e) = play::clear_shaders() {
                println!("The shader cache was not cleared: {e:#}. Starting the game.");
            }
            let mark = play::preload_needed(&ready);
            if preload || mark.is_some() {
                play::preload(&ready.exe, mark.as_deref().or(ready.preload_mark.as_deref()));
            }
            leila_core::logging::init("info");
            play::load_mfg();
            play::load_mods();
            let console = if ready.series_s { Console::SeriesS } else { Console::SeriesX };
            play::minimise_console(own_console);
            run::run(&ready.exe, Unimplemented::Trap, false, true, console)
        });
        if let Err(e) = &done
            && bare
        {
            eprintln!("Error: {e:#}");
            play::restore_console();
            play::hold_window();
        }
        return done;
    }
    #[cfg(windows)]
    if matches!(cli.command, Command::Shaders { .. } | Command::Warm { .. } | Command::Preload { .. }) {
        let named_cache = leila_core::folders::cache_named();
        play::apply_defaults();
        if !matches!(cli.command, Command::Warm { these: Some(_), .. }) {
            play::clear_stale_shaders(named_cache);
        }
    }
    leila_core::logging::init("info");
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            warm,
        } => {
            if let Some(n) = std::env::var("LEILA_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                leila_shader::emit::set_view_heap_limit(n);
            }
            if let Some(n) = std::env::var("LEILA_HOST_WAVE").ok().and_then(|v| v.parse().ok()) {
                leila_shader::emit::set_host_max_wave(n);
            }
            let jobs = jobs.map(NonZeroUsize::get);
            if let Some(file) = warm {
                return translate::warm(paths, &file, jobs);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Shaders { paths, jobs } => {
            translate::precompile(paths, jobs.map(NonZeroUsize::get))
        }
        #[cfg(windows)]
        Command::Warm { jobs, limit, again, used, these } => warm::run(jobs, limit, again, used, these),
        #[cfg(windows)]
        Command::Preload { paths, jobs, used, all } => {
            let jobs = jobs
                .or_else(|| std::env::var("LEILA_PRELOAD_JOBS").ok()?.trim().parse().ok())
                .filter(|&n| n > 0);
            if let Some(n) = jobs {
                println!("Preloading on {n} threads at a time (LEILA_PRELOAD_JOBS / --jobs).");
            }
            play::explain_preload();
            #[cfg(windows)]
            if let Some(starter) = std::env::var_os("LEILA_STARTER").map(PathBuf::from).filter(|p| p.is_file()) {
                starter::seed(paths.clone(), &starter)?;
            }
            translate::precompile(paths, jobs)?;
            let recorded = warm::used_pipelines_recorded()?;
            let used = preload_used(used, all, recorded);
            println!(
                "Pipeline warm-up: {}",
                if used {
                    "only pipelines used by earlier runs (--all warms every known pipeline)"
                } else if recorded {
                    "every known pipeline (--all)"
                } else {
                    "every known pipeline (no earlier run left a list of enough pipelines; --used skips the full warm-up)"
                }
            );
            warm::run(jobs, None, false, used, None)?;
            warm::into_library(jobs)
        }
        #[cfg(windows)]
        Command::ClearShaders => play::clear_shaders(),
        #[cfg(windows)]
        Command::Play(_) => unreachable!("handled above"),
        #[cfg(windows)]
        Command::GetDlss => play::get_dlss(),
        #[cfg(windows)]
        Command::GetFsr => play::get_fsr(),
        #[cfg(windows)]
        Command::GetD3d12 => play::get_d3d12(),
        #[cfg(windows)]
        Command::GetMfg => play::get_mfg(),
        #[cfg(windows)]
        Command::Pads { seconds } => {
            play::pad_settings();
            leila_hle::modules::gameinput::monitor_pads(seconds);
            Ok(())
        }
        #[cfg(windows)]
        Command::PlayDefaults => {
            play::print_defaults();
            Ok(())
        }
        #[cfg(windows)]
        Command::ShaderModel => {
            if let Some(card) = leila_hle::streamline::adapter_name() {
                println!("card {card}");
            }
            let model = leila_hle::streamline::highest_shader_model();
            if let Some(core) = leila_hle::streamline::d3d12_core_path() {
                println!("runtime {}", core.display());
            }
            match model {
                Some((major, minor)) => println!("{major}.{minor}"),
                None => println!("none"),
            }
            Ok(())
        }
        #[cfg(windows)]
        Command::HardwareRt => {
            match leila_hle::streamline::card_hardware_rt() {
                Some(true) => println!("dxr 1.1"),
                Some(false) => println!("no dxr 1.1"),
                None => println!("no device"),
            }
            Ok(())
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            leila_hle::runtime::set_title_args(title_args);
            #[cfg(windows)]
            if execute {
                if std::env::var_os("LEILA_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
                    play::load_mfg();
                } else {
                    play::load_mfg_from_menu();
                }
            }
            play::load_mods();
            run::run(&exe, unimplemented, strict, execute, console)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(options),
        Command::Config => show_config(),
        #[cfg(windows)]
        Command::UpscalerCheck { output, device, present, validate, iterations, validate_framegen, lifecycle, frames, focus_wait, combined } => {
            let size = output
                .split_once(['x', 'X'])
                .and_then(|(w, h)| Some([w.trim().parse().ok()?, h.trim().parse().ok()?]))
                .ok_or_else(|| anyhow::anyhow!("--output {output}: not <width>x<height>"))?;
            let lines = if combined {
                leila_hle::streamline::combined_check(size, frames, lifecycle, focus_wait).map_err(anyhow::Error::msg)?
            } else if validate_framegen {
                leila_hle::streamline::framegen_check(size, frames, lifecycle, focus_wait).map_err(anyhow::Error::msg)?
            } else if validate {
                leila_hle::streamline::verified_check(size, iterations).map_err(anyhow::Error::msg)?
            } else {
                leila_hle::streamline::check(size, device || present, present)
            };
            for line in lines {
                println!("{line}");
            }
            Ok(())
        }
    }
}

fn show_config() -> Result<()> {
    let cfg = leila_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    report_policy_violations(
        cfg.game_dir
            .iter()
            .chain(&cfg.test_titles)
            .chain([&cfg.cache_dir, &cfg.data_dir]),
        |line| println!("{line}"),
    )
}

fn report_policy_violations<P: AsRef<Path>>(
    paths: impl IntoIterator<Item = P>,
    mut report: impl FnMut(&str),
) -> Result<()> {
    let mut violations = 0;
    for path in paths {
        if let Err(e) = leila_core::ensure_outside_repo(path.as_ref()) {
            report(&format!("POLICY VIOLATION: {e}"));
            violations += 1;
        }
    }
    anyhow::ensure!(
        violations == 0,
        "configuration has {violations} policy violation(s)"
    );
    Ok(())
}

#[cfg(windows)]
fn preload_used(requested: bool, all: bool, recorded: bool) -> bool {
    !all && (requested || recorded)
}

pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = leila_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see leila.example.toml)"
    );
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command};
    use clap::Parser;

    const SHADER_COMMANDS: &[&[&str]] = &[
        &["translate", "synthetic-input"],
        &["translate", "synthetic-input", "--warm", "synthetic-hashes"],
        &["shaders", "synthetic-input"],
    ];

    #[cfg(windows)]
    #[test]
    fn options_alone_are_plays() {
        let with = |a: &[&str]| -> Vec<String> {
            super::with_play(a.iter().map(Into::into).collect()).iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        assert_eq!(with(&["leila"]), ["leila", "play"]);
        assert_eq!(with(&["leila", "--set", "LEILA_X=1"]), ["leila", "play", "--set", "LEILA_X=1"]);
        assert_eq!(with(&["leila", "play", "--set", "LEILA_X=1"]), ["leila", "play", "--set", "LEILA_X=1"]);
        assert_eq!(with(&["leila", "--help"]), ["leila", "--help"]);
        assert_eq!(with(&["leila", "preload"]), ["leila", "preload"]);
        assert!(Cli::try_parse_from(with(&["leila", "--set", "LEILA_TEX_PARK_MAX_MB=3072"])).is_ok());
    }

    fn parse_shader_jobs(args: &[&str], job_args: &[&str]) -> Result<Option<usize>, clap::Error> {
        let cli = Cli::try_parse_from(
            std::iter::once("leila")
                .chain(args.iter().copied())
                .chain(job_args.iter().copied()),
        )?;
        match cli.command {
            Command::Translate { jobs, .. } | Command::Shaders { jobs, .. } => {
                Ok(jobs.map(usize::from))
            }
            _ => unreachable!("expected a shader command"),
        }
    }

    #[test]
    fn shader_jobs_reject_zero() {
        let mut accepted = Vec::new();
        for args in SHADER_COMMANDS {
            match parse_shader_jobs(args, &["--jobs", "0"]) {
                Ok(jobs) => accepted.push((args, jobs)),
                Err(error) => {
                    assert_eq!(error.exit_code(), 2, "{args:?}: {error}");
                    assert!(error.to_string().contains("--jobs"), "{error}");
                }
            }
        }
        assert!(accepted.is_empty(), "accepted --jobs 0: {accepted:?}");
    }

    #[test]
    fn shader_jobs_reject_negative_and_overflow() {
        let overflow = format!("{}0", usize::MAX);
        for args in SHADER_COMMANDS {
            for job_args in [&["--jobs=-1"][..], &["--jobs", &overflow]] {
                let error = parse_shader_jobs(args, job_args).expect_err("invalid worker count");
                assert_eq!(error.exit_code(), 2, "{args:?} {job_args:?}: {error}");
                assert!(error.to_string().contains("--jobs"), "{error}");
            }
            assert!(parse_shader_jobs(args, &["--jobs", "-1"]).is_err());
        }
    }

    #[test]
    fn shader_jobs_preserve_positive_values_and_defaults() {
        let maximum = usize::MAX.to_string();
        for args in SHADER_COMMANDS {
            assert_eq!(parse_shader_jobs(args, &[]).unwrap(), None, "{args:?}");
            for (value, expected) in [("1", 1), ("4", 4), (maximum.as_str(), usize::MAX)] {
                assert_eq!(
                    parse_shader_jobs(args, &["--jobs", value]).unwrap(),
                    Some(expected),
                    "{args:?}"
                );
            }
        }
    }

    use std::path::Path;

    #[test]
    fn config_policy_reports_all_violations() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = [root.join("cache"), root.join("data")];
        let mut lines = Vec::new();
        let error = super::report_policy_violations(&paths, |line| {
            lines.push(line.to_owned());
        })
        .unwrap_err();

        assert_eq!(lines.len(), 2);
        assert!(lines
            .iter()
            .all(|line| line.starts_with("POLICY VIOLATION: ")));
        assert!(error.to_string().contains('2'));
    }

    #[test]
    fn config_policy_accepts_outside_paths() {
        let outside = std::env::temp_dir().join("leila-config-policy-outside");
        let mut lines = Vec::new();
        super::report_policy_violations([&outside], |line| lines.push(line.to_owned())).unwrap();
        assert!(lines.is_empty());
    }

    #[test]
    fn windows_is_not_wine() {
        assert!(!super::on_wine());
    }

    fn core_bytes(major: u32, minor: u32) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        for w in [0xFEEF_04BD_u32, 0x0001_0000, (major << 16) | minor, 2 << 16] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b.extend_from_slice(&[0u8; 16]);
        b
    }

    #[test]
    fn agility_versions_are_read_from_the_file() {
        assert_eq!(super::agility_version(&core_bytes(1, 620)), Some(620));
        assert_eq!(super::agility_version(&core_bytes(1, 614)), Some(614));
        assert_eq!(super::agility_version(&core_bytes(10, 0)), None);
        assert_eq!(super::agility_version(&[0u8; 64]), None);
        assert_eq!(super::agility_version(&core_bytes(1, 620)[..48]), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_own_runtime_tells_its_version() {
        let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap();
        if let Ok(dll) = std::fs::read(system.join("System32").join("D3D12Core.dll")) {
            let v = super::exported_sdk_version(&dll).expect("System32's D3D12Core.dll exports D3D12SDKVersion");
            assert_eq!(super::os_runtime(), v.min(614));
        }
        assert_eq!(super::exported_sdk_version(&[0u8; 64]), None);
        assert_eq!(super::exported_sdk_version(b"MZ"), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_of_windows_own_direct3d_12_is_set_aside_for_system32s() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleFileNameW(module: *mut std::ffi::c_void, name: *mut u16, size: u32) -> u32;
        }
        let pre = super::DLI_NOTE_PRE_LOAD_LIBRARY;
        assert!(super::loads_system32s(pre, b"D3D12.dll", true) && super::loads_system32s(pre, b"d3d12.dll", true));
        assert!(!super::loads_system32s(pre, b"d3d12.dll", false), "nothing beside it, or not Windows' own");
        assert!(!super::loads_system32s(pre, b"dxgi.dll", true) && !super::loads_system32s(pre, b"D3D12Core.dll", true));
        assert!(!super::loads_system32s(0, b"d3d12.dll", true), "dliStartProcessing is not a load");

        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let own = std::fs::read(system.join("d3d12.dll")).unwrap();
        assert_eq!(super::windows_d3d12_version(&own).map(|v| v[0]), Some(10));
        let fixed = |v: [u32; 4]| -> Vec<u8> {
            let mut b = vec![0u8; 40];
            for w in [0xFEEF_04BD_u32, 0x0001_0000, (v[0] << 16) | v[1], (v[2] << 16) | v[3]] {
                b.extend_from_slice(&w.to_le_bytes());
            }
            b.extend_from_slice(&[0u8; 16]);
            b
        };
        let company: Vec<u8> = "Microsoft Corporation".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let windows_10_2004 = [fixed([10, 0, 19041, 423]), company.clone()].concat();
        assert_eq!(super::windows_d3d12_version(&windows_10_2004), Some([10, 0, 19041, 423]));
        assert_eq!(super::windows_d3d12_version(&fixed([10, 0, 19041, 423])), None);
        assert_eq!(super::windows_d3d12_version(&[fixed([2, 13, 0, 0]), company].concat()), None);
        assert_eq!(super::windows_d3d12_version(b"not a dll"), None);

        let module = super::system32_d3d12();
        assert!(!module.is_null());
        let mut buf = [0u16; 1024];
        let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase();
        assert_eq!(path, system.join("d3d12.dll").to_string_lossy().to_ascii_lowercase());
    }

    #[cfg(windows)]
    #[test]
    fn preload_prefers_used_pipelines_once_a_list_exists() {
        assert!(!super::preload_used(false, false, false));
        assert!(super::preload_used(false, false, true));
        assert!(super::preload_used(true, false, false));
        assert!(!super::preload_used(false, true, true));
        assert!(!super::preload_used(true, true, true));
    }

    #[cfg(windows)]
    #[test]
    fn preload_used_and_all_are_mutually_exclusive() {
        use clap::Parser;

        assert!(super::Cli::try_parse_from(["leila", "preload", "--used", "--all"]).is_err());
    }

}
