use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[path = "native_1440p.rs"]
mod native_1440p;

#[path = "heap_budget.rs"]
mod heap_budget;

fn image_folder_with(images: &Path, suffix: &str) -> Result<std::path::PathBuf> {
    let name = images.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = images.with_file_name(format!("{name}-{suffix}"));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "LEILA_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

#[cfg(windows)]
fn check_startup_archive(path: &Path) -> Result<()> {
    use std::io::Read;
    let mut magic = [0; 4];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).with_context(|| {
        format!(
            "cannot read the startup archive {}: the title stops at its start without it. \
             Check that this file from your package is there and readable",
            path.display()
        )
    })?;
    anyhow::ensure!(
        magic == *b"9FPR",
        "{} is not an RPF9 archive (it starts with {magic:02X?}): the title stops at its start with it. \
         Restore it from your package",
        path.display()
    );
    Ok(())
}

#[cfg(windows)]
const ARCHIVE_CHECK_ENV: &str = "LEILA_ARCHIVE_CHECK";

#[cfg(windows)]
fn damaged_archives(title_dir: &Path) -> Vec<std::path::PathBuf> {
    use std::io::Read;
    let is_rpf = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf"));
    let beside = std::fs::read_dir(title_dir).into_iter().flatten().flatten().map(|e| e.path());
    let pack = walkdir::WalkDir::new(title_dir.join("pack")).into_iter().flatten().map(|e| e.into_path());
    let mut damaged: Vec<std::path::PathBuf> = beside
        .chain(pack)
        .filter(|p| is_rpf(p) && p.is_file())
        .filter(|p| {
            let mut magic = [0; 4];
            !std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut magic)).is_ok_and(|()| magic == *b"9FPR")
        })
        .collect();
    damaged.sort();
    damaged
}

#[cfg(windows)]
fn missing_archives(title_dir: &Path, names: &[&str]) -> Vec<(String, Vec<String>)> {
    let present: Vec<String> = std::fs::read_dir(title_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names
        .iter()
        .filter(|name| !title_dir.join(name).is_file())
        .map(|name| {
            let stem = name.strip_suffix(".rpf").unwrap_or(name).to_ascii_lowercase();
            let mut alike: Vec<String> = present
                .iter()
                .filter(|p| {
                    let p = p.to_ascii_lowercase();
                    p.starts_with(&stem) && p.ends_with(".rpf")
                })
                .cloned()
                .collect();
            alike.sort();
            ((*name).to_owned(), alike)
        })
        .collect()
}

#[cfg(windows)]
fn check_archives(title_dir: &Path, names: &[&str]) -> Result<()> {
    if std::env::var(ARCHIVE_CHECK_ENV).is_ok_and(|v| v.trim() == "0") {
        return Ok(());
    }
    let missing: Vec<String> = missing_archives(title_dir, names)
        .into_iter()
        .map(|(name, alike)| match alike.as_slice() {
            [] => name,
            _ => format!("{name} (there is {}: rename it if it is that archive)", alike.join(", ")),
        })
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "{} of the game's archives are not beside {}: {}. The title stops without them. Put the \
         package's archives in the folder of game_scarlett_master.exe (`--set {ARCHIVE_CHECK_ENV}=0` \
         starts anyway)",
        missing.len(),
        title_dir.display(),
        missing.join("; ")
    );
    let damaged = damaged_archives(title_dir);
    let names: Vec<String> =
        damaged.iter().map(|p| p.strip_prefix(title_dir).unwrap_or(p).display().to_string()).collect();
    anyhow::ensure!(
        names.is_empty(),
        "{} of the game's archives do not start as RPF9 archives, so they are damaged (often blocks \
         zeroed by an interrupted or resumed download): {}. The title stops on them later, at an \
         address that names nothing. Restore them from your package (`--set {ARCHIVE_CHECK_ENV}=0` \
         starts anyway)",
        names.len(),
        names.join(", ")
    );
    Ok(())
}

#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(any(windows, test))]
const SKIP_FILE_CHECK_ENV: &str = "LEILA_SKIP_FILE_CHECK";

#[cfg(any(windows, test))]
fn check_package_files(
    build: &'static leila_game::KnownBuild,
    dir: &Path,
    execute: bool,
    skip: Option<&str>,
) -> Result<()> {
    let check = leila_game::check_package(build, dir);
    let shown = |path: &str| {
        path.split('/')
            .fold(dir.to_path_buf(), |p, part| p.join(part))
            .display()
            .to_string()
    };
    for (file, size) in &check.other_size {
        println!(
            "package files  {} is {size} bytes, not {} as in a copy that runs: if the title stops while loading, check this file",
            shown(file.path),
            file.size
        );
    }
    if check.missing.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = check
        .missing
        .iter()
        .map(|f| format!("{} is not there: without it {}", shown(f.path), f.without))
        .collect();
    let message = format!(
        "the game's files are incomplete, or from another packaging than this executable: {}. \
         Verify the game's files, or copy them again",
        list.join("; ")
    );
    println!("missing files  {message}");
    if execute && skip != Some("1") {
        anyhow::bail!("{message} ({SKIP_FILE_CHECK_ENV}=1 runs it anyway)");
    }
    Ok(())
}

fn changed_copy(exe: &Path) -> String {
    let len = std::fs::metadata(exe).map_or(0, |m| m.len());
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    let stock = exe
        .parent()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.as_path() != exe
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().starts_with(&stem))
                && std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == len)
        })
        .find(|p| std::fs::read(p).is_ok_and(|bytes| blake3::hash(&bytes).to_hex().as_str() == native_1440p::RETAIL_BUILD));
    match stock {
        Some(stock) => format!(
            "{} is not the unchanged retail executable: it was changed in place (for example by an FPS patch). The unchanged one is {}: copy it back over the changed one. {WITHOUT_THE_1440P_PATCH} (For more than 30 fps, F1's FRAME RATE CAP needs no patch.)",
            exe.display(),
            stock.display()
        ),
        None => format!(
            "{} is not the unchanged retail executable of version 1.0.2.1 (another build, or changed in place, for example by an FPS patch): restore it. {WITHOUT_THE_1440P_PATCH}",
            exe.display()
        ),
    }
}

const WITHOUT_THE_1440P_PATCH: &str = "The 2560x1440 picture needs that file, with DLSS on or off. Without it, \
     set SERIES X PICTURE to 3840X2160 (`LEILA_MENU_RES=4k` in leila-settings.txt) or CONSOLE to SERIES S: \
     those start with this file, though DLSS may then leave the game's own upscaling in place.";

