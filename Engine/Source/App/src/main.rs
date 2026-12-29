#[path = "Launch/advisor.rs"]
mod advisor;
#[path = "Launch/agility.rs"]
mod agility;
#[path = "Commands/census.rs"]
mod census;
#[path = "Hooks/copyback.rs"]
mod copyback;
#[path = "Launch/discord/discord.rs"]
mod discord;
#[path = "Tweaks/effects.rs"]
mod effects;
#[path = "Tweaks/hair.rs"]
mod hair;
#[path = "Tweaks/rain.rs"]
mod rain;
#[path = "Launch/record_room.rs"]
mod record_room;
#[path = "Tweaks/weather.rs"]
mod weather;
#[path = "Tweaks/weather_chapters.rs"]
mod weather_chapters;
#[path = "Tweaks/weather_seasons.rs"]
mod weather_seasons;
#[path = "Launch/header.rs"]
mod header;
#[path = "Hooks/heap_events.rs"]
mod heap_events;
#[path = "Hooks/hooks.rs"]
mod hooks;
#[path = "Launch/host_name.rs"]
mod host_name;
#[path = "Tweaks/hud_virtual.rs"]
mod hud_virtual;
#[path = "Commands/inspect.rs"]
mod inspect;
#[path = "Hooks/job_wake.rs"]
mod job_wake;
#[path = "Hooks/mips.rs"]
mod mips;
#[path = "Launch/mods.rs"]
mod mods;
#[cfg(windows)]
#[path = "Commands/nvprofile.rs"]
mod nvprofile;
#[path = "Hooks/pieces.rs"]
mod pieces;
#[path = "Commands/play.rs"]
mod play;
#[path = "Hooks/rage_opt.rs"]
mod rage_opt;
#[path = "Tweaks/reflection_filters.rs"]
mod reflection_filters;
#[path = "Commands/run.rs"]
mod run;
#[path = "Commands/seen_list.rs"]
mod seen_list;
#[path = "Commands/shader.rs"]
mod shader;
#[path = "Hooks/subrender.rs"]
mod subrender;
#[path = "Hooks/subrender_lpt.rs"]
mod subrender_lpt;
#[path = "Hooks/title_async.rs"]
mod title_async;
#[path = "Commands/support.rs"]
mod support;
#[path = "Commands/translate.rs"]
mod translate;
#[path = "Launch/vise.rs"]
mod vise;
#[path = "Commands/ziplogs.rs"]
mod ziplogs;
#[path = "Hooks/first_move.rs"]
mod first_move;
#[path = "Tweaks/looks.rs"]
mod looks;
#[path = "Launch/one_game.rs"]
mod one_game;
#[path = "Tweaks/ray_scene.rs"]
mod ray_scene;
#[path = "Launch/save_clock.rs"]
mod save_clock;
#[path = "Hooks/small_repairs.rs"]
mod small_repairs;
#[path = "Hooks/step_lock.rs"]
mod step_lock;
#[path = "Tweaks/sun_maps.rs"]
mod sun_maps;
#[path = "Hooks/table_search.rs"]
mod table_search;
#[path = "Tweaks/tex_scale.rs"]
mod tex_scale;
#[path = "Hooks/title_guards.rs"]
mod title_guards;
#[path = "Hooks/title_lists.rs"]
mod title_lists;
#[path = "Tweaks/trees.rs"]
mod trees;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "diagnostics")]
#[global_allocator]
static HEAP: leila_gpu::Counting<mimalloc::MiMalloc> = leila_gpu::Counting(mimalloc::MiMalloc);

