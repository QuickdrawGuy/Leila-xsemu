use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use leila_hle::{HleResolver, HostPolicy};
    use leila_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    crate::play::default_allow_no_rt();

    leila_hle::modules::lifecycle::wait_for_previous();
    let cfg = leila_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = leila_loader::prepare(&original)?;
    let original_hash = prepared.original_hash.clone();
    let hash = prepared.original_hash.to_hex();
    let build = leila_game::identify(&hash);
    match build {
        Some(build) => leila_core::say!("build          {} ({hash})", build.label),
        None => leila_core::say!("build          unknown ({hash})"),
    }

    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = leila_hle::runtime::Title::from_manifest(&manifest);
    let settings = cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini");
    let keep = leila_hle::settings::layer_value(&settings, "keep_graphics_pipelines");
    let keep_env = std::env::var_os("LEILA_KEEP_GRAPHICS_PIPELINES");
    leila_hle::modules::d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_env.as_deref(),
        keep.as_deref(),
    ));
    let images = cfg.cache_subdir("images")?;
    leila_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?, pipelines_dir(&cfg, &settings)?);
    leila_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    leila_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    let image = Arc::new(leila_loader::load(&prepared, &images)?);
    if let Some(heartbeat) = leila_loader::watchdog_heartbeat(image.base(), &original_hash) {
        leila_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }

    drop(prepared);
    leila_hle::runtime::set_main_image(image.base());
    leila_hle::runtime::set_image_path(image.base(), exe);
    leila_hle::modules::kernel::set_title_args(exe, title_args);
    leila_core::say!(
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
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    leila_core::say!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    leila_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    leila_hle::modules::files::mount_at('T', &temp);
    leila_hle::runtime::set_title(leila_hle::runtime::Title { storage, ..title });
    let chosen = leila_hle::settings::chosen_console(&leila_hle::runtime::title().settings_file());
    leila_hle::settings::console_from_command_line(console.is_some());
    let console = console.unwrap_or(if chosen == Some(true) { Console::SeriesS } else { Console::SeriesX });
    leila_hle::console::set(match console {
        Console::SeriesX => leila_hle::console::Console::SeriesX,
        Console::SeriesS => leila_hle::console::Console::SeriesS,
    });
    leila_core::say!("console        {}", leila_hle::console::current().name());
    leila_loader::dump_stacks_on_schedule();
    leila_loader::profile_on_schedule();
    leila_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = leila_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        leila_core::say!("title dll      {name} at {:#x}", dll.base());
        leila_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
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
    let show = |name: &str, report: BindReport| {
        leila_core::say!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            leila_core::say!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        leila_core::say!("not executing (pass --execute to start the title)");
        return Ok(());
    }

    {
        let asked = prompts_asked(std::env::var_os("LEILA_PROMPTS").as_deref());
        let follow_switch = leila_core::switch::on("LEILA_PROMPTS_FOLLOW");
        if prompts_follow(
            asked,
            follow_switch && leila_hle::modules::gameinput::mouse::mnk_enabled(),
            follow_switch,
        ) {
            let ps = leila_hle::modules::gameinput::playstation_pad_present();
            leila_game::prompts::use_bound_keys(
                leila_hle::modules::gameinput::mouse::bound_keys(),
            );
            leila_core::pad::note_input(true);
            if let Some(b) = build {
                let pad = ps.then_some(leila_game::prompts::Style::PlayStation);
                let label = if ps { "key caps or PlayStation symbols" } else { "key caps or the Xbox pictures" };
                match unsafe { leila_game::prompts::hook::install_auto(&image, b.key_prompts, pad) } {
                    Ok(()) => leila_core::say!("prompts        {label}, by the input used last: hook placed"),
                    Err(refused) => leila_core::say!("prompts        {label}: {refused}"),
                }
            }
        } else {
            let style = match asked {
                PromptsAsked::Auto => auto_prompt_style(),
                PromptsAsked::Xbox => None,
                PromptsAsked::Forced(style) => Some(style),
            };
            if let Some(style) = style {
                let label = match style {
                    leila_game::prompts::Style::PlayStation => "PlayStation symbols",
                    leila_game::prompts::Style::KeyCaps => "Keyboard key caps",
                };

                if style == leila_game::prompts::Style::KeyCaps
                    && leila_hle::modules::gameinput::mouse::mnk_enabled()
                {
                    leila_game::prompts::use_bound_keys(
                        leila_hle::modules::gameinput::mouse::bound_keys(),
                    );
                }

                if let Some(b) = build {
                    match unsafe { leila_game::prompts::hook::install(&image, b.key_prompts, style) } {
                        Ok(()) => leila_core::say!("prompts        {label}: hook placed"),
                        Err(refused) => leila_core::say!("prompts        {label}: {refused}"),
                    }
                }
            }
        }
        leila_hle::modules::gameinput::install_dualsense_triggers();
    }
    if build.is_some_and(|build| build.blake3 == leila_game::KNOWN_BUILDS[0].blake3) {
        let events = unsafe { leila_hle::scriptevents::install(&image) };
        if let Err(why) = install_pause_after_dispatcher(events, || {
            unsafe { leila_hle::settings::pause::install(&image) }
        }) {
            tracing::warn!(why, "pause menu: installation skipped");
        }
    }
    leila_hle::modules::xmem::reserve_low4g_cushion();
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            leila_hle::modules::gameinput::shutdown();
        }
    }
    let _pad_release = PadReleaseGuard;
    leila_hle::modules::placement::start();
    if let Some((width, height)) = leila_gpu::hdr::primary_output_size() {
        leila_hle::settings::set_screen_size(width, height);
    }
    leila_hle::settings::load(leila_hle::runtime::title().settings_file());
    if let Some(res) = leila_hle::settings::requested_resolution() {
        let series_s = matches!(console, Console::SeriesS);
        if uses_native_ultrawide(res) {
            let legacy = if leila_hle::modules::d3d12x::virtual_hud() {
                anyhow::ensure!(!series_s, "experimental virtual HUD requires Series X");
                let size = leila_hle::modules::d3d12x::selected_virtual_size(res)
                    .context("HUD dimensions exceed supported texture limits")?;
                crate::hud_virtual::install(image.base(), &hash, &original, res)?;
                size
            } else {
                (3840, 2160)
            };
            unsafe { crate::hooks::ultrawide_output(&hash, image.base(), series_s, res, legacy)? };
            let _ = leila_core::NATIVE_OUTPUT.set(res);
            leila_core::say!("resolution     native SDR display mode {}x{}", res.0, res.1);
        } else {
            crate::hooks::ui_pool_for_resolution(&hash, image.base(), series_s, res);
        }
    } else if matches!(console, Console::SeriesS) {
        leila_hle::modules::d3d12x::set_default_present_cap(1920, 1080);
    }
    drop(original);
    leila_loader::report_crashes();
    leila_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    leila_hle::modules::kernel::report_host_aborts();
    leila_hle::runtime::use_console_timers();
    leila_hle::modules::d3d12x::stacks_at_stall(leila_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    #[cfg(windows)]
    leila_menu(&image, exe);
    crate::discord::start();
    crate::hooks::constant_uploads(&hash, image.base());
    crate::hooks::tint_lookup_exit(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    crate::hooks::audio_mix_unlock(&hash, image.base());
    crate::hooks::spatial_audio_init(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::effects::install(&hash, image.base(), image.info().size_of_image as usize);
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hair::install(image.base(), image.info().size_of_image as usize);
    crate::record_room::install(&hash, image.base());
    crate::weather::install(&hash, image.base(), image.info().size_of_image as usize);
    crate::rain::install(&hash, image.base(), image.info().size_of_image as usize);
    crate::hooks::streamed_final(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image)?;
    if leila_hle::modules::d3d12x::virtual_hud()
        && let Some(mode) = leila_game::hooks::hooks(&hash).and_then(|hooks| hooks.upscaler_mode)
        && let Some(&output) = leila_core::NATIVE_OUTPUT.get()
        && crate::hooks::frame_reset_for_hud(image.base(), &mode)
    {
        crate::hud_virtual::configure_live(image.base(), image.base() + mode.reset_request, output);
    }
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::lod_scale(&hash, image.base());
    leila_hle::population::install(&hash, image.base());
    leila_hle::rr_raw::install(&hash, image.base());
    if build.is_some_and(|b| b.blake3 == leila_game::SERIES_MASTER_HASH) {
        leila_hle::rtultra::install(&hash, image.base());
    }
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::turn_limit(&hash, image.base());
    crate::hooks::gi_cycle(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    unsafe { leila_hle::mapmouse::install(image.base()) };
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::tex_jobs(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    unsafe { leila_hle::mousehook::install(image.base()) };
    unsafe { leila_hle::vehicle::install(&hash, image.base()) };
    unsafe { leila_hle::joinwake::install(&hash, image.base()) };
    unsafe { crate::rage_opt::install(image.base(), image.info()) };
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
    let _title_watchdog = quiet_title_watchdog(image.base(), &original_hash);
    let main =
        unsafe { image.clone().spawn_main(dlls, leila_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    leila_core::say!("title exited with {code}");
    Ok(())
}

fn uses_native_ultrawide(size: (u32, u32)) -> bool {
    matches!(size, (3440, 1440) | (3840, 1200) | (5120, 1440))
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_ultrawide_modes_are_explicit_startup_choices() {
        use leila_game::settings::{SETTINGS, When, size_of};

        let setting = SETTINGS.iter().find(|s| s.env == Some("LEILA_RESOLUTION")).unwrap();
        assert!(matches!(setting.when, When::Start(_)));
        for (label, size) in [
            ("3840x1200", (3840, 1200)),
            ("3440x1440", (3440, 1440)),
            ("5120x1440", (5120, 1440)),
        ] {
            let choice = setting.choices.iter().find(|c| c.text == label);
            assert_eq!(choice.map(|c| size_of(c.value)), Some(size), "{label}");
            assert!(super::uses_native_ultrawide(size), "{label}");
        }
        assert!(!super::uses_native_ultrawide((3840, 2160)));
        assert!(!super::uses_native_ultrawide((2560, 800)));
        assert!(setting.choices.iter().all(|c| c.text != "2560x800"));
    }
}

pub(crate) fn pipelines_dir(cfg: &leila_core::Config, settings: &Path) -> Result<std::path::PathBuf> {
    use leila_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let setting = leila_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let env = std::env::var_os("LEILA_PIPELINE_CACHE_DIR");
    if let Some((dir, from)) = pipelines_override(env.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "LEILA_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!("pipeline_cache_dir in {}", settings.display()),
        };
        match cache_dir_at(&dir) {
            Ok(dir) => {
                let fixed = from == PipelinesFrom::Env && pipelines_override(None, setting.as_deref()).is_some();
                leila_core::say!(
                    "pipelines      kept in {} (from {by}){}",
                    dir.display(),
                    if fixed { "; fixed by the environment: pipeline_cache_dir (LEILA_PIPELINE_CACHE_DIR)" } else { "" }
                );
                return Ok(dir);
            }
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e:#}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_subdir("pipelines")
}

fn keep_graphics_pipelines(env: Option<&std::ffi::OsStr>, setting: Option<&str>) -> bool {
    let Some(value) = env else {
        return setting == Some("on");
    };
    match value.to_str().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => {
            tracing::warn!(
                value = ?value,
                "LEILA_KEEP_GRAPHICS_PIPELINES: not 0 or 1, graphics pipelines are not kept resident"
            );
            false
        }
    }
}

fn install_pause_after_dispatcher(
    dispatcher: Result<(), &'static str>,
    install_pause: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    dispatcher.and_then(|()| install_pause())
}

#[cfg(test)]
#[test]
fn pause_hooks_are_not_installed_without_the_dispatcher() {
    assert_eq!(
        install_pause_after_dispatcher(Err("slot write failed"), || panic!("pause hooks ran")),
        Err("slot write failed"),
    );
    assert_eq!(install_pause_after_dispatcher(Ok(()), || Ok(())), Ok(()));
}

#[cfg(test)]
mod pipeline_residency_tests {
    use super::keep_graphics_pipelines;
    use std::ffi::OsStr;

    #[test]
    fn residency_is_opt_in_and_environment_overrides_the_settings_file() {
        assert!(!keep_graphics_pipelines(None, None));
        assert!(!keep_graphics_pipelines(None, Some("default")));
        assert!(!keep_graphics_pipelines(None, Some("off")));
        assert!(keep_graphics_pipelines(None, Some("on")));
        assert!(keep_graphics_pipelines(Some(OsStr::new("1")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("invalid")), Some("on")));
    }

    #[test]
    fn the_environment_value_is_read_trimmed() {
        assert!(keep_graphics_pipelines(Some(OsStr::new("1 ")), None));
        assert!(keep_graphics_pipelines(Some(OsStr::new(" 1\t")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0 ")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("11")), None));
    }
}

fn bvh_builder(image: &leila_loader::LoadedImage, hash: &str) -> Result<()> {
    use leila_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

fn dlss(hash: &str, image: &leila_loader::LoadedImage) -> Result<()> {
    use leila_hle::dlss;
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let mode = leila_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    if !dlss::wanted() {
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
        return Ok(());
    }
    let not_used = |why: &str| {
        leila_core::say!("dlss           not used: {why}");
        dlss::not_used(why);
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
    };
    let Some(mode) = mode else {
        leila_core::say!("dlss           not used: no hooks for this build (the upscaler's pick)");
        dlss::not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    let mut ready = false;
    let (amd, ditto) = (leila_hle::ffx::Library::Amd, leila_hle::ffx::Library::Ditto);
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", leila_hle::fsr::prepare(amd)),
        (dlss::DITTO, "DittoSR", leila_hle::fsr::prepare(ditto)),
        (dlss::XESS, "XeSS", leila_hle::xess::prepare()),
    ] {
        match prepared {
            Ok(line) => {
                leila_core::say!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                leila_core::say!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if let Some(line) = leila_hle::ray_regen::startup() {
        leila_core::say!("dlss           {line}");
    }
    if !ready {
        not_used("none of DLSS, FSR, DittoSR or XeSS is there");
        leila_core::say!("dlss           no frame generation in this run either: it goes by the layer's upscaler");
        if let Some(hint) = std::env::current_exe().ok().as_deref().and_then(Path::parent).and_then(runtimes_hint) {
            leila_core::say!("dlss           {hint}");
        }
        return Ok(());
    }
    if leila_gpu::dlss::rr_available() {
        leila_core::say!("dlss           Ray Reconstruction: {}", leila_gpu::rr::status());
    }
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (LEILA_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        leila_hle::settings::start_rt_quality();
        crate::reflection_filters::install(hash, image)?;
        crate::hooks::camera_source(hash, image.base());
        for line in leila_hle::dlssfg::prepare() {
            leila_core::say!("dlss           {line}");
        }
    }
    Ok(())
}

fn runtimes_hint(exe_dir: &Path) -> Option<&'static str> {
    (!exe_dir.join("fsr").is_dir() && !exe_dir.join("dlss").is_dir()).then_some(
        "neither an fsr nor a dlss folder is beside leila.exe: the FULL package carries both, the UPDATE package neither (it goes over a FULL install)",
    )
}

#[cfg(test)]
mod runtimes_hint_tests {
    #[test]
    fn the_hint_is_given_only_where_both_folders_are_missing() {
        let dir = std::env::temp_dir().join(format!("leila-runtimes-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(super::runtimes_hint(&dir).is_some());
        std::fs::create_dir_all(dir.join("fsr")).unwrap();
        assert!(super::runtimes_hint(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(feature = "diagnostics")]
fn diagnostics() {
    leila_loader::dump_stacks_on_schedule();
    leila_hle::modules::audio::timing_probe();
}

fn title_dll(host: &leila_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !leila_hle::registry().iter().any(|m| m.serves(dll))
}

struct LateDlls {
    host: leila_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: leila_loader::UnimplementedPolicy,
    mapped: std::sync::Mutex<Vec<(String, leila_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, leila_loader::BindReport),
    ) -> Result<Option<usize>> {
        use leila_hle::runtime::{forget_image, image_named, set_image_path};
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = leila_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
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
                for (name, dll) in &new {
                    leila_core::say!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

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
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod loader_lock_tests {
    use super::LoaderLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn hold_releases_the_lock_when_the_closure_panics() {
        let lock = Arc::new(LoaderLock::default());
        let panicked = {
            let lock = lock.clone();
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let result = std::thread::spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lock.hold(|| panic!("dll load failed"))))
            })
            .join()
            .expect("the worker thread itself must not panic");
            std::panic::set_hook(hook);
            result
        };
        assert!(panicked.is_err(), "the panic must propagate out of hold");

        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let lock = lock.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                lock.hold(|| {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
                let _ = tx.send(());
            })
        };
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "hold() deadlocked after a panicking load"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let _ = worker.join();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptsAsked {
    Auto,
    Xbox,
    Forced(leila_game::prompts::Style),
}

fn prompts_asked(value: Option<&std::ffi::OsStr>) -> PromptsAsked {
    use leila_game::prompts::Style;
    let words = [
        "auto",
        "playstation",
        "ps",
        "dualsense",
        "keys",
        "keycaps",
        "keyboard",
        "kb",
        "xbox",
    ];
    match leila_core::switch::word_in("LEILA_PROMPTS", value, &words) {
        Some("xbox") => PromptsAsked::Xbox,
        Some("playstation" | "ps" | "dualsense") => PromptsAsked::Forced(Style::PlayStation),
        Some("keys" | "keycaps" | "keyboard" | "kb") => PromptsAsked::Forced(Style::KeyCaps),
        _ => PromptsAsked::Auto,
    }
}

fn prompts_follow(asked: PromptsAsked, mnk: bool, switch: bool) -> bool {
    asked == PromptsAsked::Auto && mnk && switch
}

fn auto_prompt_style() -> Option<leila_game::prompts::Style> {
    use leila_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mode = gameinput::mouse::controls_mode();
    let style = pick_prompt_style(
        mode,
        gameinput::playstation_pad_present,
        gameinput::xinput_pad_present,
    );
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(leila_game::prompts::Style::KeyCaps) => "key caps",
            Some(leila_game::prompts::Style::PlayStation) => "PlayStation",
            None => "Xbox",
        },
        "prompts: LEILA_PROMPTS=auto picked the button style"
    );
    style
}

fn pick_prompt_style(
    mode: leila_hle::modules::gameinput::mouse::ControlsMode,
    playstation_pad: impl FnOnce() -> bool,
    xinput_pad: impl FnOnce() -> bool,
) -> Option<leila_game::prompts::Style> {
    use leila_game::prompts::Style;
    use leila_hle::modules::gameinput::mouse::ControlsMode;
    if mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_pad() {
        Some(Style::PlayStation)
    } else if mode == ControlsMode::Pad || xinput_pad() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::{PromptsAsked, pick_prompt_style, prompts_asked};
    use leila_game::prompts::Style;
    use leila_hle::modules::gameinput::mouse::ControlsMode;
    use std::ffi::OsStr;

    #[test]
    fn prompts_variable_maps_each_word_to_its_style() {
        let asked = |v: &str| prompts_asked(Some(OsStr::new(v)));
        assert_eq!(prompts_asked(None), PromptsAsked::Auto, "unset");
        assert_eq!(asked("auto"), PromptsAsked::Auto);
        assert_eq!(asked("xbox"), PromptsAsked::Xbox);
        for v in ["playstation", "ps", "dualsense", " PS "] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::PlayStation), "{v:?}");
        }
        for v in ["keys", "keycaps", "keyboard", "kb", "Keys\r"] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::KeyCaps), "{v:?}");
        }
    }

    #[test]
    fn prompts_variable_reads_empty_and_unknown_as_auto() {
        for v in ["", "key", "playstation5", "1"] {
            let asked = prompts_asked(Some(OsStr::new(v)));
            assert_eq!(asked, PromptsAsked::Auto, "{v:?}");
        }
    }

    #[test]
    fn mouse_and_keyboard_asked_for_shows_key_caps_even_with_pads() {
        assert_eq!(pick_prompt_style(ControlsMode::Mnk, || true, || true), Some(Style::KeyCaps));
    }

    #[test]
    fn playstation_pad_shows_playstation_symbols() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || true, || false), Some(Style::PlayStation));
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || true, || false), Some(Style::PlayStation));
    }

    #[test]
    fn xbox_pad_or_pad_mode_keeps_xbox_prompts() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || true), None);
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || false, || false), None);
    }

    #[test]
    fn no_controller_shows_key_caps() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || false), Some(Style::KeyCaps));
    }

    #[test]
    fn mnk_never_asks_about_pads() {
        let style = pick_prompt_style(
            ControlsMode::Mnk,
            || panic!("PlayStation check asked"),
            || panic!("XInput check asked"),
        );
        assert_eq!(style, Some(Style::KeyCaps));
    }

    #[test]
    fn prompts_follow_the_input_used_last_only_for_auto_mnk_with_the_switch_on() {
        use super::prompts_follow;
        assert!(prompts_follow(PromptsAsked::Auto, true, true));
        assert!(!prompts_follow(PromptsAsked::Auto, true, false), "switch off");
        assert!(!prompts_follow(PromptsAsked::Auto, false, true), "mouse and keyboard off");
        assert!(!prompts_follow(PromptsAsked::Xbox, true, true), "forced xbox");
        assert!(!prompts_follow(PromptsAsked::Forced(Style::KeyCaps), true, true), "forced keys");
    }
}

