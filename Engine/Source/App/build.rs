use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

fn source_commit() {
    println!("cargo:rerun-if-env-changed=LEILA_COMMIT");
    println!("cargo:rerun-if-env-changed=LEILA_BUILD");
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
    };
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = std::env::var("LEILA_COMMIT").ok().filter(|c| !c.trim().is_empty()).or_else(|| {
        let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
        let dirty = Command::new("git").args(["diff", "--quiet", "HEAD"]).status().is_ok_and(|s| !s.success());
        Some(if dirty { format!("{commit}-dirty") } else { commit })
    });
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    let commit: String = commit.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')).collect();
    println!("cargo:rustc-env=LEILA_COMMIT_BUILT={commit}");
}

#[path = "build_support/shader_sources.rs"]
mod shader_sources;
#[path = "build_support/dxc_path.rs"]
mod dxc_path;
use shader_sources::source_files;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    source_commit();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winmm.dll");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    replacements();
}

const SETS: [(&str, &str); 2] =
    [("light-guards-off", "LEILA_LIGHT_GUARDS_OFF"), ("reflection-noise", "LEILA_REFLECTION_NOISE")];

const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn shader_inputs(dir: &Path, newest: &mut Option<SystemTime>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            shader_inputs(&path, newest);
            continue;
        }
        let Some(kind) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !matches!(kind, "hlsl" | "hlsli" | "h" | "views" | "interface") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        if matches!(kind, "hlsli" | "h") {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    let named = std::env::var_os("DXC").filter(|d| !d.is_empty());
    if let Some(named) = &named
        && !dxc_path::is_bare(named)
    {
        return named.into();
    }
    if cfg!(windows) && named.is_none() {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=PATHEXT");
    let name = named.unwrap_or_else(|| "dxc".into());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = cfg!(windows).then(|| std::env::var("PATHEXT").unwrap_or_default());
    dxc_path::on_path(&name, &path, pathext.as_deref(), Path::is_file).unwrap_or_else(|| name.into())
}

#[allow(clippy::too_many_arguments)]
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    heap_size: Option<u32>,
    opt_flag: &str,
    rt_counts: bool,
    no_rt: bool,
    sixteen_bit: bool,
    include: Option<&Path>,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    command.args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]);
    if to.parent().and_then(Path::file_name).is_some_and(|name| name == "gi-v1") {
        command.arg("-DLEILA_PROMOTE_GI=1");
    } else if to.parent().and_then(Path::file_name).is_some_and(|name| name == "gi-raw-v1") {
        command.args(["-DLEILA_PROMOTE_GI=1", "-DLEILA_GI_RAW=1"]);
    }
    if to.ancestors().skip(1).take(2).any(|dir| dir.file_name().is_some_and(|name| name == "gi-steady")) {
        command.arg("-DLEILA_GI_STEADY=1");
    }
    if to.ancestors().skip(1).take(2).filter_map(Path::file_name).any(|name| name == "sun-alpha") {
        command.arg("-DLEILA_SUN_ALPHA=1");
    }
    if to.ancestors().skip(1).take(2).filter_map(Path::file_name).any(|name| name == "local-average") {
        command.arg("-DLEILA_LOCAL_SHADOW_AVERAGE=1");
    }
    if to.ancestors().skip(1).take(2).filter_map(Path::file_name).any(|name| name == "lamp-tiles") {
        command.arg("-DLEILA_LAMP_SHADOW_TILES=1");
    }
    for (folder, define) in SETS {
        if to.ancestors().skip(1).take(3).filter_map(Path::file_name).any(|name| name == folder) {
            command.arg(format!("-D{define}=1"));
        }
    }
    if sixteen_bit {
        command.arg("-enable-16bit-types");
    }
    command.args([opt_flag, "-Qstrip_reflect", "-Qstrip_debug"]);
    if let Some(dir) = include {
        command.arg("-I").arg(dir);
    }
    if let Some(size) = heap_size {
        command.arg(format!("-DLEILA_VIEW_HEAP_SIZE={size}u"));
    }
    if rt_counts {
        command.arg("-DLARP_RT_COUNTS=1");
        command.arg("-DLEILA_RT_COUNTS=1");
    }
    if no_rt {
        command.args(["-DLEILA_NO_INLINE_RT=1", "-DRaytracingAccelerationStructure=ByteAddressBuffer"]);
    }
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

struct Job {
    from: PathBuf,
    to: PathBuf,
    profile: &'static str,
    heap_size: Option<u32>,
    opt_flag: &'static str,
    rt_counts: bool,
    no_rt: bool,
    sixteen_bit: bool,
    include: Option<PathBuf>,
}