#[derive(Parser)]
#[command(
    name = "leila",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[arg(help = "Display language (e.g. en, de, fr, es, pl, pt-BR, pt-PT, ru, tr, zh-CN, zh-TW, auto)")]
    #[arg(long, global = true, value_name = "TAG")]
    lang: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Play(play::Play),
    Preload {
        paths: Vec<PathBuf>,
    },
    GetD3d12,
    #[command(about = "Summarise one PE image: headers, sections, imports, TLS, build id")]
    Inspect {
        file: PathBuf,
        #[arg(help = "List every imported function")]
        #[arg(long)]
        imports: bool,
        #[arg(help = "List every exported function")]
        #[arg(long)]
        exports: bool,
    },
    #[command(about = "Aggregate the imports of every PE image under the given paths and show which ones our runtime covers. Defaults to the game directory (`LEILA_GAME_DIR`)")]
    Census {
        paths: Vec<PathBuf>,
        #[arg(help = "Do not count host pass-through as covered")]
        #[arg(long)]
        strict: bool,
        #[arg(help = "List every missing `dll!function`, most used first")]
        #[arg(long)]
        missing: bool,
    },
    #[command(about = "List the `dll!export` pairs an import library describes")]
    LibExports {
        lib: PathBuf,
        #[arg(help = "List every export, not just per-DLL counts")]
        #[arg(long)]
        list: bool,
    },
    #[command(about = "Find shader containers in files or directories (also inside engine archives, if uncompressed) and report their layout")]
    ShaderInfo {
        paths: Vec<PathBuf>,
        #[arg(help = "Print one line per container found")]
        #[arg(long)]
        verbose: bool,
        #[arg(help = "Also list the decoded native instructions (implies --verbose)")]
        #[arg(long)]
        disasm: bool,
    },
    #[command(about = "Run every shader found (containers, SGD5 files) through the translator and report what it cannot handle yet")]
    Translate {
        paths: Vec<PathBuf>,
        #[arg(help = "Check emitted DXIL with dxil.dll's validator (`LEILA_DXIL`, else the newest Windows SDK's)")]
        #[arg(long)]
        validate: bool,
        #[arg(help = "Also create a host D3D12 pipeline for each emitted shader")]
        #[arg(long)]
        pipelines: bool,
        #[arg(help = "Print one line per program and outcome")]
        #[arg(long)]
        list: bool,
        #[arg(help = "Worker threads (default: every logical core)")]
        #[arg(long)]
        jobs: Option<std::num::NonZeroUsize>,
        #[arg(help = "Save translated DXIL shaders into the runtime shader cache (`cache/shaders`)")]
        #[arg(long, conflicts_with_all = ["validate", "pipelines", "list"])]
        save_cache: bool,
        #[arg(help = "With `--save-cache`, exit 0 even when some shader containers fail to translate")]
        #[arg(long, requires = "save_cache")]
        best_effort: bool,
    },
    #[command(about = "Prepare, map and bind a title executable; with --execute, run it")]
    Run {
        exe: PathBuf,
        #[arg(help = "What unimplemented imports do when called")]
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        #[arg(help = "Disable host pass-through (everything must be implemented by us)")]
        #[arg(long)]
        strict: bool,
        #[arg(help = "Actually start the title. Without it, stop after binding")]
        #[arg(long)]
        execute: bool,
        #[arg(help = "The console model the title sees (device type, memory). Without it, the one chosen in the settings menu, else Series X")]
        #[arg(long, value_enum)]
        console: Option<Console>,
        #[arg(help = "The title's budget for streamed memory (texture levels and geometry) in MB, in place of the one it sets for the console it sees: for a card with less memory than that console. Lower only; the title drops levels to fit")]
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        stream_budget: Option<u64>,
        #[arg(help = "The budget of the card's memory the layer goes by, in MB, in place of the system's where it is lower: for a card other programs share, or to run as a smaller card")]
        #[arg(long, value_name = "MB", value_parser = parse_budget_mb)]
        card_budget: Option<u64>,
        #[arg(help = "Arguments for the title, after `--` (it reads the whole command line; a title that relaunches itself passes some)")]
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    #[command(about = "Show the paths the environment gives (`LEILA_GAME_DIR`, `LEILA_CACHE_DIR`, `LEILA_DATA_DIR`) and check them")]
    Config,
    #[command(about = "Inspect input devices and capture physical controls for a binding editor")]
    Input {
        #[command(subcommand)]
        command: InputCommand,
    },
    #[command(about = "Bundle the latest logs and settings into a ZIP. Review it for personal information before sharing")]
    ZipLogs {
        #[arg(help = "For a post in public: names, folders, addresses and keys are taken out, only the newest logs are packed, and the file is compressed")]
        #[arg(long)]
        support: bool,
        #[arg(help = "Another folder with logs (a launcher's own)")]
        #[arg(long)]
        folder: Vec<PathBuf>,
        #[arg(help = "Where the zip goes, instead of beside the logs")]
        #[arg(long)]
        out: Option<PathBuf>,
    },
    #[command(about = "Inspect or set NVIDIA's shader heap (driver setting `0x001ABC0F`) to 1024 or 2048 MiB to prevent `0x887A0005` Device Lost crashes, and the shader disk cache cap (\"Shader Cache Size\", `0x00AC8497`)")]
    #[cfg(windows)]
    NvProfile {
        #[arg(help = "Show the settings (the default): the global shader disk cache cap, then each executable's shader heap and shader disk cache cap")]
        #[arg(long, conflicts_with_all = ["mb", "dxcache_mb", "remove"])]
        status: bool,
        #[arg(help = "Set the shader heap to 1024 or 2048 MiB (requires Administrator)")]
        #[arg(long, value_name = "MB")]
        mb: Option<u32>,
        #[arg(help = "Set the shader disk cache cap (`0x00AC8497`) in the game's profile, not the global one: 4096..=1048576 MiB or `unlimited` (requires Administrator)")]
        #[arg(long, value_name = "MB|unlimited", value_parser = nvprofile::parse_dxcache_mb)]
        dxcache_mb: Option<u32>,
        #[arg(help = "Remove the \"Leila (shader heap)\" profile (requires Administrator)")]
        #[arg(long, conflicts_with_all = ["mb", "dxcache_mb", "exes"])]
        remove: bool,
        #[arg(help = "Extra executables to check by name or full path; --mb installs by basename")]
        #[arg(long = "exe", value_name = "EXE")]
        exes: Vec<String>,
    },
}