pub(crate) fn title_settings_path(exe: &Path) -> Option<std::path::PathBuf> {
    title_settings_in(&leila_core::Config::load().ok()?, exe)
}

fn title_settings_in(cfg: &leila_core::Config, exe: &Path) -> Option<std::path::PathBuf> {
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = leila_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id)).ok()?;
    Some(storage.with_file_name("settings.ini"))
}

pub fn menu_choices(exe: &Path, stream: Option<u64>, card: Option<u64>) -> (Option<u64>, Option<u64>) {
    let Some(settings) = title_settings_path(exe) else { return (stream, card) };
    let value = |key: &str| leila_hle::settings::menu_value(&settings, key);
    let vars: [(&str, &'static str, fn(&str) -> Option<&'static str>); 18] = [
        ("controls", "LEILA_CONTROLS", |v| match v {
            "mnk" => Some("mnk"),
            "pad" => Some("pad"),
            _ => None,
        }),
        ("prompts", "LEILA_PROMPTS", |v| match v {
            "xbox" => Some("xbox"),
            "playstation" => Some("playstation"),
            "keys" => Some("keys"),
            _ => None,
        }),
        ("ds_triggers", "LEILA_DS_TRIGGERS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("ds_trigger_strength", "LEILA_DS_TRIGGER_STRENGTH", |v| match v {
            "medium" => Some("medium"),
            "weak" => Some("weak"),
            "off" => Some("off"),
            _ => None,
        }),
        ("ds_lightbar", "LEILA_DS_LIGHTBAR", |v| match v {
            "off" => Some("off"),
            "blue" => Some("blue"),
            "red" => Some("red"),
            "amber" => Some("amber"),
            "magenta" => Some("magenta"),
            "white" => Some("white"),
            _ => None,
        }),
        ("ds_haptics", "LEILA_DS_HAPTICS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("haptics_gain", "LEILA_HAPTICS_GAIN_DB", |v| match v {
            "0" => Some("0"),
            "4" => Some("4"),
            "6" => Some("6"),
            "8" => Some("8"),
            "10" => Some("10"),
            "12" => Some("12"),
            "14" => Some("14"),
            _ => None,
        }),
        ("mfg_unlocker", "LEILA_MFG_UNLOCKER", |v| (v == "1").then_some("1")),
        ("fg_backend", "LEILA_FG_BACKEND", |v| (v == "streamline").then_some("streamline")),
        ("perf_overlay", "LEILA_PERF_OVERLAY", |v| match v {
            "mini" => Some("mini"),
            "1" | "medium" => Some("medium"),
            _ => None,
        }),
        ("advisor", "LEILA_NO_ADVISOR", |v| (v == "0").then_some("1")),
        ("stretch", "LEILA_STRETCH", |v| (v == "1").then_some("1")),
        ("display_mode", "LEILA_DISPLAY_MODE", |v| (v == "borderless").then_some("borderless")),
        ("panel_corner", "LEILA_PANEL_CORNER", |v| match v {
            "top-right" => Some("top-right"),
            "bottom-left" => Some("bottom-left"),
            "bottom-right" => Some("bottom-right"),
            _ => None,
        }),
        ("panel_opacity", "LEILA_PANEL_OPACITY", |v| match v {
            "0" => Some("0"),
            "25" => Some("25"),
            "75" => Some("75"),
            "100" => Some("100"),
            _ => None,
        }),
        ("panel_small_detail", "LEILA_PANEL_SMALL_DETAIL", |v| (v == "0").then_some("0")),
        ("panel_scale", "LEILA_PANEL_SCALE", |v| match v {
            "50" => Some("50"),
            "60" => Some("60"),
            "70" => Some("70"),
            "80" => Some("80"),
            "90" => Some("90"),
            "110" => Some("110"),
            "120" => Some("120"),
            "130" => Some("130"),
            "140" => Some("140"),
            "150" => Some("150"),
            _ => None,
        }),
        ("panel_color", "LEILA_PANEL_COLOR", |v| match v {
            "plum" => Some("plum"),
            "graphite" => Some("graphite"),
            "navy" => Some("navy"),
            "petrol" => Some("petrol"),
            "forest" => Some("forest"),
            "wine" => Some("wine"),
            "violet" => Some("violet"),
            "brown" => Some("brown"),
            "midnight" => Some("midnight"),
            _ => None,
        }),
    ];
    for (key, var, to) in vars {
        if leila_hle::settings::env_chooses(std::env::var_os(var).as_deref()) {
            continue;
        }
        if let Some(to) = value(key).as_deref().and_then(to) {
            unsafe { std::env::set_var(var, to) };
            leila_hle::settings::set_by_menu(var);
            leila_core::say!("settings       menu: {var}={to}");
        }
    }
    let budget = |key: &str| {
        let from_menu = value(key);
        let from_settings = leila_hle::settings::layer_value(&settings, key);
        budget_from(from_menu.as_deref(), from_settings.as_deref())
    };
    (stream.or_else(|| budget("stream_budget")), card.or_else(|| budget("card_budget")))
}