fn title_executable(given: &Path) -> Result<std::path::PathBuf> {
    if !given.is_dir() {
        anyhow::ensure!(given.exists(), "{} does not exist: give the title's executable, or the folder it is in", given.display());
        return Ok(given.to_path_buf());
    }
    let mut exes: Vec<std::path::PathBuf> = std::fs::read_dir(given)
        .with_context(|| format!("listing {}", given.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
        .collect();
    exes.sort();
    let game = |p: &std::path::PathBuf| {
        p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("game"))
    };
    if exes.len() > 1 && exes.iter().filter(|p| game(p)).count() == 1 {
        exes.retain(game);
    }
    match exes.as_slice() {
        [one] => Ok(one.clone()),
        [] => anyhow::bail!(
            "{} is a folder with no executable in it: give the title's executable, or the folder it is in",
            given.display()
        ),
        _ => anyhow::bail!("{} is a folder with {} executables in it: give the title's own", given.display(), exes.len()),
    }
}

#[cfg(windows)]
fn upscaler_mode(
    wanted: bool,
    dlss_available: bool,
    series_s: bool,
    asked: leila_hle::streamline::Mode,
) -> (Option<leila_hle::streamline::Mode>, Option<&'static str>) {
    use leila_hle::streamline::Mode;
    match (wanted, dlss_available, series_s) {
        (false, _, _) => (None, None),
        (true, true, _) => (Some(asked), None),
        (true, false, false) => (
            None,
            Some(
                "the title's FidelityFX path is left out: without DLSS the title's own FidelityFX upscales, which takes the Series S sizes only (1920x1080 out), and at this output the title stops at its first upscaling; frame generation and LEILA_FSR_PATH need DLSS on Series X",
            ),
        ),
        (true, false, true) if matches!(asked, Mode::Dlaa | Mode::Quality) => (Some(asked), None),
        (true, false, true) => (
            Some(Mode::Quality),
            Some(
                "scene at 1280x720 (quality): without DLSS the title's own FidelityFX upscales, which takes 1280x720 or 1920x1080 in only",
            ),
        ),
    }
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use leila_hle::{HleResolver, HostPolicy};
    use leila_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    if execute {
        check_cpu_features()?;
        crate::play::prefer_hardware_rt_env();
    }
    leila_hle::modules::lifecycle::wait_for_previous();
    let cfg = leila_core::Config::load()?;
    if let Some(dir) = cfg.prepare_page_files()? {
        leila_hle::modules::xmem::use_page_files(dir);
    }
    if std::env::var("LEILA_CARD_CPU_FILE").as_deref() == Ok("1") {
        let folder = match crate::play::linux_tmpfs_mirrors() {
            Some(folder) => folder,
            None => cfg.cache_subdir("cpu-mirrors")?.canonicalize()?,
        };
        leila_hle::cpu_mirror_files(folder)?;
    }
    let mut asked = leila_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    asked.series_s = matches!(console, Console::SeriesS);
    if asked.fit_console() {
        println!("upscaling      no DLAA on Series S: its 1920x1080 scene stops the game at the start; the game's 1280x720 (quality) instead");
    }
    let output_1440p = ["LEILA_RENDER_1080P", "LEILA_NATIVE_1440P"].iter().any(|v| std::env::var(v).as_deref() == Ok("1"));
    let full_size_fits = matches!(console, Console::SeriesX) && output_1440p;
    let mode = asked.mode.for_scene(full_size_fits);
    if mode != asked.mode {
        println!(
            "upscaling      {} needs a scene the size of the output, which the title has no room for here (only Series X with the 1440p output): {} instead",
            asked.mode.name(),
            mode.name()
        );
        asked.mode = mode;
    }
    let s_output = [native_1440p::width(), native_1440p::height()];
    let s_larger = asked.series_s && asked.dlss && output_1440p;
    let mode = if s_larger { asked.mode.for_series_s_output(s_output) } else { asked.mode };
    if mode != asked.mode {
        println!(
            "upscaling      Series S at a {}x{} output: {} instead of {} (a scene of 1280x720 at most)",
            s_output[0],
            s_output[1],
            mode.name(),
            asked.mode.name()
        );
    }
    let mode_asked = std::mem::replace(&mut asked.mode, mode);
    let available = leila_hle::streamline::init(&asked);
    if s_larger && !available.dlss {
        asked.mode = mode_asked;
    }
    if series_s_larger_output_left_out(asked.series_s, output_1440p, available.dlss) {
        println!("display        Series S: LEILA_NATIVE_1440P left out: a larger output needs DLSS (without it the scene would be 2560x1440 and the title stops at boot); the game's 1920x1080 stays");
        unsafe {
            for v in ["LEILA_NATIVE_1440P", "LEILA_RENDER_1080P", "LEILA_NATIVE_SIZE"] {
                std::env::remove_var(v);
            }
        }
    }
    let pc_fsr = execute
        && !available.dlss
        && std::env::var("LEILA_PC_FSR").as_deref() == Ok("1")
        && leila_hle::modules::fidelityfx::init_pc(&asked.fidelityfx_dir);
    let pc_fg4 = pc_fsr && asked.fsr_framegen
        && leila_hle::streamline::enable_host_fsr4(&asked.fidelityfx_dir);
    let fsr_path = std::env::var_os("LEILA_FSR_PATH").is_some_and(|v| v == "1");
    let pc_mode = pc_fsr && matches!(console, Console::SeriesX);
    let (upscaler, changed) = upscaler_mode(
        available.dlss || available.framegen || available.fsr_framegen || pc_mode || fsr_path,
        available.dlss || pc_mode,
        asked.series_s,
        asked.mode,
    );
    if pc_fsr {
        println!("upscaling      PC FidelityFX; experimental FSR 4 frame generation {}", if pc_fg4 { "requested" } else { "off" });
    }
    if let Some(why) = changed {
        println!("upscaling      {why}");
    }
    for (i, line) in leila_hle::streamline::notice_at_start().iter().enumerate() {
        println!("{}{line}", if i == 0 { "frame gen      " } else { "               " });
    }
    if leila_hle::modules::audio::output::has_playback_device() == Some(false) {
        use leila_hle::modules::audio::output::NO_OUTPUT_NOTICE;
        for (i, line) in NO_OUTPUT_NOTICE.iter().enumerate() {
            println!("{}{line}", if i == 0 { "audio          " } else { "               " });
        }
        leila_hle::start_notice::add(&NO_OUTPUT_NOTICE);
    }
    if let Some(mode) = upscaler.filter(|_| fsr_path && !asked.any()) {
        println!("upscaling      the title's own FidelityFX at the {} scale (LEILA_FSR_PATH=1)", mode.name());
    }
    if asked.any() {
        println!(
            "upscaling      DLSS {}, frame generation {}{}",
            if available.dlss { "on" } else if asked.dlss { "asked, not available" } else { "off" },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            upscaler.map(|m| format!(", scene at the {} scale ({})", m.name(), m.scale())).unwrap_or_default()
        );
    }
    let found = title_executable(exe)?;
    let exe = found.as_path();
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = leila_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    let build = leila_game::identify(&hash);
    match build {
        Some(build) => {
            println!("build          {} ({hash})", build.label);
            if execute {
                let title_dir = exe.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
                check_archives(title_dir, build.archives)?;
                check_startup_archive(&title_dir.join(build.startup_archive))?;
            }
        }
        None => println!("build          unknown ({hash})"),
    }
    if let Some(build) = build {
        let skip = std::env::var(SKIP_FILE_CHECK_ENV).ok();
        check_package_files(build, exe.parent().unwrap_or(Path::new(".")), execute, skip.as_deref())?;
    }
    apply_title_patches(&mut prepared, build, upscaler.is_none())?;

    let render_1080p = std::env::var("LEILA_RENDER_1080P").as_deref() == Ok("1");
    let native_1440p = render_1080p || std::env::var("LEILA_NATIVE_1440P").as_deref() == Ok("1");
    let images = if native_1440p {
        let series_s = matches!(console, Console::SeriesS);
        if upscaler.is_some() && render_1080p {
            println!("display        LEILA_RENDER_1080P is left out: LEILA_DLSS_MODE sets the scene's size");
        }
        let (w, h) = native_1440p::prepare(&mut prepared, render_1080p && upscaler.is_none(), series_s)
            .map_err(|e| if build.is_some() { e } else { e.context(changed_copy(exe)) })?;
        unsafe {
            std::env::set_var("LEILA_NATIVE_1440P", "1");
        }
        match upscaler.map(|mode| (mode, native_1440p::prepare_upscaler(&mut prepared, mode))) {
            Some((mode, Ok(()))) => {
                let [rw, rh] = mode.render_size([native_1440p::width(), native_1440p::height()]);
                println!(
                    "display        {}x{} SDR, scene {rw}x{rh} through the title's FidelityFX path ({})",
                    native_1440p::width(),
                    native_1440p::height(),
                    mode.name()
                );
                cfg.cache_subdir(&format!("images/native-{}x{}-upscaler-{}-sdr{}", native_1440p::width(), native_1440p::height(), mode.name(), if series_s { "-s" } else { "" }))?
            }
            other => {
                if let Some((_, Err(e))) = other {
                    println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                }
                println!("display        {}x{} SDR, scene {w}x{h}", native_1440p::width(), native_1440p::height());
                cfg.cache_subdir(&format!("images/{}-{}x{}-sdr{}", if render_1080p { "1080p-to" } else { "native" }, native_1440p::width(), native_1440p::height(), if series_s { "-s" } else { "" }))?
            }
        }
    } else if let Some(mode) = upscaler {
        match native_1440p::prepare_upscaler(&mut prepared, mode) {
            Ok(()) => {
                println!("display        the title's output, scene at {} of it through its FidelityFX path ({})", mode.scale(), mode.name());
                cfg.cache_subdir(&format!("images/upscaler-{}", mode.name()))?
            }
            Err(e) => {
                println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else if std::env::var("LEILA_RENDERER_TEMPORAL").as_deref() == Ok("1") {
        match native_1440p::prepare_temporal(&mut prepared) {
            Ok(()) => {
                println!("display        the title's own temporal pass (renderer 6), not its FidelityFX path (LEILA_RENDERER_TEMPORAL=1)");
                cfg.cache_subdir("images/renderer-temporal")?
            }
            Err(e) => {
                println!("display        the renderer was not patched: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else if std::env::var("LEILA_NATIVE_4K").as_deref() == Ok("1") && matches!(console, Console::SeriesX) {
        match native_1440p::prepare_native_scene(&mut prepared) {
            Ok(()) => {
                println!("display        the title's output, scene at its full size through the title's own temporal pass (no upscaler)");
                cfg.cache_subdir("images/native-scene")?
            }
            Err(e) => {
                println!("display        the full-size scene was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else {
        cfg.cache_subdir("images")?
    };
    let series_x = matches!(console, Console::SeriesX);
    let rt_heap = if series_x { &heap_budget::SERIES_X } else { &heap_budget::SERIES_S };
    let s_4k = !series_x && s_larger && available.dlss && s_output == [3840, 2160];
    if s_4k {
        println!("display        3840x2160 on Series S is experimental: on a card under 10 GB it may run out of video memory, stutter or crash (one test peaked at 5.6 GB)");
    }
    let images = match heap_budget::rt_heap_asked(rt_heap).or(s_4k.then_some(heap_budget::S_4K_RT_HEAP)) {
        Some(bytes) => match heap_budget::prepare_rt_heap(&mut prepared, rt_heap, bytes) {
            Ok(()) => {
                println!("memory         render-target heap {} MB (stock {} MB)", bytes >> 20, rt_heap.stock_heap >> 20);
                image_folder_with(&images, &format!("rtheap{}", bytes >> 20))?
            }
            Err(e) => {
                println!("memory         the render-target heap was not made bigger: {e:#}");
                images
            }
        },
        None => images,
    };
    let images = match heap_budget::scene_pool_s_asked().or(s_4k.then_some(heap_budget::S_4K_SCENE_POOL)).filter(|_| !series_x) {
        Some(units) => match heap_budget::prepare_scene_pool_s(&mut prepared, units) {
            Ok(()) => {
                println!("memory         scene pool {} MB (stock 297 MB)", units / 16);
                image_folder_with(&images, &format!("scenepool{}", units / 16))?
            }
            Err(e) => {
                println!("memory         the scene pool was not made bigger: {e:#}");
                images
            }
        },
        None => images,
    };
    let images = match heap_budget::scene_pool_asked().filter(|_| series_x) {
        Some(units) => match heap_budget::prepare_scene_pool(&mut prepared, units) {
            Ok(array) => {
                println!("memory         scene pool {} MB (stock 710 MB), its array of units in a new section at +{array:#x}", units / 16);
                image_folder_with(&images, &format!("scenepool{}", units / 16))?
            }
            Err(e) => {
                println!("memory         the scene pool was not made bigger: {e:#}");
                images
            }
        },
        None => images,
    };
    leila_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let image = leila_loader::load(&prepared, &images)?;
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    leila_hle::runtime::set_main_image(image.base());
    leila_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = leila_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    leila_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    leila_hle::modules::files::mount_at('T', &temp);
    if let Some(data) = storage.parent()
        && let Some(line) = leila_hle::save_share::start(data, title_dir)
    {
        println!("saves          {line}");
    }
    leila_hle::runtime::set_title(leila_hle::runtime::Title { storage, ..title });
    leila_hle::console::set(match console {
        Console::SeriesX => leila_hle::console::Console::SeriesX,
        Console::SeriesS => leila_hle::console::Console::SeriesS,
    });
    println!("console        {}", leila_hle::console::current().name());
    let dlls = leila_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        leila_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor Leila provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    let with_dlls = leila_hle::modules::bink::SkipMovies { inner: &with_dlls };
    #[cfg(windows)]
    let with_dlls = BuilderWatch(&with_dlls);
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    let interposed = leila_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    show(&exe_name, image.bind_imports(&interposed, policy)?);
    if execute && keyboard_selected() {
        redraw_prompts(&image, build, leila_game::prompts::Style::KeyCaps);
    } else if execute && playstation_selected() {
        redraw_prompts(&image, build, leila_game::prompts::Style::PlayStation);
    } else if execute {
        println!(
            "prompts        gamepad pictures: CONTROLS is not KEYBOARD or DUALSENSE, MOUSE AND KEYBOARD is off and LEILA_PROMPTS is not playstation (or auto with a PlayStation pad connected)"
        );
    }
    #[cfg(windows)]
    if execute && let Some(heap) = build.and_then(|b| b.graphics_heap) {
        leila_hle::heap_twin_layout(heap.total, heap.prefix, heap.kind);
    }
    #[cfg(windows)]
    if execute
        && let Some(cbv) = build.and_then(|b| b.cbv_align)
        && leila_hle::cbv_align_level() > 0
    {
        use leila_loader::cbv_align::{Detour, Plan, Swap, install};
        let swap = |p: &leila_game::CodePatch| Swap { name: p.name, rva: p.rva as usize, expect: p.expect, write: p.write };
        let plan = Plan {
            pool: cbv.pool.iter().map(swap).collect(),
            view_block: Some(swap(&cbv.view_block)),
            heap_shifts: cbv.heap_shifts.iter().map(swap).collect(),
            heap_rounds: cbv.heap_rounds.iter().map(|d| Detour { name: d.name, rva: d.rva as usize, expect: d.expect, body: d.body }).collect(),
        };
        let level = leila_hle::cbv_align_level();
        let size = image.info().size_of_image as usize;
        let done = unsafe { install(image.base(), size, level, &plan) };
        println!(
            "constants      at 256 bytes (LEILA_CBV_ALIGN={level}): {} of {} pool places{}",
            done.pool,
            plan.pool.len(),
            if level >= 2 { format!(", per-view block {}, material heap {}", if done.view_block { "changed" } else { "left" }, if done.heap { "changed" } else { "left" }) } else { String::new() }
        );
    }
    if execute {
        let size = image.info().size_of_image as usize;
        let known = build.map_or(&[][..], |b| b.write_sites);
        unsafe { leila_loader::write_sites::apply_asked(&image_name, image.base(), size, known) };
    }
    #[cfg(windows)]
    if execute && leila_hle::heap_hooks::on() {
        use leila_loader::heap_sites::{apply, sites};
        let size = image.info().size_of_image as usize;
        let sites = sites();
        match unsafe { apply(image.base(), size, leila_hle::heap_hooks::cells_address(), leila_hle::heap_hooks::resolve_address(), &sites) } {
            Ok((hooked, mirror)) => {
                println!("heap hooks: {} places of the title's stores into its view heap hooked", hooked.len());
                leila_hle::heap_hooks::hooked(image.base(), size, hooked.iter().map(|h| (h.span, h.stub, h.len)).collect(), mirror);
                leila_hle::heap_hooks::trace_to(temp.with_file_name("heap-writers.tsv"));
            }
            Err(why) => {
                println!("heap hooks: off for this executable: {why}");
                leila_hle::heap_hooks::refused(&why);
            }
        }
    }
    #[cfg(windows)]
    if execute {
        use leila_loader::frame_rate::{
            Patched, SITES, apply, asked_interval_ms, asked_interval_us, title_interval_us, title_rate,
        };
        let coupled = asked_interval_ms();
        let clock = coupled
            .map(|ms| (ms, "LEILA_FRAME_INTERVAL_MS"))
            .or_else(|| asked_interval_us().map(|us| (us as f64 / 1000.0, "LEILA_FRAME_INTERVAL_US")));
        if let Some((ms, from)) = clock {
            let asked = std::env::var("LEILA_TITLE_FPS").ok();
            if let Some(rate) = title_rate(ms, asked.as_deref()) {
                let size = image.info().size_of_image as usize;
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                if done.iter().all(|&status| status == Patched::Done) {
                    println!("frame rate: our clock {ms} ms ({from}); the title's rate {rate} ({} reads patched; it asks for {} us at 60 Hz)", done.len(), title_interval_us(rate, false));
                } else {
                    if coupled.is_some() {
                        leila_hle::decline_coupled_interval();
                    }
                    eprintln!("frame rate: could not patch all title-rate sites for {from}={ms} ms");
                }
            } else if asked.as_deref().is_some_and(|spec| spec.trim() == "off") {
                println!("frame rate: our clock {ms} ms ({from}); the title's own rate left as it is");
            } else {
                if coupled.is_some() {
                    leila_hle::decline_coupled_interval();
                }
                eprintln!("frame rate: invalid LEILA_TITLE_FPS with {from}={ms} ms");
            }
        }
    }
    #[cfg(windows)]
    if execute && leila_loader::frame_rate::max_step_on() {
        let size = image.info().size_of_image as usize;
        match unsafe { leila_loader::frame_rate::apply_max_step(image.base(), size) } {
            Ok(()) => println!("game speed: the timers' longest step 250 ms, full speed down to 4 fps"),
            Err(why) => println!("game speed: the title's own longest step ({why})"),
        }
    }
    #[cfg(windows)]
    if execute && leila_loader::leila_actions::wanted() {
        leila_loader::leila_actions::set_online(leila_hle::modules::xnetworking::online());
        match unsafe { leila_loader::leila_actions::start(image.base(), image.info()) } {
            Ok(said) => {
                println!("leila menu: {said}; F2 or F4 opens it");
                leila_hle::provide_leila_actions(leila_hle::LeilaActions { ask: leila_ask, last: leila_loader::leila_actions::last, status: leila_status });
                leila_hle::install_leila_font(image.base());
                leila_hle::set_leila_music_dir(title_dir, image.base());
            }
            Err(why) => println!("leila menu: off: {why}"),
        }
    }
    #[cfg(windows)]
    if execute && leila_loader::save_capture::folder().is_some() {
        let size = image.info().size_of_image as usize;
        let set = unsafe { leila_loader::save_capture::apply(image.base(), size) };
        println!("save capture: {}", if set { "on" } else { "off (not this build of the title)" });
    }
    #[cfg(windows)]
    if execute {
        let size = image.info().size_of_image as usize;
        let held = unsafe { leila_loader::detail::hold_asked(image.base(), size) };
        println!("detail: {held} values kept");
    }
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    leila_loader::report_crashes();
    leila_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    leila_hle::runtime::use_console_timers();
    unsafe { leila_hle::mousehook::install(image.base()) };
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    timers(image.base(), image.info().size_of_image as usize);
    #[cfg(not(feature = "diagnostics"))]
    if std::env::var_os("LEILA_CAPTURE").is_some() {
        eprintln!("Leila: LEILA_CAPTURE is set, but this build has no diagnostics feature: nothing is captured");
    }
    quiet_title_watchdog(image.base(), image.info().size_of_image as usize);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    leila_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    let _awake = if leila_hle::awake::asked() {
        match leila_hle::awake::hold() {
            Some(held) => {
                println!("display        the screen stays on while the title runs");
                Some(held)
            }
            None => {
                println!("display        the screen could not be held on: the power plan's timeouts apply");
                None
            }
        }
    } else {
        println!("display        the power plan's own screen timeout (LEILA_KEEP_AWAKE=0)");
        None
    };
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    #[cfg(windows)]
    leila_hle::heap_hooks::write_trace();
    Ok(())
}

fn keyboard_selected() -> bool {
    keyboard_selected_by(std::env::var("LEILA_CONTROLS").ok().as_deref(), std::env::var("LEILA_MNK").ok().as_deref())
        && !xbox_asked(std::env::var("LEILA_PROMPTS").ok().as_deref())
}

fn keyboard_selected_by(controls: Option<&str>, mnk: Option<&str>) -> bool {
    controls.is_some_and(|c| c.eq_ignore_ascii_case("keyboard")) || mnk == Some("1")
}

fn xbox_asked(prompts: Option<&str>) -> bool {
    prompts.is_some_and(|p| p.eq_ignore_ascii_case("xbox"))
}

fn playstation_selected() -> bool {
    let prompts = std::env::var("LEILA_PROMPTS").ok();
    playstation_selected_by(std::env::var("LEILA_CONTROLS").ok().as_deref(), prompts.as_deref())
        || prompts.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("auto")) && {
            let found = leila_hle::modules::gameinput::playstation_pad_present();
            println!(
                "prompts        LEILA_PROMPTS=auto: {}",
                if found { "a PlayStation pad is connected" } else { "no PlayStation pad connected" }
            );
            found
        }
}

fn playstation_selected_by(controls: Option<&str>, prompts: Option<&str>) -> bool {
    controls.is_some_and(|c| c.eq_ignore_ascii_case("dualsense"))
        || prompts.is_some_and(|p| p.eq_ignore_ascii_case("playstation"))
}

#[cfg(test)]
mod prompt_choice_tests {
    use super::{keyboard_selected_by, playstation_selected_by};

    #[test]
    fn keys_only_when_keyboard_is_selected() {
        assert!(keyboard_selected_by(Some("keyboard"), None));
        assert!(keyboard_selected_by(None, Some("1")));
        assert!(keyboard_selected_by(Some("gamepad"), Some("1")));
        assert!(!keyboard_selected_by(None, None));
        assert!(!keyboard_selected_by(Some("gamepad"), None));
        assert!(!keyboard_selected_by(Some("dualsense"), Some("0")));
    }

    #[test]
    fn xbox_pictures_when_asked() {
        assert!(super::xbox_asked(Some("xbox")));
        assert!(super::xbox_asked(Some("Xbox")));
        assert!(!super::xbox_asked(Some("playstation")));
        assert!(!super::xbox_asked(None));
        assert!(!playstation_selected_by(None, Some("xbox")));
    }

    #[test]
    fn playstation_buttons_with_dualsense_or_when_asked() {
        assert!(playstation_selected_by(Some("dualsense"), None));
        assert!(playstation_selected_by(None, Some("playstation")));
        assert!(playstation_selected_by(Some("gamepad"), Some("PlayStation")));
        assert!(!playstation_selected_by(None, None));
        assert!(!playstation_selected_by(Some("gamepad"), None));
        assert!(!playstation_selected_by(None, Some("gamepad")));
        assert!(!playstation_selected_by(Some("keyboard"), Some("keys")));
    }
}

#[cfg(windows)]
fn redraw_prompts(
    image: &leila_loader::LoadedImage,
    build: Option<&leila_game::KnownBuild>,
    style: leila_game::prompts::Style,
) {
    use leila_game::prompts::Style;
    let what = match style {
        Style::KeyCaps => "keyboard keys",
        Style::PlayStation => "PlayStation symbols",
    };
    let Some(build) = build else {
        println!("prompts        gamepad pictures: {what} require a known build");
        return;
    };
    if style == Style::KeyCaps {
        if !leila_hle::modules::gameinput::uses_stock_key_prompts() {
            println!("prompts        gamepad pictures: controller mode or legacy keyboard profile");
            return;
        }
        if let Some(keys) = leila_hle::modules::gameinput::prompt_keys() {
            leila_game::prompts::use_bound_keys(keys);
        }
        leila_game::prompts::use_printed_letters(leila_hle::modules::gameinput::printed_letters());
    }
    match unsafe { leila_game::prompts::hook::install(image, build.key_prompts, style) } {
        Ok(()) => println!("prompts        {what}: hook placed"),
        Err(refused) => println!("prompts        gamepad pictures: {refused}"),
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &leila_loader::LoadedImage, cfg: &leila_core::Config) {
    leila_loader::dump_stacks_on_schedule();
    leila_loader::profile_on_schedule(leila_hle::frame_phase);
    leila_loader::sample_on_request(|| {
        let beside_log = std::env::var_os("LEILA_LOG_FILE")
            .filter(|p| !p.is_empty())
            .and_then(|p| Some(std::path::PathBuf::from(p).parent()?.to_path_buf()))
            .filter(|dir| !dir.as_os_str().is_empty());
        beside_log.or_else(|| cfg.cache_subdir("logs").ok())
    });
    leila_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("LEILA_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    leila_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("LEILA_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva.checked_add(4).is_some_and(|end| end <= size))
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("Leila: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

#[cfg(windows)]
fn timers(base: usize, size: usize) {
    use leila_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("LEILA_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "Leila: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                leila_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

#[cfg(windows)]
fn quiet_title_watchdog(base: usize, size: usize) {
    const TRAP: usize = 0x23cf683;
    const TRAP_BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d];
    const QUIT: usize = 0x71b6340;
    if std::env::var_os("LEILA_TITLE_WATCHDOG").is_some_and(|v| v == "1") {
        return;
    }
    if TRAP + TRAP_BYTES.len() > size || QUIT >= size {
        return;
    }
    let found = unsafe { std::slice::from_raw_parts((base + TRAP) as *const u8, TRAP_BYTES.len()) };
    if found != TRAP_BYTES {
        eprintln!("Leila: the title's watchdog was not found where it is in the image this was made for: left alone");
        return;
    }
    eprintln!(
        "Leila: the title's 30 s watchdog is told to quit, so a long stall is not ended as a crash at +0x23cf683 \
         (LEILA_TITLE_WATCHDOG=1: left alone)"
    );
    let flag = base + QUIT;
    let started = std::thread::Builder::new().name("leila-watchdog-off".to_owned()).spawn(move || {
        loop {
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
    if let Err(error) = started {
        eprintln!("Leila: the title's watchdog could not be told to quit: {error}");
    }
}

#[cfg(not(windows))]
fn quiet_title_watchdog(_: usize, _: usize) {}

#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("LEILA_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

#[cfg(windows)]
fn title_dll(host: &leila_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !leila_hle::registry().iter().any(|m| m.serves(dll))
}

#[cfg(windows)]
struct BuilderWatch<'a>(&'a dyn leila_loader::ImportResolver);

#[cfg(windows)]
impl leila_loader::ImportResolver for BuilderWatch<'_> {
    fn resolve(&self, dll: &str, symbol: &leila_pe::ImportSymbol) -> leila_loader::Resolution {
        use leila_loader::{Provenance, Resolution};
        let found = self.0.resolve(dll, symbol);
        if let Resolution::Found {
            address,
            provenance: Provenance::Title,
        } = found
            && dll.eq_ignore_ascii_case("XboxBvhBuilder.dll")
            && let leila_pe::ImportSymbol::Name { name, .. } = symbol
            && let Some(wrapper) = leila_hle::dxr::hook(name, address)
        {
            return Resolution::Found {
                address: wrapper,
                provenance: Provenance::Title,
            };
        }
        found
    }
}

#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

#[cfg(windows)]
struct LateDlls {
    host: leila_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: leila_loader::UnimplementedPolicy,
    mapped: std::sync::Mutex<Vec<(String, leila_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, leila_loader::BindReport),
    ) -> Result<Option<usize>> {
        self.load_with(
            file,
            |wanted| leila_loader::load_title_dll(file, &self.title_dir, &self.cache_dir, wanted),
            |name, dll, resolver| {
                println!(
                    "title dll      {name} at {:#x} (loaded by the title)",
                    dll.base()
                );
                show(name, dll.bind_imports(resolver, self.policy)?);
                Ok(())
            },
            |_, dll| {
                unsafe { dll.attach() }
            },
        )
    }

    fn load_with(
        &self,
        file: &str,
        map: impl FnOnce(&dyn Fn(&str) -> bool) -> Result<Vec<(String, leila_loader::LoadedImage)>>,
        mut bind: impl FnMut(
            &str,
            &leila_loader::LoadedImage,
            &dyn leila_loader::ImportResolver,
        ) -> Result<()>,
        mut attach: impl FnMut(&str, &leila_loader::LoadedImage) -> Result<()>,
    ) -> Result<Option<usize>> {
        use leila_hle::runtime::{forget_image, image_named, publish_images, stage_image_path};
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = map(&wanted)?;
                let hle = leila_hle::HleResolver::new(self.host.clone());
                let old = leila_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = leila_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                let resolver = leila_hle::modules::bink::SkipMovies { inner: &resolver };
                let bound = (|| -> Result<()> {
                    for (name, dll) in &new {
                        bind(name, dll, &resolver)?;
                    }
                    Ok(())
                })();
                if let Err(error) = bound {
                    for (_, dll) in new.into_iter().rev() {
                        unsafe { dll.unload() };
                    }
                    return Err(error);
                }
                for (name, dll) in &new {
                    stage_image_path(dll.base(), &self.title_dir.join(name));
                }
                mapped.extend(new.iter().cloned());
                new
            };
            if new.is_empty() {
                return Ok(None);
            }
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                attach(name, dll)
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            let Some((i, error)) = failed else {
                publish_images(&bases);
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                unsafe { done.detach() };
            }
            for (_, dll) in new.into_iter().rev() {
                forget_image(dll.base());
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

#[cfg(test)]
mod package_tests {
    use super::check_package_files;

    #[test]
    fn a_missing_required_file_stops_the_run_unless_skipped() {
        let build = &leila_game::KNOWN_BUILDS[0];
        assert!(!build.required_files.is_empty());
        let dir = std::env::temp_dir().join(format!("leila-package-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = check_package_files(build, &dir, true, None).unwrap_err().to_string();
        assert!(err.contains("ttdb_graphics.ttpf") && err.contains("LEILA_SKIP_FILE_CHECK=1"), "{err}");
        assert!(check_package_files(build, &dir, true, Some("1")).is_ok());
        assert!(check_package_files(build, &dir, false, None).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

fn series_s_larger_output_left_out(series_s: bool, output_1440p: bool, dlss_available: bool) -> bool {
    series_s && output_1440p && !dlss_available
}

#[cfg(test)]
mod larger_output_tests {
    use super::series_s_larger_output_left_out as left_out;

    #[test]
    fn series_s_larger_output_needs_dlss() {
        assert!(left_out(true, true, false), "Series S, 1440p, no DLSS: left out");
        assert!(!left_out(true, true, true), "Series S, 1440p, DLSS: applied");
        assert!(!left_out(false, true, false), "Series X, no DLSS: unchanged");
        assert!(!left_out(true, false, false), "Series S, no larger output asked: nothing to leave out");
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("leila-late-dll-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_unique_dll(dir: &Path, name: &str, tag: &[u8]) {
        let mut bytes = std::fs::read(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\version.dll"),
        )
        .unwrap();
        bytes.extend_from_slice(tag);
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    fn load_prepared(
        title_dir: &Path,
        cache_dir: &Path,
        name: &str,
    ) -> leila_loader::LoadedImage {
        let original = std::fs::read(title_dir.join(name)).unwrap();
        let prepared = leila_loader::prepare(&original).unwrap();
        leila_loader::load(&prepared, cache_dir).unwrap()
    }

    fn is_module_mapped(base: usize) -> bool {
        const FROM_ADDRESS: u32 = 0x4;
        const UNCHANGED_REFCOUNT: u32 = 0x2;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleExW(
                flags: u32,
                module_name: *const u16,
                module: *mut *mut c_void,
            ) -> i32;
        }
        let mut handle = std::ptr::null_mut();
        unsafe {
            GetModuleHandleExW(
                FROM_ADDRESS | UNCHANGED_REFCOUNT,
                base as *const u16,
                &mut handle,
            ) != 0
        }
    }

    fn wide_nul(text: &str) -> Vec<u16> {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn late_dlls(title_dir: &Path, cache_dir: &Path) -> Arc<super::LateDlls> {
        let mut host = leila_hle::HostPolicy::default();
        host.allow.push("msvcrt.dll".to_owned());
        Arc::new(super::LateDlls {
            host,
            title_dir: title_dir.to_owned(),
            cache_dir: cache_dir.to_owned(),
            policy: leila_loader::UnimplementedPolicy::ReturnZero,
            mapped: Mutex::new(Vec::new()),
            lock: super::LoaderLock::default(),
        })
    }

    fn cleanup_loaded(late: &super::LateDlls, bases: &[usize]) {
        let mut removed = Vec::new();
        {
            let mut mapped = late.mapped.lock().unwrap();
            let mut i = 0;
            while i < mapped.len() {
                if bases.contains(&mapped[i].1.base()) {
                    removed.push(mapped.remove(i).1);
                } else {
                    i += 1;
                }
            }
        }
        for dll in removed.into_iter().rev() {
            leila_hle::runtime::forget_image(dll.base());
            unsafe {
                dll.detach();
                dll.unload();
            }
        }
    }

    static MODULE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn late_dll_stays_hidden_from_other_threads_during_attach_and_rolls_back_on_failure() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use leila_hle::modules::kernel::{GetModuleFileNameW, GetModuleHandleW};
        use leila_hle::runtime::{image_named, image_path};

        let title = TempDir::new("fail-title");
        let cache = TempDir::new("fail-cache");
        let dep_name = "late_fail_dep.dll";
        let top_name = "late_fail_top.dll";
        write_unique_dll(title.path(), dep_name, b"late-fail-dep-1");
        write_unique_dll(title.path(), top_name, b"late-fail-top-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let bases = Arc::new(Mutex::new((0usize, 0usize)));

        let observer_entered = entered.clone();
        let observer_checked = checked.clone();
        let observer_bases = bases.clone();
        let observer = std::thread::spawn(move || {
            observer_entered.wait();
            let (dep_base, top_base) = *observer_bases.lock().unwrap();
            let seen = (
                image_named(dep_name),
                image_named(top_name),
                GetModuleHandleW(wide_nul(dep_name).as_ptr()) as usize,
                GetModuleHandleW(wide_nul(top_name).as_ptr()) as usize,
                image_path(dep_base),
                image_path(top_base),
            );
            observer_checked.wait();
            seen
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let outcome = late.load_with(
            top_name,
            |_| {
                let dep = load_prepared(&title_dir, &cache_dir, dep_name);
                let top = load_prepared(&title_dir, &cache_dir, top_name);
                *bases.lock().unwrap() = (dep.base(), top.base());
                Ok(vec![(dep_name.to_owned(), dep), (top_name.to_owned(), top)])
            },
            |_, dll, resolver| {
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |name, dll| {
                unsafe { dll.attach() }?;
                if name == top_name {
                    let (dep_base, top_base) = *bases.lock().unwrap();
                    assert_eq!(image_named(dep_name), Some(dep_base));
                    assert_eq!(image_named(top_name), Some(top_base));
                    let mut buf = [0u16; 512];
                    let len = GetModuleFileNameW(
                        dll.base() as *mut c_void,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                    ) as usize;
                    let reported = String::from_utf16_lossy(&buf[..len]);
                    assert!(
                        reported.to_ascii_lowercase().ends_with(top_name),
                        "loading thread should see title path during DllMain, got {reported}"
                    );
                    entered.wait();
                    checked.wait();
                    anyhow::bail!("DllMain returned FALSE");
                }
                Ok(())
            },
        );

        let (other_dep, other_top, other_dep_h, other_top_h, other_dep_path, other_top_path) =
            observer.join().unwrap();
        assert!(outcome.is_err(), "failed attach must propagate error");

        assert_eq!(
            other_dep, None,
            "other thread observed dep before attach finished"
        );
        assert_eq!(
            other_top, None,
            "other thread observed top before attach finished"
        );
        assert_eq!(other_dep_h, 0, "GetModuleHandleW exposed unattached dep");
        assert_eq!(other_top_h, 0, "GetModuleHandleW exposed unattached top");
        assert_eq!(
            other_dep_path, None,
            "image_path exposed unattached dep to other thread"
        );
        assert_eq!(
            other_top_path, None,
            "image_path exposed unattached top to other thread"
        );

        let (dep_base, top_base) = *bases.lock().unwrap();
        assert_eq!(image_named(dep_name), None);
        assert_eq!(image_named(top_name), None);
        assert_eq!(image_path(dep_base), None);
        assert_eq!(image_path(top_base), None);
        assert!(late.mapped.lock().unwrap().is_empty());
        assert_eq!(leila_loader::disable_thread_calls(dep_base), None);
        assert_eq!(leila_loader::disable_thread_calls(top_base), None);
        assert!(
            !is_module_mapped(dep_base),
            "dep must be unmapped after rollback"
        );
        assert!(
            !is_module_mapped(top_base),
            "top must be unmapped after rollback"
        );
    }

    #[test]
    fn late_dll_publishes_to_other_threads_only_after_attach_succeeds() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use leila_hle::modules::kernel::GetModuleHandleW;
        use leila_hle::runtime::image_named;

        let title = TempDir::new("ok-title");
        let cache = TempDir::new("ok-cache");
        let dll_name = "late_ok_pub.dll";
        write_unique_dll(title.path(), dll_name, b"late-ok-pub-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let published = Arc::new(Barrier::new(2));

        let o_entered = entered.clone();
        let o_checked = checked.clone();
        let o_published = published.clone();
        let o_late = late.clone();
        let observer = std::thread::spawn(move || {
            o_entered.wait();
            let during_named = image_named(dll_name);
            let during_handle = GetModuleHandleW(wide_nul(dll_name).as_ptr()) as usize;
            o_checked.wait();
            o_published.wait();
            let after_named = image_named(dll_name);
            let after_handle = GetModuleHandleW(wide_nul(dll_name).as_ptr()) as usize;
            let after_load = o_late.load(dll_name, |_, _| {}).unwrap();
            (
                during_named,
                during_handle,
                after_named,
                after_handle,
                after_load,
            )
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let loaded_base = late
            .load_with(
                dll_name,
                |wanted| leila_loader::load_title_dll(dll_name, &title_dir, &cache_dir, wanted),
                |_, dll, resolver| {
                    dll.bind_imports(resolver, late.policy)?;
                    Ok(())
                },
                |_, dll| {
                    unsafe { dll.attach() }?;
                    entered.wait();
                    checked.wait();
                    Ok(())
                },
            )
            .unwrap()
            .expect("title DLL loaded");
        published.wait();

        let (during_named, during_handle, after_named, after_handle, after_load) =
            observer.join().unwrap();
        let mapped_count = late.mapped.lock().unwrap().len();
        cleanup_loaded(&late, &[loaded_base]);

        assert_eq!(
            during_named, None,
            "other thread saw DLL before attach finished"
        );
        assert_eq!(
            during_handle, 0,
            "GetModuleHandleW saw DLL before attach finished"
        );
        assert_eq!(after_named, Some(loaded_base));
        assert_eq!(after_handle, loaded_base);
        assert_eq!(after_load, Some(loaded_base));
        assert_eq!(
            mapped_count, 1,
            "re-loading published DLL must not map a duplicate"
        );
        assert!(late.mapped.lock().unwrap().is_empty());
        assert!(!is_module_mapped(loaded_base));
    }

    #[test]
    fn late_dll_bind_failure_unloads_all_mapped_dlls_and_leaves_no_stale_paths() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use leila_hle::runtime::{image_named, image_path};

        let title = TempDir::new("bind-title");
        let cache = TempDir::new("bind-cache");
        let dep_name = "late_bind_dep.dll";
        let top_name = "late_bind_top.dll";
        write_unique_dll(title.path(), dep_name, b"late-bind-dep-1");
        write_unique_dll(title.path(), top_name, b"late-bind-top-1");
        let late = late_dlls(title.path(), cache.path());

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let mut bases = (0usize, 0usize);
        let outcome = late.load_with(
            top_name,
            |_| {
                let dep = load_prepared(&title_dir, &cache_dir, dep_name);
                let top = load_prepared(&title_dir, &cache_dir, top_name);
                bases = (dep.base(), top.base());
                Ok(vec![(dep_name.to_owned(), dep), (top_name.to_owned(), top)])
            },
            |name, dll, resolver| {
                if name == top_name {
                    anyhow::bail!("simulated bind failure on {name}");
                }
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |_, _| panic!("attach must never run after bind failure"),
        );

        assert!(outcome.is_err(), "bind failure must return Err");
        let (dep_base, top_base) = bases;
        assert_eq!(
            image_named(dep_name),
            None,
            "dep path leaked into IMAGE_PATHS after bind failure"
        );
        assert_eq!(image_named(top_name), None);
        assert_eq!(image_path(dep_base), None);
        assert_eq!(image_path(top_base), None);
        assert!(late.mapped.lock().unwrap().is_empty());
        assert_eq!(
            leila_loader::disable_thread_calls(dep_base),
            None,
            "dep stayed in threads::IMAGES"
        );
        assert_eq!(
            leila_loader::disable_thread_calls(top_base),
            None,
            "top stayed in threads::IMAGES"
        );
        assert!(
            !is_module_mapped(dep_base),
            "dep remained mapped after bind failure"
        );
        assert!(
            !is_module_mapped(top_base),
            "top remained mapped after bind failure"
        );
    }

    #[test]
    fn late_dll_reentrant_load_keeps_outer_hidden_and_inner_published_independently() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use leila_hle::runtime::image_named;

        let title = TempDir::new("reent-title");
        let cache = TempDir::new("reent-cache");
        let outer_name = "late_reent_outer.dll";
        let inner_name = "late_reent_inner.dll";
        write_unique_dll(title.path(), outer_name, b"late-reent-outer-1");
        write_unique_dll(title.path(), inner_name, b"late-reent-inner-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));

        let o_entered = entered.clone();
        let o_checked = checked.clone();
        let observer = std::thread::spawn(move || {
            o_entered.wait();
            let during = (image_named(outer_name), image_named(inner_name));
            o_checked.wait();
            during
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let mut outer_base = 0usize;
        let mut inner_base = 0usize;
        let outcome = late.load_with(
            outer_name,
            |wanted| leila_loader::load_title_dll(outer_name, &title_dir, &cache_dir, wanted),
            |_, dll, resolver| {
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |_, dll| {
                unsafe { dll.attach() }?;
                outer_base = dll.base();
                assert_eq!(late.load(outer_name, |_, _| {}).unwrap(), Some(outer_base));
                inner_base = late
                    .load(inner_name, |_, _| {})
                    .unwrap()
                    .expect("inner loaded");
                assert_ne!(inner_base, outer_base);
                entered.wait();
                checked.wait();
                anyhow::bail!("outer DllMain returned FALSE");
            },
        );

        let (other_outer, other_inner) = observer.join().unwrap();
        assert!(outcome.is_err());

        let inner_still_visible = image_named(inner_name);
        let outer_after = image_named(outer_name);
        let mapped_bases: Vec<usize> = late
            .mapped
            .lock()
            .unwrap()
            .iter()
            .map(|(_, d)| d.base())
            .collect();
        let outer_still_mapped = is_module_mapped(outer_base);
        let inner_still_mapped = is_module_mapped(inner_base);
        cleanup_loaded(&late, &[inner_base]);

        assert_eq!(
            other_outer, None,
            "other thread saw outer while outer DllMain ran"
        );
        assert_eq!(
            other_inner,
            Some(inner_base),
            "completed inner DLL should be published"
        );
        assert_eq!(outer_after, None, "failed outer DLL must be forgotten");
        assert_eq!(
            inner_still_visible,
            Some(inner_base),
            "inner DLL must stay published after outer rollback"
        );
        assert_eq!(mapped_bases, [inner_base]);
        assert!(
            !outer_still_mapped,
            "outer DLL must be unmapped after rollback"
        );
        assert!(inner_still_mapped, "inner DLL must remain mapped");
    }

    #[test]
    fn a_changed_executable_is_told_what_starts_without_the_patch() {
        let dir = std::env::temp_dir().join(format!("leila-changed-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("game_scarlett_master.exe");
        std::fs::write(&exe, b"not the retail build").unwrap();
        let told = super::changed_copy(&exe);
        assert!(told.contains(&exe.display().to_string()) && told.contains("restore it"), "{told}");
        assert!(told.contains("LEILA_MENU_RES=4k") && told.contains("SERIES S"), "{told}");
        assert!(!told.contains("DLSS off") && !told.contains("1080p class"), "{told}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[test]
    fn the_titles_own_upscaler_gets_only_sizes_it_takes() {
        use super::upscaler_mode;
        use leila_hle::streamline::Mode;
        let all = [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance];
        for mode in all {
            for (dlss, series_s) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(upscaler_mode(false, dlss, series_s, mode), (None, None));
            }
            assert_eq!(upscaler_mode(true, true, false, mode), (Some(mode), None));
            assert_eq!(upscaler_mode(true, true, true, mode), (Some(mode), None));
            let (x, why) = upscaler_mode(true, false, false, mode);
            assert_eq!(x, None);
            assert!(why.is_some_and(|w| w.contains("Series X")), "{why:?}");
            let (s, why) = upscaler_mode(true, false, true, mode);
            let s = s.expect("patched in on Series S");
            assert!(matches!(s, Mode::Dlaa | Mode::Quality), "{mode:?} -> {s:?}");
            assert!([[1920, 1080], [1280, 720]].contains(&s.render_size([1920, 1080])), "{s:?}");
            assert_eq!(why.is_some(), s != mode, "{mode:?}");
        }
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(all(test, windows))]
mod startup_archive_tests {
    #[test]
    fn the_startup_archive_is_checked_before_the_title_runs() {
        let build = leila_game::identify("B99F876B74D4A77F03AF5F878223B27BD647B5C35A79D5DECD9F716504239E93").unwrap();
        assert_eq!((build.label, build.startup_archive), ("Xbox Series master", "appdata0.rpf"));
        let dir = std::env::temp_dir().join(format!("leila-startup-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(super::check_startup_archive(&file("rpf9.rpf", b"9FPR\0\0\0\0")).is_ok());
        let cases = [
            (file("rpf7.rpf", b"RPF7\0\0\0\0"), "is not an RPF9 archive"),
            (file("short.rpf", b"9F"), "cannot read the startup archive"),
            (dir.join("missing.rpf"), "cannot read the startup archive"),
        ];
        for (path, says) in cases {
            let error = format!("{:#}", super::check_startup_archive(&path).unwrap_err());
            assert!(error.contains(says) && error.contains(&path.display().to_string()), "{error}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_archives_of_the_package_are_named() {
        let dir = std::env::temp_dir().join(format!("leila-archives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["pack/story000_restofworld", "pack/story000/data", "backup"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let file = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).unwrap();
        file("appdata0.rpf", b"9FPR\0\0\0\0");
        file("levels.RPF", b"9FPR\0\0\0\0");
        file("audio.rpf", &[0; 64]);
        file("pack/story000/data/maps.rpf", b"9FPR\0\0\0\0");
        file("pack/story000_restofworld/story000_restofworld.rpf", &[0; 64]);
        file("pack/story000/data/short.rpf", b"9F");
        file("pack/story000/data/maps.ttpf", &[0; 64]);
        file("backup/appdata0.rpf", &[0; 64]);
        file("notes.txt", b"not an archive");
        let damaged: Vec<String> = super::damaged_archives(&dir)
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            damaged,
            ["audio.rpf", "pack/story000/data/short.rpf", "pack/story000_restofworld/story000_restofworld.rpf"]
        );
        let error = format!("{:#}", super::check_archives(&dir, &[]).unwrap_err());
        assert!(error.starts_with("3 of the game's archives") && error.contains("audio.rpf"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
        let whole = std::env::temp_dir().join(format!("leila-archives-whole-{}", std::process::id()));
        std::fs::create_dir_all(whole.join("pack/a")).unwrap();
        std::fs::write(whole.join("common.rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(whole.join("pack/a/b.rpf"), b"9FPR\0\0\0\0").unwrap();
        assert!(super::check_archives(&whole, &["common.rpf"]).is_ok());
        let _ = std::fs::remove_dir_all(&whole);
    }

    #[test]
    fn missing_archives_are_named_with_their_look_alikes() {
        let build = leila_game::identify("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93").unwrap();
        assert_eq!(build.archives.len(), 12);
        assert!(build.archives.contains(&build.startup_archive));
        let dir = std::env::temp_dir().join(format!("leila-archives-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in build.archives.iter().filter(|n| !["appdata0.rpf", "levels.rpf", "data.rpf"].contains(n)) {
            std::fs::write(dir.join(name), b"9FPR\0\0\0\0").unwrap();
        }
        std::fs::write(dir.join("appdata0 (1).rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(dir.join("levels(2).rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let missing = super::missing_archives(&dir, build.archives);
        assert_eq!(
            missing,
            [
                ("appdata0.rpf".to_owned(), vec!["appdata0 (1).rpf".to_owned()]),
                ("data.rpf".to_owned(), vec![]),
                ("levels.rpf".to_owned(), vec!["levels(2).rpf".to_owned()]),
            ]
        );
        let error = format!("{:#}", super::check_archives(&dir, build.archives).unwrap_err());
        assert!(error.starts_with("3 of the game's archives are not beside"), "{error}");
        assert!(error.contains("appdata0.rpf (there is appdata0 (1).rpf: rename it"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}

#[cfg(windows)]
fn hex_str(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(windows)]
fn apply_title_patches(
    prepared: &mut leila_loader::PreparedImage,
    build: Option<&leila_game::KnownBuild>,
    own_upscaler: bool,
) -> Result<()> {
    let mut patches = Vec::new();
    let mut names = Vec::new();
    if !own_upscaler && build.is_some_and(|b| !b.patches.is_empty()) {
        println!("title patch    none: the title's FidelityFX path is asked for, its choice of upscaler is left to it");
    } else if std::env::var("LEILA_TITLE_PATCHES").as_deref() != Ok("0") {
        for p in build.map_or(&[][..], |b| b.patches) {
            patches.push((p.rva, p.expect.to_vec(), p.write.to_vec()));
            names.push(p.name.to_owned());
        }
    }
    let spec = std::env::var("LEILA_TITLE_PATCH").unwrap_or_default();
    for one in spec.split(',').filter(|p| !p.trim().is_empty()) {
        let parts: Vec<&str> = one.split(':').collect();
        anyhow::ensure!(
            parts.len() == 3,
            "LEILA_TITLE_PATCH entry is not <rva>:<old>:<new>: {one}"
        );
        let rva = u32::from_str_radix(parts[0].trim().trim_start_matches("0x"), 16)?;
        patches.push((rva, from_hex(parts[1])?, from_hex(parts[2])?));
        names.push("LEILA_TITLE_PATCH".to_owned());
    }
    let skip = std::env::var("LEILA_SKIP_TO_IIS").unwrap_or_default();
    for p in leila_loader::scenes::patches(skip.trim()) {
        patches.push(p);
        names.push("LEILA_SKIP_TO_IIS".to_owned());
    }
    if patches.is_empty() {
        return Ok(());
    }
    prepared.patch(&patches)?;
    for ((rva, old, new), name) in patches.iter().zip(names) {
        println!(
            "title patch    +{rva:#x} {name}: {} -> {}",
            hex_str(old),
            hex_str(new)
        );
    }
    Ok(())
}

#[cfg(windows)]
fn from_hex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    anyhow::ensure!(s.len().is_multiple_of(2), "odd hex length: {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(anyhow::Error::from))
        .collect()
}

#[cfg(windows)]
fn leila_ask(ask: leila_hle::LeilaAsk) {
    use leila_hle::LeilaAsk as A;
    use leila_loader::leila_actions::{Action, ask as queue};
    queue(match ask {
        A::Heal => Action::Heal,
        A::ClearWanted => Action::ClearWanted,
        A::SetWanted(level) => Action::SetWanted(level),
        A::NeverWanted(on) => Action::NeverWanted(on),
        A::Vehicle(n) => Action::Vehicle(n),
        A::SetTime(hour, minute) => Action::SetTime(hour, minute),
        A::ClockPaused(on) => Action::ClockPaused(on),
        A::Weather(i) => Action::Weather(i),
        A::WeatherFreeze => Action::WeatherFreeze,
        A::WeatherFree => Action::WeatherFree,
        A::SavePosition => Action::SavePosition,
        A::TeleportSaved => Action::TeleportSaved,
        A::TeleportForward(m) => Action::TeleportForward(m),
    });
}

#[cfg(windows)]
fn leila_status() -> leila_hle::LeilaStatus {
    let i = leila_loader::leila_actions::info();
    leila_hle::LeilaStatus { position: i.position, clock: i.clock, weather: i.weather, wanted: i.wanted }
}
