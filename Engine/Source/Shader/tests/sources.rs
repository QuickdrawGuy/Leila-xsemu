use std::path::{Path, PathBuf};

fn data_entries(name: &str) -> bool {
    name.starts_with("emit/by_hash/") || name == "emit/sites/table.rs"
}

fn test_only(src: &Path, name: &str) -> bool {
    let path = Path::new(name);
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { return false };
    let dir = path.parent().unwrap_or(Path::new(""));
    let parents = if dir.as_os_str().is_empty() {
        vec![src.join("lib.rs")]
    } else {
        vec![src.join(dir).join("mod.rs"), src.join(dir.with_extension("rs"))]
    };
    let decl = format!("#[cfg(test)]\nmod {stem};");
    parents
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .any(|t| t.replace("\r\n", "\n").lines().map(str::trim).collect::<Vec<_>>().join("\n").contains(&decl))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

const SCOPED: &[&str] = &[
    "emit/alike.rs",
    "emit/bitcode/pairs.rs",
    "emit/counted.rs",
    "emit/cube_array.rs",
    "emit/focus.rs",
    "emit/intersect.rs",
    "emit/lower/branch_gradients.rs",
    "emit/lower/perm.rs",
    "emit/own_bits.rs",
    "emit/rayquery.rs",
    "emit/lower/promote/wide_views.rs",
    "emit/sites/plan.rs",
    "emit/tuned.rs",
    "emit/uniform_joins.rs",
    "emit/lower/rr_raw.rs",
    "emit/raw_sites.rs",
];
const AUX: &[&str] = &[
    "emit/bitcode/opt/licm/tests.rs",
    "emit/bitcode/opt/range/tests.rs",
    "emit/bitcode/opt/uniform/tests.rs",
    "emit/bitcode/opt/wide/tests.rs",
    "emit/buffer_tests.rs",
    "emit/host.rs",
    "emit/lean/drawing.rs",
    "emit/partial_wave_tests.rs",
    "emit/rect.rs",
    "emit/validator.rs",
    "identity.rs",
    "ir/tests.rs",
];

#[test]
fn sources_holds_every_source_but_the_data_entries_once() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    let core = leila_shader::sources();
    let scoped = leila_shader::scoped_sources();
    let aux = leila_shader::aux_sources();
    let mut code = 0;
    let mut missing = Vec::new();
    for path in &files {
        let name = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let in_core = core.contains(&name.as_str());
        let in_scoped = scoped.contains(&name.as_str());
        let in_aux = aux.contains(&name.as_str());
        if data_entries(&name) {
            assert!(
                !in_core && !in_scoped && !in_aux,
                "{name}: data entries are not the translator's sources"
            );
        } else {
            if test_only(&src, &name) {
                assert!(
                    !in_core && !in_scoped,
                    "{name}: only tests compile it; it is not the translator's source"
                );
            }
            code += 1;
            let count = usize::from(in_core) + usize::from(in_scoped) + usize::from(in_aux);
            assert!(
                count <= 1,
                "{name}: listed across multiple source buckets ({in_core}/{in_scoped}/{in_aux})"
            );
            if count == 0 {
                missing.push(name.clone());
            }
            if SCOPED.contains(&name.as_str()) {
                assert!(in_scoped, "{name}: expected in `scoped_sources`");
            } else if AUX.contains(&name.as_str()) {
                assert!(in_aux, "{name}: expected in `aux_sources`");
            } else {
                assert!(in_core, "{name}: expected in core `sources`");
            }
        }
    }
    assert!(
        missing.is_empty(),
        "sources not in `leila_shader::{{sources,scoped_sources,aux_sources}}`: {missing:?}"
    );
    assert_eq!(
        code,
        core.len() + scoped.len() + aux.len(),
        "`leila_shader` source lists hold an entry twice"
    );
}