fn budget_from(menu: Option<&str>, settings: Option<&str>) -> Option<u64> {
    let parse = |v: &str| crate::parse_budget_mb(v.trim()).ok();
    menu.and_then(parse).or_else(|| settings.and_then(parse))
}

#[cfg(test)]
mod budget_tests {
    use super::budget_from;

    #[test]
    fn the_menus_budget_wins_and_the_settings_layer_key_is_the_fallback() {
        assert_eq!(budget_from(Some("4000"), Some("2000")), Some(4000));
        assert_eq!(budget_from(None, Some("3000")), Some(3000));
        assert_eq!(budget_from(Some("off"), Some("3000")), Some(3000));
        assert_eq!(budget_from(None, Some(" default ")), None);
        assert_eq!(budget_from(None, Some("0")), None);
        assert_eq!(budget_from(None, None), None);
        assert_eq!(budget_from(Some("3000"), None), Some(3000));
    }
}
struct QuietTitleWatchdog {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for QuietTitleWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) -> Option<QuietTitleWatchdog> {
    if !std::env::var("LEILA_TITLE_WATCHDOG").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let Some(flag) = leila_loader::watchdog_quit_flag(base, hash) else {
        eprintln!(
            "LEILA_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone"
        );
        return None;
    };
    eprintln!("LEILA_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = std::sync::Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("leila-watchdog-off".to_owned())
        .spawn(move || {
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::park_timeout(std::time::Duration::from_millis(500));
            }
        });
    match worker {
        Ok(worker) => Some(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        }),
        Err(error) => {
            eprintln!(
                "LEILA_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}"
            );
            None
        }
    }
}