fn parallel_jobs() -> usize {
    if let Ok(val) = std::env::var("LEILA_DXC_JOBS")
        && let Ok(n) = val.trim().parse::<usize>()
    {
        return n.clamp(1, 16);
    }
    std::thread::available_parallelism().map_or(2, |n| n.get().min(4))
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("..").join("Shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=LEILA_DXC_JOBS");
    let compiler = dxc();
    if compiler.is_file() {
        println!("cargo:rerun-if-changed={}", compiler.display());
    } else {
        println!(
            "cargo:warning=dxc ({}) is not a file found by DXC, the Windows Kits or PATH: the compiler is not \
             cache-tracked, so replacing it does not rebuild target/shader-replace; name its file in DXC",
            compiler.display()
        );
    }
    let mut files = source_files(&sources).unwrap_or_else(|e| {
        panic!(
            "{e}; include `shaders/replace` (also in sparse checkouts); refusing incomplete build"
        )
    });
    for path in &files {
        if path.is_dir() && path.file_name().and_then(|n| n.to_str()) != Some("rt-rebuild") {
            panic!(
                "{}: subdirectories under shaders/replace are not compiled; move its files up",
                path.display()
            );
        }
    }
    files.retain(|path| !path.is_dir());
    files.sort();
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    let mut include = None;
    shader_inputs(&shaders, &mut include);
    if compiler.is_file() {
        include = include.max(modified(&compiler));
    }
    let build_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs");
    include = include.max(modified(&build_script));
    let mut failed: Vec<String> = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        let from = modified(path);
        if kind != "hlsl" {
            let source = sources.join(format!("{name}.hlsl"));
            if !source.is_file() {
                failed.push(format!(
                    "{}: no source named {}",
                    path.display(),
                    source.display()
                ));
                continue;
            }
            let to = out.join(format!("{name}.{kind}"));
            if modified(&to) < from
                && let Err(e) = std::fs::copy(path, &to)
            {
                failed.push(format!("{}: {e}", to.display()));
            }
            continue;
        }
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut read_include = |p: &Path| std::fs::read_to_string(p).ok();
        let uses_layout =
            shader_sources::mentions(&source, &sources, "view_heap_layout.hlsli", &mut read_include);
        let uses_rt_counts = shader_sources::mentions(&source, &sources, "LARP_RT_COUNTS", &mut read_include);
        let needs_nvidia_od = name == "191ecaed66eea3b1.compute";
        let counted = out.join("rt-counts");
        let uses_sun_alpha = shader_sources::mentions(&source, &sources, "LEILA_SUN_ALPHA", &mut read_include);
        let no_rt = source.lines().any(|line| line.trim() == "#include \"trace_shadow_rays.hlsli\"");
        let steady_gi = source.contains("#ifdef LEILA_GI_STEADY");
        let steady = out.join("gi-steady");
        let local_average = source.contains("#ifdef LEILA_LOCAL_SHADOW_AVERAGE");
        let lamp_tiles = source.contains("#ifdef LEILA_LAMP_SHADOW_TILES");
        let mut variants: Vec<(PathBuf, Option<u32>, &str, bool, bool)> = [
            (out.clone(), uses_layout.then_some(1_000_000), "-O3", false, false),
        ]
        .into_iter()
        .chain(uses_layout.then(|| (out.join("heap-2097152"), Some(2_097_152), "-O3", false, false)))
        .chain(source.contains("#ifdef LEILA_PROMOTE_GI").then(|| (out.join("gi-v1"), None, "-O3", false, false)))
        .chain(source.contains("#ifdef LEILA_GI_RAW").then(|| (out.join("gi-raw-v1"), None, "-O3", false, false)))
        .chain(steady_gi.then(|| (steady.clone(), None, "-O3", false, false)))
        .chain(
            (steady_gi && source.contains("#ifdef LEILA_PROMOTE_GI"))
                .then(|| (steady.join("gi-v1"), None, "-O3", false, false)),
        )
        .chain(
            (steady_gi && source.contains("#ifdef LEILA_GI_RAW"))
                .then(|| (steady.join("gi-raw-v1"), None, "-O3", false, false)),
        )
        .chain(needs_nvidia_od.then(|| (out.join("nvidia-od"), uses_layout.then_some(1_000_000), "-Od", false, false)))
        .chain((needs_nvidia_od && uses_layout).then(|| {
            (out.join("nvidia-od").join("heap-2097152"), Some(2_097_152), "-Od", false, false)
        }))
        .chain(uses_sun_alpha.then(|| (out.join("sun-alpha"), uses_layout.then_some(1_000_000), "-O3", false, false)))
        .chain((uses_sun_alpha && uses_layout).then(|| {
            (out.join("sun-alpha").join("heap-2097152"), Some(2_097_152), "-O3", false, false)
        }))
        .chain(
            local_average
                .then(|| (out.join("local-average"), uses_layout.then_some(1_000_000), "-O3", false, false)),
        )
        .chain((local_average && uses_layout).then(|| {
            (out.join("local-average").join("heap-2097152"), Some(2_097_152), "-O3", false, false)
        }))
        .chain(lamp_tiles.then(|| (out.join("lamp-tiles"), uses_layout.then_some(1_000_000), "-O3", false, false)))
        .chain((lamp_tiles && uses_layout).then(|| {
            (out.join("lamp-tiles").join("heap-2097152"), Some(2_097_152), "-O3", false, false)
        }))
        .chain(no_rt.then(|| (out.join("no-rt"), uses_layout.then_some(1_000_000), "-O3", false, true)))
        .chain((no_rt && uses_layout).then(|| {
            (out.join("no-rt").join("heap-2097152"), Some(2_097_152), "-O3", false, true)
        }))
        .chain(uses_rt_counts.then(|| (counted.clone(), uses_layout.then_some(1_000_000), "-O3", true, false)))
        .chain((uses_rt_counts && uses_layout).then(|| (counted.join("heap-2097152"), Some(2_097_152), "-O3", true, false)))
        .collect();
        for (folder, define) in SETS {
            if source.contains(&format!("#ifdef {define}")) {
                let own: Vec<_> = variants
                    .iter()
                    .map(|(dir, heap, opt, counts, no_rt)| {
                        let under = dir.strip_prefix(&out).expect("every variant lies under the folder");
                        (out.join(folder).join(under), *heap, *opt, *counts, *no_rt)
                    })
                    .collect();
                variants.extend(own);
            }
        }
        for (dir, heap_size, opt_flag, rt_counts, no_rt) in variants {
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let to = dir.join(format!("{name}.dxil"));
            if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
                continue;
            }
            jobs.push(Job {
                from: path.clone(),
                to,
                profile,
                heap_size,
                opt_flag,
                rt_counts,
                no_rt,
                sixteen_bit: false,
                include: None,
            });
        }
    }
    let rebuild_sources = sources.join("rt-rebuild");
    if rebuild_sources.is_dir() {
        let mut rebuild_files = source_files(&rebuild_sources).unwrap_or_else(|e| panic!("{e}"));
        for path in &rebuild_files {
            if path.is_dir() {
                panic!("{}: subdirectories under shaders/replace/rt-rebuild are not compiled", path.display());
            }
        }
        rebuild_files.sort();
        let rebuild_out = out.join("rt-rebuild");
        for path in &rebuild_files {
            let (Some(name), Some(kind)) =
                (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
            else {
                continue;
            };
            if kind != "hlsl" {
                continue;
            }
            let Some(profile) = profile(name) else {
                failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.hlsl", path.display()));
                continue;
            };
            let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let from = modified(path);
            let mut read_include = |p: &Path| {
                let beside = p.is_file().then(|| std::fs::read_to_string(p).ok()).flatten();
                beside.or_else(|| {
                    p.file_name().and_then(|n| std::fs::read_to_string(sources.join(n)).ok())
                })
            };
            let uses_layout = shader_sources::mentions(
                &source,
                &rebuild_sources,
                "view_heap_layout.hlsli",
                &mut read_include,
            );
            let uses_rt_counts = shader_sources::mentions(&source, &rebuild_sources, "LEILA_RT_COUNTS", &mut read_include);
            let counted = rebuild_out.join("rt-counts");
            let include_dir = Some(sources.clone());
            let variants: Vec<(PathBuf, Option<u32>, &str, bool)> = [
                (rebuild_out.clone(), uses_layout.then_some(1_000_000), "-O3", false),
            ]
            .into_iter()
            .chain(uses_layout.then(|| (rebuild_out.join("heap-2097152"), Some(2_097_152), "-O3", false)))
            .chain(uses_rt_counts.then(|| (counted.clone(), uses_layout.then_some(1_000_000), "-O3", true)))
            .chain(
                (uses_rt_counts && uses_layout)
                    .then(|| (counted.join("heap-2097152"), Some(2_097_152), "-O3", true)),
            )
            .collect();
            for (dir, heap_size, opt_flag, rt_counts) in variants {
                std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
                let to = dir.join(format!("{name}.dxil"));
                if modified(&to).is_some_and(|made| Some(made) >= from && Some(made) >= include) {
                    continue;
                }
                jobs.push(Job {
                    from: path.clone(),
                    to,
                    profile,
                    heap_size,
                    opt_flag,
                    rt_counts,
                    no_rt: false,
                    sixteen_bit: true,
                    include: include_dir.clone(),
                });
            }
        }
    }
    if !jobs.is_empty() {
        jobs.sort_by_cached_key(|job| std::cmp::Reverse(std::fs::metadata(&job.from).map_or(0, |m| m.len())));
        let workers = parallel_jobs().min(jobs.len());
        let next = AtomicUsize::new(0);
        let compile_failed = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs.get(index) else {
                            break;
                        };
                        if let Err(e) = compile(
                            &compiler,
                            &job.from,
                            &job.to,
                            job.profile,
                            job.heap_size,
                            job.opt_flag,
                            job.rt_counts,
                            job.no_rt,
                            job.sixteen_bit,
                            job.include.as_deref(),
                        ) {
                            compile_failed.lock().unwrap().push((index, e));
                        }
                    }
                });
            }
        });
        let mut compile_failed = compile_failed.into_inner().unwrap();
        compile_failed.sort_by_key(|(index, _)| *index);
        failed.extend(compile_failed.into_iter().map(|(_, e)| e));
    }
    assert!(failed.is_empty(), "replacement shaders:\n{}", failed.join("\n"));
}