#[test]
fn core_reaches_scoped_only_at_known_sites() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();

    let mut actual_refs: Vec<(String, String)> = Vec::new();
    for path in &files {
        let name = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if SCOPED.contains(&name.as_str())
            || AUX.contains(&name.as_str())
            || name.starts_with("emit/by_hash/")
            || name == "emit/sites/table.rs"
        {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains("own_bits::")
                || trimmed.contains("alike::")
                || trimmed.contains("rayquery::")
                || trimmed.contains("self.synthetic(")
                || trimmed.contains("counted::")
                || trimmed.contains(".bvh(")
                || trimmed.contains("self.indexed_read(")
                || trimmed.contains("self.perm_constant(")
                || trimmed.contains("self.perm_dynamic(")
                || trimmed.contains(".pair_lanes(")
                || trimmed.contains("dx_code(")
                || trimmed.contains("mod plan;")
                || trimmed.contains("plan::")
            {
                actual_refs.push((name.clone(), trimmed.to_owned()));
            }
        }
    }

    let expected_refs: Vec<(String, String)> = vec![
        ("emit/lower.rs", "alike: std::cell::OnceCell<Option<super::alike::Alike>>,"),
        ("emit/lower.rs", "fn alike(&self, x: &Parts) -> Option<&super::alike::Alike> {"),
        ("emit/lower.rs", ".get_or_init(|| super::alike::find(x.p, x.st, &x.res.waterfall.reads))"),
        ("emit/lower.rs", "alike: Option<&'a super::alike::Alike>,"),
        ("emit/lower.rs", "own_bits: super::own_bits::OwnBits,"),
        ("emit/lower.rs", "ray_queries: HashMap<u32, rayquery::OpenQuery>,"),
        ("emit/lower.rs", "return super::alike::find(p, st, &res.waterfall.reads)?.branches_around(p, st, needs);"),
        ("emit/lower.rs", "let mut alike: Option<&'a super::alike::Alike> = None;"),
        ("emit/lower.rs", "let own_bits: super::own_bits::OwnBits = match &exchange {"),
        ("emit/lower.rs", "super::own_bits::find(p, x.st)"),
        ("emit/lower.rs", "&& counted.get_or_insert_with(|| super::counted::Counted::new(p)).passes(b, back).is_none();"),
        ("emit/lower.rs", "self.s.pair_lanes(MEETING_MODE).map_err(|w| unsupported(0, w))?;"),
        ("emit/lower.rs", "self.spanned(inst, live, |l| l.bvh(inst, b, i)).map_err(|why| unsupported(offset, why))?;"),
        ("emit/lower.rs", "return self.synthetic(inst, b, i, s).map_err(|why| unsupported(offset, why));"),
        ("emit/lower.rs", ".bvh(inst, b, i)"),
        ("emit/lower.rs", "self.indexed_read(c, m0, regs)"),
        ("emit/lower.rs", "Ok(x) => self.perm_constant(a, b, x),"),
        ("emit/lower.rs", "Err(sv) => self.perm_dynamic(a, b, sv),"),
        ("emit/shader.rs", "self.m.pair_lanes(counter)?;"),
        ("emit/sites.rs", "mod plan;"),
        ("emit/sites.rs", "pub(crate) use plan::note;"),
        ("emit/sites.rs", "plan::substituted(c, native, p)"),
    ]
    .into_iter()
    .map(|(f, s)| (f.to_owned(), s.to_owned()))
    .collect();
    assert_eq!(
        actual_refs, expected_refs,
        "core references to scoped subsystems changed; audit cache keys!"
    );

    let extract_exports = |rel: &str| -> Vec<String> {
        let text = std::fs::read_to_string(src.join(rel)).unwrap();
        let mut items = Vec::new();
        let mut prev_cfg_test = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed == "#[cfg(test)]" {
                prev_cfg_test = true;
                continue;
            }
            if trimmed.starts_with("mod tests") {
                break;
            }
            let exported = trimmed
                .strip_prefix("pub(super) ")
                .or_else(|| trimmed.strip_prefix("pub(crate) "))
                .or_else(|| trimmed.strip_prefix("pub "));
            if let Some(rest) = exported {
                let is_item = rest.starts_with("fn ")
                    || rest.starts_with("struct ")
                    || rest.starts_with("enum ")
                    || rest.starts_with("static ")
                    || rest.starts_with("const ")
                    || rest.starts_with("type ");
                if is_item {
                    if prev_cfg_test {
                        prev_cfg_test = false;
                        continue;
                    }
                    let sig = rest
                        .split(['{', '('])
                        .next()
                        .unwrap()
                        .trim()
                        .to_owned();
                    items.push(sig);
                } else {
                    prev_cfg_test = false;
                }
            } else if !trimmed.starts_with("//") && !trimmed.is_empty() {
                prev_cfg_test = false;
            }
        }
        items
    };

    assert_eq!(
        extract_exports("emit/alike.rs"),
        vec!["struct Alike", "fn holds", "fn branches_around", "fn find"]
    );
    assert_eq!(
        extract_exports("emit/own_bits.rs"),
        vec!["struct OwnBits", "fn find"]
    );
    assert_eq!(
        extract_exports("emit/rayquery.rs"),
        vec!["struct OpenQuery", "fn synthetic"]
    );
    assert_eq!(
        extract_exports("emit/sites/plan.rs"),
        vec!["fn substituted", "fn note"]
    );
    assert_eq!(
        extract_exports("emit/bitcode/pairs.rs"),
        vec!["fn dx_code", "fn pair_lanes"]
    );
    assert_eq!(
        extract_exports("emit/intersect.rs"),
        vec!["static TEST_INLINE_RT: std::cell::Cell<Option<bool>> = const", "fn inline_ray_queries", "fn bvh"]
    );
    assert_eq!(
        extract_exports("emit/lower/perm.rs"),
        vec!["fn perm_constant", "fn perm_dynamic", "fn indexed_read"]
    );
    assert_eq!(
        extract_exports("emit/counted.rs"),
        vec!["struct Counted<'a>", "fn new", "fn passes"]
    );
}