#[cfg(test)]
mod quiet_title_watchdog_tests {
    use super::QuietTitleWatchdog;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn dropping_the_guard_stops_and_joins_its_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_finished = Arc::clone(&finished);
        let worker = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_finished.store(true, Ordering::Release);
        });

        drop(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        });
        assert!(finished.load(Ordering::Acquire));
    }
}

#[cfg(windows)]
fn leila_menu(image: &leila_loader::LoadedImage, exe: &Path) {
    use leila_hle::modmenu;
    if !leila_loader::leila_actions::wanted() {
        return;
    }
    match unsafe { leila_loader::leila_actions::start(image.base(), image.info()) } {
        Ok(said) => {
            leila_core::say!("leila menu     {said}; F4 opens it");
            modmenu::provide(modmenu::Actions { ask: leila_ask, last: leila_loader::leila_actions::last, status: leila_status });
            modmenu::install_font(image.base());
            modmenu::music::set_game_dir(exe.parent().unwrap_or(Path::new(".")), image.base());
            modmenu::start();
        }
        Err(why) => leila_core::say!("leila menu     off: {why}"),
    }
}

#[cfg(windows)]
fn leila_ask(ask: leila_hle::modmenu::Ask) {
    use leila_hle::modmenu::Ask as A;
    use leila_loader::leila_actions::{Action, Feature as F, ask as queue};
    queue(match ask {
        A::Heal => Action::Heal,
        A::SetWanted(level) => Action::SetWanted(level),
        A::NeverWanted(on) => Action::NeverWanted(on),
        A::SetTime(hour, minute) => Action::SetTime(hour, minute),
        A::ClockPaused(on) => Action::ClockPaused(on),
        A::Weather(i) => Action::Weather(i),
        A::WeatherFreeze => Action::WeatherFreeze,
        A::WeatherFree => Action::WeatherFree,
        A::ClearRed => Action::Feature(F::ClearRed),
        A::ClearAll => Action::Feature(F::ClearAll),
        A::CleanPlayer => Action::Feature(F::CleanPlayer),
        A::Keep(keep, on) => Action::Feature(leila_keep(keep, on)),
        A::FastRun(times) => Action::Feature(F::FastRun(times)),
        A::CarBoost(times) => Action::Feature(F::CarBoost(times)),
        A::GameSpeed(percent) => Action::Feature(F::GameSpeed(percent)),
        A::Gravity(level) => Action::Feature(F::Gravity(level)),
        A::Traffic(percent) => Action::Feature(F::Density(0, percent)),
        A::People(percent) => Action::Feature(F::Density(1, percent)),
        A::ClearArea(m) => Action::Feature(F::ClearArea(m)),
        A::PutOutFires(m) => Action::Feature(F::PutOutFires(m)),
        A::Teleport(to) => Action::Feature(F::Teleport(to)),
        A::TeleportForward(m) => Action::Feature(F::TeleportForward(m)),
        A::TeleportWaypoint => Action::Feature(F::TeleportWaypoint),
        A::TeleportUndo => Action::Feature(F::TeleportUndo),
        A::Spawn { hash, inside, unlocked } => Action::Feature(F::Spawn { hash, inside, unlocked }),
        A::Preload(hash) => Action::Feature(F::Preload(hash)),
        A::RepairVehicle => Action::Feature(F::RepairVehicle),
        A::FlipVehicle => Action::Feature(F::FlipVehicle),
        A::Refuel => Action::Feature(F::Refuel),
        A::WashCar => Action::Feature(F::WashCar),
        A::UnlockCar => Action::Feature(F::UnlockCar),
        A::RemoveTracker => Action::Feature(F::RemoveTracker),
        A::GiveWeapon(weapon, ammo) => Action::Feature(F::GiveWeapon(weapon, ammo)),
        A::RefillAmmo => Action::Feature(F::RefillAmmo),
        A::AddCash(dollars) => Action::Feature(F::AddCash(dollars)),
        A::MaxStats(who) => Action::Feature(F::MaxStats(who)),
    });
}