#[derive(Subcommand)]
enum InputCommand {
    #[command(about = "List connected pad devices as JSON")]
    ListDevices,
    #[command(about = "Capture the next physical key, mouse button or controller input as JSON")]
    Capture {
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    #[command(about = "List remappable controls and their defaults as JSON")]
    Actions,
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

const MAX_BUDGET_MB: u64 = 1_048_576;

fn parse_budget_mb(value: &str) -> Result<u64, String> {
    let mb = value
        .parse::<u64>()
        .map_err(|_| format!("budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"))?;
    if (1..=MAX_BUDGET_MB).contains(&mb) {
        Ok(mb)
    } else {
        Err(format!(
            "budget must be a positive integer in MB (1..={MAX_BUDGET_MB})"
        ))
    }
}

fn main() -> std::process::ExitCode {
    match real_main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", leila_core::redact::text(&format!("Error: {e:?}")));
            std::process::ExitCode::FAILURE
        }
    }
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();
    if let Command::Input { command } = &cli.command {
        use leila_hle::modules::gameinput::launcher;
        let json = match command {
            InputCommand::ListDevices => launcher::list_devices(),
            InputCommand::Capture { timeout_ms } => launcher::capture(*timeout_ms),
            InputCommand::Actions => {
                if let Ok(cfg) = leila_core::Config::load()
                    && let Some(game) = cfg.game_dir
                {
                    use leila_hle::runtime::{Title, set_title};
                    let manifest = std::fs::read_to_string(game.join("MicrosoftGame.config")).unwrap_or_default();
                    let mut title = Title::from_manifest(&manifest);
                    title.storage = cfg.data_dir.join(format!("{:08X}", title.id)).join("storage");
                    set_title(title);
                }
                launcher::actions()
            }
        };
        println!("{json}");
        return Ok(());
    }
    agility::choose();
    leila_core::logging::init();
    leila_tracy::thread_name("leila-main");
    leila_tracy::wait_for_profiler();
    leila_core::i18n::initialize(cli.lang.as_deref());
    match cli.command {
        Command::Input { .. } => unreachable!("input command handled before engine startup"),
        Command::Play(options) => {
            let resolution_chosen = options.explicit_resolution() || advisor::resolution_chosen_now(&options.exe);
            play::apply(&options);
            let console = Some(if options.series_s { Console::SeriesS } else { Console::SeriesX });
            header::print(&run_options(Unimplemented::Trap, false, true, console, None, None, 0));
            #[cfg(windows)]
            let own = nvprofile::own_path();
            let host = host_name::apply();
            #[cfg(windows)]
            let read = nvprofile::startup_heap(own);
            #[cfg(not(windows))]
            let read: Option<(Option<u32>, bool)> = None;
            leila_hle::settings::shader_heap_is(read.map(|(mb, _)| mb));
            let (stream_budget, card_budget) = run::menu_choices(&options.exe, None, None);
            advisor::check(
                read.and_then(|(mb, same_profile)| same_profile.then_some(mb)),
                Some(options.exe.as_path()),
                Some(options.series_s),
                Some(resolution_chosen),
            );
            mods::load_all(host);
            vise::start();
            run::run(&options.exe, Unimplemented::Trap, false, true, console, stream_budget, card_budget, &[])
        }
        Command::Preload { paths } => play::preload(&paths),
        Command::GetD3d12 => play::get_d3d12(),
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
            save_cache,
            best_effort,
        } => {
            if let Some(n) = view_limit_from_env(std::env::var("LEILA_VIEW_LIMIT").ok().as_deref()) {
                leila_hle::translate_as_host(n);
            }
            translate::run(
                paths,
                validate,
                pipelines,
                list,
                jobs.map(std::num::NonZeroUsize::get),
                save_cache,
                best_effort,
            )
        }
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            stream_budget,
            card_budget,
            title_args,
        } => {
            header::print(&run_options(unimplemented, strict, execute, console, stream_budget, card_budget, title_args.len()));
            #[cfg(windows)]
            let own = nvprofile::own_path();
            let host = execute.then(host_name::apply);
            #[cfg(windows)]
            let read = nvprofile::startup_heap(own);
            #[cfg(not(windows))]
            let read: Option<(Option<u32>, bool)> = None;
            leila_hle::settings::shader_heap_is(read.map(|(mb, _)| mb));
            let (stream_budget, card_budget) = run::menu_choices(&exe, stream_budget, card_budget);
            if let Some(host) = host {
                advisor::check(
                    read.and_then(|(mb, same_profile)| same_profile.then_some(mb)),
                    Some(exe.as_path()),
                    console.map(|c| c == Console::SeriesS),
                    None,
                );
                mods::load_all(host);
                vise::start();
            }
            run::run(
                &exe,
                unimplemented,
                strict,
                execute,
                console,
                stream_budget,
                card_budget,
                &title_args,
            )
        }
        Command::Config => show_config(),
        Command::ZipLogs { support, folder, out } => ziplogs::run(support, &folder, out.as_deref()),
        #[cfg(windows)]
        Command::NvProfile { status: _, mb, dxcache_mb, remove, exes } => {
            if remove {
                nvprofile::remove()
            } else if mb.is_some() || dxcache_mb.is_some() {
                let names = nvprofile::exe_names(Some(&nvprofile::own_name()), &exes);
                nvprofile::install(mb, dxcache_mb, &names)
            } else {
                nvprofile::status(&exes)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{describe_game_dir, parse_budget_mb, Cli};
    use clap::Parser;

    #[test]
    fn budget_parser_accepts_positive_values_without_shift_overflow() {
        assert_eq!(parse_budget_mb("1").unwrap(), 1);
        assert_eq!(parse_budget_mb("1048576").unwrap(), 1_048_576);
        assert!(parse_budget_mb("0").is_err());
        assert!(parse_budget_mb("1048577").is_err());
        assert!(parse_budget_mb("18446744073709551615").is_err());
    }

    #[test]
    fn run_budgets_reject_zero_and_values_above_one_tib() {
        for option in ["--stream-budget", "--card-budget"] {
            for value in ["0", "1048577"] {
                let parsed = Cli::try_parse_from(["leila", "run", "game.exe", option, value]);
                assert!(parsed.is_err(), "{option} {value} should be rejected");
            }
        }
        assert!(Cli::try_parse_from([
            "leila",
            "run",
            "game.exe",
            "--stream-budget",
            "1048576",
            "--card-budget",
            "1"
        ])
        .is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_remove_rejects_install_and_executable_arguments() {
        for args in [["--mb", "1024"], ["--exe", "other.exe"]] {
            let parsed = Cli::try_parse_from(["leila", "nv-profile", "--remove", args[0], args[1]]);
            assert_eq!(
                parsed.err().unwrap().kind(),
                clap::error::ErrorKind::ArgumentConflict
            );
        }
        assert!(Cli::try_parse_from(["leila", "nv-profile", "--remove"]).is_ok());
        assert!(
            Cli::try_parse_from(["leila", "nv-profile", "--mb", "1024", "--exe", "other.exe"])
                .is_ok()
        );
        for args in [vec!["--dxcache-mb", "unlimited"], vec!["--status"]] {
            let mut argv = vec!["leila", "nv-profile", "--remove"];
            argv.extend(&args);
            let parsed = Cli::try_parse_from(argv);
            assert_eq!(parsed.err().unwrap().kind(), clap::error::ErrorKind::ArgumentConflict, "{args:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn nv_profile_dxcache_cap_takes_a_bounded_size_or_unlimited() {
        for bad in ["0", "1024", "4095", "1048577", "lots"] {
            let parsed = Cli::try_parse_from(["leila", "nv-profile", "--dxcache-mb", bad]);
            assert_eq!(parsed.err().unwrap().kind(), clap::error::ErrorKind::ValueValidation, "{bad}");
        }
        for ok in [
            vec!["leila", "nv-profile", "--dxcache-mb", "unlimited"],
            vec!["leila", "nv-profile", "--dxcache-mb", "16384"],
            vec!["leila", "nv-profile", "--mb", "2048", "--dxcache-mb", "unlimited"],
            vec!["leila", "nv-profile", "--status"],
            vec!["leila", "nv-profile", "--status", "--exe", "other.exe"],
        ] {
            assert!(Cli::try_parse_from(ok.clone()).is_ok(), "{ok:?}");
        }
        for writes in [["--mb", "1024"], ["--dxcache-mb", "4096"]] {
            let parsed = Cli::try_parse_from(["leila", "nv-profile", "--status", writes[0], writes[1]]);
            assert_eq!(parsed.err().unwrap().kind(), clap::error::ErrorKind::ArgumentConflict, "{writes:?}");
        }
    }

    #[test]
    fn config_distinguishes_a_game_file_from_its_directory() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(describe_game_dir(Some(dir)), dir.display().to_string());
        assert!(describe_game_dir(Some(&dir.join("Cargo.toml"))).contains("expected a directory"));
    }
}

fn run_options(
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: usize,
) -> String {
    let mut options = Vec::new();
    match console {
        Some(Console::SeriesX) => options.push("--console series-x".to_owned()),
        Some(Console::SeriesS) => options.push("--console series-s".to_owned()),
        None => options.push("no --console (the settings menu's choice, else Series X)".to_owned()),
    }
    if execute {
        options.push("--execute".to_owned());
    }
    if strict {
        options.push("--strict".to_owned());
    }
    if matches!(unimplemented, Unimplemented::Zero) {
        options.push("--unimplemented zero".to_owned());
    }
    if let Some(mb) = stream_budget {
        options.push(format!("--stream-budget {mb}"));
    }
    if let Some(mb) = card_budget {
        options.push(format!("--card-budget {mb}"));
    }
    if title_args > 0 {
        options.push(format!("{title_args} arguments for the title"));
    }
    options.join(" ")
}

#[cfg(test)]
#[test]
fn run_options_are_said_without_the_titles_path() {
    assert_eq!(
        run_options(Unimplemented::Trap, false, true, Some(Console::SeriesS), None, Some(6144), 0),
        "--console series-s --execute --card-budget 6144"
    );
    assert_eq!(
        run_options(Unimplemented::Zero, true, false, None, Some(2500), None, 2),
        "no --console (the settings menu's choice, else Series X) --strict --unimplemented zero --stream-budget 2500 2 arguments for the title"
    );
}

fn describe_game_dir(path: Option<&std::path::Path>) -> String {
    match path {
        Some(p) if p.is_dir() => p.display().to_string(),
        Some(p) if p.is_file() => format!("{}  (expected a directory, got a file)", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    }
}

fn show_config() -> Result<()> {
    let cfg = leila_core::Config::load()?;
    let game = describe_game_dir(cfg.game_dir.as_deref());
    let tag = leila_core::i18n::language();
    let lang_name = leila_core::i18n::language_name(tag).unwrap_or(tag);
    println!("language    : {tag} ({lang_name})");
    println!("game_dir    : {game}");
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for p in cfg.game_dir.iter().chain([&cfg.cache_dir, &cfg.data_dir]) {
        if let Err(e) = leila_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn translate_requires_a_positive_worker_count() {
    let zero = Cli::try_parse_from(["leila", "translate", "--jobs", "0"]);
    assert_eq!(zero.err().unwrap().kind(), clap::error::ErrorKind::ValueValidation);
    assert!(Cli::try_parse_from(["leila", "translate", "--jobs", "1"]).is_ok());
    assert!(Cli::try_parse_from(["leila", "translate"]).is_ok());
}

#[cfg(test)]
#[test]
fn translate_save_cache_conflicts_with_report_flags() {
    assert!(Cli::try_parse_from(["leila", "translate", "--save-cache", "foo"]).is_ok());
    assert!(Cli::try_parse_from(["leila", "translate", "--save-cache", "--jobs", "4", "foo"]).is_ok());
    assert!(Cli::try_parse_from(["leila", "translate", "--save-cache", "--best-effort", "foo"]).is_ok());
    assert!(
        Cli::try_parse_from(["leila", "translate", "--best-effort", "foo"]).is_err(),
        "--best-effort must require --save-cache"
    );
    for flag in ["--validate", "--pipelines", "--list"] {
        assert!(
            Cli::try_parse_from(["leila", "translate", "--save-cache", flag, "foo"]).is_err(),
            "--save-cache must conflict with {flag}"
        );
    }
}

pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    use anyhow::Context;

    let paths = if paths.is_empty() {
        vec![leila_core::Config::load()?.game_dir.context("no paths given and LEILA_GAME_DIR is not set")?]
    } else {
        paths
    };
    for root in &paths {
        std::fs::metadata(root).with_context(|| format!("opening scan root {}", root.display()))?;
    }
    Ok(paths)
}

#[cfg(test)]
#[test]
fn scans_report_a_missing_root_even_when_another_exists() {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let missing = file.join("missing");
    assert!(default_paths(vec![file.clone()]).is_ok());
    let err = default_paths(vec![file, missing.clone()]).unwrap_err();
    assert!(err.to_string().contains(&*missing.to_string_lossy()));
}

fn view_limit_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod view_limit_tests {
    use super::view_limit_from_env;

    #[test]
    fn view_limit_accepts_shell_whitespace() {
        assert_eq!(view_limit_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("1024 ")), Some(1024));
        assert_eq!(view_limit_from_env(Some("\t1024\n")), Some(1024));
    }

    #[test]
    fn view_limit_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(view_limit_from_env(value), None, "{value:?}");
        }
    }
}