#[test]
fn only_modules_declared_for_tests_are_left_out() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert!(test_only(&src, "emit/buffer_tests.rs"));
    for name in ["emit/lower.rs", "emit/mod.rs", "lib.rs", "emit/bitcode/opt.rs"] {
        assert!(!test_only(&src, name), "{name}");
    }
    let sources = leila_shader::sources();
    assert!(!sources.contains(&"emit/buffer_tests.rs"), "buffer tests in the translator's sources");
}

const UNHASHED_SWITCHES: &[(&str, &str)] = &[
    ("LEILA_DXIL", "DXIL validator path, diagnostics only"),
    ("LEILA_WARP", "host test runner"),
    ("LEILA_DOF", "keyed per program by emit::focus::keyed through rules_for"),
    ("LEILA_STRICT", "keyed per program by emit::focus::keyed through rules_for"),
    ("LEILA_CUBE_ARRAYS", "keyed per program by emit::cube_array::keyed through rules_for"),
    ("LEILA_WIDE_VIEWS", "keyed per program by emit::promote::wide_views::keyed through rules_for"),
    ("LEILA_UNIFORM_JOINS", "keyed per program by emit::uniform_joins::keyed through rules_for"),
    ("LEILA_TUNED", "keyed per program by emit::tuned::keyed through rules_for"),
    ("LEILA_BRANCH_GRADIENTS", "keyed per program by emit::branch_gradients::keyed through rules_for"),
    ("LEILA_SUN_TILE_SECOND", "keyed per program by the code rules through rules_for"),
    ("LEILA_DEPTH_STEPS", "keyed per program by the code rules through rules_for"),
    ("LEILA_REFLECTION_NOISE", "keyed per program by the code rules through rules_for"),
    ("LEILA_TILE_KEYS_JOINED", "keyed per program by the code rules through rules_for"),
    ("LEILA_D3D12_DEBUG", "host test runner"),
    ("LEILA_TEST_GBV", "host test runner"),
    ("LEILA_TEST_CATALOG", "ignored catalog test"),
    ("LEILA_RR_RAW", "keyed per program by the water rules through rules_for"),
    ("LEILA_CORPUS_DXBC_DIR", "test of the raw reflection programs"),
    ("LEILA_RR_RAW_REQUIRE", "test of the raw reflection programs"),
    ("LEILA_HOST_FLOAT", "hashed through host_float_bits"),
    ("LEILA_HOST_BARYCENTRICS", "hashed through host_barycentrics"),
    ("LEILA_SOFTWARE_RT", "hashed through host_ray_queries"),
];

#[test]
fn switches_lists_every_env_switch_the_translator_reads() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    let mut read: Vec<(String, String)> = Vec::new();
    for path in &files {
        let name = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(path).unwrap();
        for (no, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if name == "emit/lower/promote.rs" {
                for tail in code.split("on(\"").skip(1).filter(|s| s.starts_with("LEILA_")) {
                    let var = tail.split('"').next().unwrap();
                    read.push((format!("{name}:{}", no + 1), var.to_owned()));
                }
            }
            let mut from = 0;
            while let Some(rel) = code[from..].find("env::var") {
                let at = from + rel;
                from = at + "env::var".len();
                let rest = &code[from..];
                let Some(open) = rest.find('"') else { break };
                let rest = &rest[open + 1..];
                let Some(close) = rest.find('"') else { break };
                let var = &rest[..close];
                if var.starts_with("LEILA_") {
                    read.push((format!("{name}:{}", no + 1), var.to_owned()));
                }
            }
        }
    }
    let switches: Vec<&str> = leila_shader::SWITCHES.to_vec();
    for (at, var) in &read {
        let hashed = switches.contains(&var.as_str());
        let allowed = UNHASHED_SWITCHES.iter().any(|(n, _)| *n == var.as_str());
        assert!(
            hashed || allowed,
            "{at}: {var} is read by the translator but not in leila_shader::SWITCHES \
             (or the UNHASHED_SWITCHES allowlist); add it to SWITCHES in src/lib.rs so \
             the shader cache key includes it"
        );
    }
    for switch in &switches {
        assert!(
            read.iter().any(|(_, var)| var.as_str() == *switch),
            "{switch} is in leila_shader::SWITCHES but no source file reads it"
        );
    }
    assert!(!read.is_empty());
}