#[cfg(windows)]
fn leila_keep(keep: leila_hle::modmenu::Keep, on: bool) -> leila_loader::leila_actions::Feature {
    use leila_hle::modmenu::Keep as K;
    use leila_loader::leila_actions::{Feature as F, Switch as S};
    let switch = match keep {
        K::Invincible => return F::Invincible(on),
        K::CarIndestructible => return F::CarIndestructible(on),
        K::Stats => S::KeepStats,
        K::Stamina => S::Stamina,
        K::Focus => S::Focus,
        K::Ammo => S::Ammo,
        K::Fuel => S::Fuel,
        K::Tyres => S::Tyres,
        K::Nitro => S::Nitro,
        K::Breath => S::Breath,
        K::NoRagdoll => S::NoRagdoll,
        K::Invisible => S::Invisible,
        K::PeopleFlee => S::PeopleFlee,
    };
    F::Switch(switch, on)
}

#[cfg(windows)]
fn leila_status() -> leila_hle::modmenu::Status {
    leila_loader::leila_actions::watch();
    let i = leila_loader::leila_actions::info();
    leila_hle::modmenu::Status {
        position: i.position,
        clock: i.clock,
        weather: i.weather,
        wanted: i.wanted,
        red: i.red,
        cash: i.cash,
        waypoint: i.waypoint,
    }
}

#[cfg(test)]
mod title_settings_tests {
    use super::*;

    #[test]
    fn title_settings_follow_the_config_data_dir_and_the_title() {
        let root = std::env::temp_dir().join(format!("leila-title-settings-{}", std::process::id()));
        let cfg = leila_core::Config {
            game_dir: None,
            cache_dir: root.join("cache"),
            data_dir: root.join("data"),
        };
        let exe = root.join("game").join("game.exe");
        let path = title_settings_in(&cfg, &exe).expect("a settings path");
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("settings.ini"));
        assert_eq!(path.parent().and_then(Path::parent), Some(cfg.data_dir.as_path()));

        let other = cfg.data_dir.join("DEADBEEF");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("settings.ini"), "resolution = 1920x1080\n").unwrap();
        let mine = std::fs::read_to_string(&path).ok();
        assert!(!crate::advisor::resolution_chosen_in(|_| None, mine.as_deref()));

        std::fs::write(&path, "[picture]\nresolution = 2560x1440\n").unwrap();
        let mine = std::fs::read_to_string(&path).ok();
        assert!(crate::advisor::resolution_chosen_in(|_| None, mine.as_deref()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
