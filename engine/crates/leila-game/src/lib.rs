pub mod prompts;
pub mod sgd5;

#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    pub label: &'static str,
    pub blake3: &'static str,
    pub patches: &'static [CodePatch],
    pub startup_archive: &'static str,
    pub archives: &'static [&'static str],
    pub required_files: &'static [RequiredFile],
    pub key_prompts: prompts::HookOffsets,
    pub graphics_heap: Option<GraphicsHeap>,
    pub cbv_align: Option<CbvAlign>,
    pub write_sites: &'static [u32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsHeap {
    pub total: usize,
    pub prefix: usize,
    pub kind: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct CodeDetour {
    pub name: &'static str,
    pub rva: u32,
    pub expect: &'static [u8],
    pub body: &'static [u8],
}

#[derive(Debug, Clone, Copy)]
pub struct CbvAlign {
    pub pool: &'static [CodePatch],
    pub view_block: CodePatch,
    pub heap_shifts: &'static [CodePatch],
    pub heap_rounds: &'static [CodeDetour],
}

const MOV_R8D_16: &[u8] = &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00];
const MOV_R8D_256: &[u8] = &[0x41, 0xb8, 0x00, 0x01, 0x00, 0x00];

const fn pool_site(name: &'static str, rva: u32) -> CodePatch {
    CodePatch { name, rva, expect: MOV_R8D_16, write: MOV_R8D_256 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequiredFile {
    pub path: &'static str,
    pub size: u64,
    pub without: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct CodePatch {
    pub name: &'static str,
    pub rva: u32,
    pub expect: &'static [u8],
    pub write: &'static [u8],
}

const UPSCALER_6: &[u8] = &[0xb8, 0x06, 0x00, 0x00, 0x00, 0xc3];

pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Xbox Series master",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    patches: &[
        CodePatch {
            name: "upscaler choice",
            rva: 0x7e_93f0,
            expect: &[0x48, 0x83, 0xec, 0x28, 0x80, 0x3d],
            write: UPSCALER_6,
        },
        CodePatch {
            name: "upscaler choice (the per-frame copy)",
            rva: 0x540_0190,
            expect: &[0x48, 0x83, 0xec, 0x28, 0x48, 0x8b],
            write: UPSCALER_6,
        },
    ],
    startup_archive: "appdata0.rpf",
    archives: &[
        "anim.rpf",
        "appdata0.rpf",
        "audio.rpf",
        "common.rpf",
        "data.rpf",
        "levels.rpf",
        "movies.rpf",
        "navmeshes.rpf",
        "packs.rpf",
        "script.rpf",
        "shaders.rpf",
        "textures.rpf",
    ],
    required_files: &[RequiredFile {
        path: "data/ttdb/graphics/ttdb_graphics.ttpf",
        size: 34_411_776,
        without: "the title stops while loading, at its own breakpoint +0x3e42541 (#421)",
    }],
    key_prompts: prompts::HookOffsets {
        movie_address_builder: prompts::PointerOffset(0x62f_3388),
        string_assign: prompts::CodeOffset(0xeb_ba60),
    },
    graphics_heap: Some(GraphicsHeap { total: 0xb90_0000, prefix: 0xb0_0000, kind: 0x4_2000 }),
    cbv_align: Some(CbvAlign {
        pool: &[
            pool_site("graphics constants, copied", 0x3_78dd),
            pool_site("graphics constants, written by a callback", 0x248_d6ed),
            pool_site("graphics constants, copied (second form)", 0x4d9_f530),
            pool_site("compute constants, copied", 0x4_c11d),
            pool_site("compute constants, written by a callback", 0x248_d79d),
            pool_site("compute constants, copied (second form)", 0x4ee_ccd0),
        ],
        view_block: CodePatch {
            name: "per-view constant block",
            rva: 0x2bd_271a,
            expect: &[0x41, 0xb8, 0x01, 0x00, 0x00, 0x00],
            write: MOV_R8D_256,
        },
        heap_shifts: &[
            CodePatch {
                name: "material heap: units",
                rva: 0x5ac_f120,
                expect: &[0x48, 0xc1, 0xea, 0x04],
                write: &[0x48, 0xc1, 0xea, 0x08],
            },
            CodePatch {
                name: "material heap: address of a unit",
                rva: 0xf_a08f,
                expect: &[0x48, 0xc1, 0xe0, 0x04],
                write: &[0x48, 0xc1, 0xe0, 0x08],
            },
            CodePatch {
                name: "material heap: first unit given back",
                rva: 0x4fb_0356,
                expect: &[0x48, 0xc1, 0xe8, 0x04],
                write: &[0x48, 0xc1, 0xe8, 0x08],
            },
        ],
        heap_rounds: &[
            CodeDetour {
                name: "material heap: units taken",
                rva: 0xf_9f11,
                expect: &[0x48, 0x83, 0xc2, 0x0f, 0x48, 0xc1, 0xea, 0x04],
                body: &[0x48, 0x81, 0xc2, 0xff, 0x00, 0x00, 0x00, 0x48, 0xc1, 0xea, 0x08],
            },
            CodeDetour {
                name: "material heap: units given back",
                rva: 0x4fb_033b,
                expect: &[0x49, 0x83, 0xc0, 0x0f, 0x49, 0xc1, 0xe8, 0x04],
                body: &[0x49, 0x81, 0xc0, 0xff, 0x00, 0x00, 0x00, 0x49, 0xc1, 0xe8, 0x08],
            },
        ],
    }),
    write_sites: &[0x4e9_d2ae, 0x4e9_d821],
}];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PackageCheck {
    pub missing: Vec<&'static RequiredFile>,
    pub other_size: Vec<(&'static RequiredFile, u64)>,
}

pub fn check_package(build: &'static KnownBuild, dir: &std::path::Path) -> PackageCheck {
    let mut check = PackageCheck::default();
    for file in build.required_files {
        let path = file
            .path
            .split('/')
            .fold(dir.to_path_buf(), |p, part| p.join(part));
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() == file.size => {}
            Ok(m) if m.is_file() => check.other_size.push((file, m.len())),
            _ => check.missing.push(file),
        }
    }
    check
}

pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_builds_are_well_formed() {
        for build in KNOWN_BUILDS {
            assert_eq!(build.blake3.len(), 64);
            assert!(build.blake3.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(
                identify(&build.blake3.to_uppercase()).map(|b| b.label),
                Some(build.label)
            );
            for patch in build.patches {
                assert!(!patch.write.is_empty(), "{}", patch.name);
                assert_eq!(patch.expect.len(), patch.write.len(), "{}", patch.name);
            }
            if let Some(cbv) = build.cbv_align {
                for p in cbv.pool.iter().chain(cbv.heap_shifts).chain([&cbv.view_block]) {
                    assert_eq!(p.expect.len(), p.write.len(), "{}", p.name);
                    assert_ne!(p.expect, p.write, "{}", p.name);
                }
                for d in cbv.heap_rounds {
                    assert!(d.expect.len() >= 5 && !d.body.is_empty(), "{}", d.name);
                }
            }
            if let Some(heap) = build.graphics_heap {
                assert!(heap.prefix < heap.total && heap.total <= u32::MAX as usize, "{heap:?}");
                assert!(heap.total.is_multiple_of(64 << 10) && heap.prefix.is_multiple_of(64 << 10), "{heap:?}");
            }
        }
        assert!(identify("00").is_none());
    }

    #[test]
    fn required_files_are_relative_and_sized() {
        for build in KNOWN_BUILDS {
            for file in build.required_files {
                assert!(
                    !file.path.starts_with('/')
                        && !file.path.contains('\\')
                        && !file.path.contains(".."),
                    "{}",
                    file.path
                );
                assert!(file.size > 0 && !file.without.is_empty(), "{}", file.path);
            }
        }
    }

    fn package(name: &str, sizes: &[Option<u64>]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("leila-game-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, size) in KNOWN_BUILDS[0].required_files.iter().zip(sizes) {
            if let Some(size) = size {
                let path = file
                    .path
                    .split('/')
                    .fold(dir.clone(), |p, part| p.join(part));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::File::create(&path)
                    .unwrap()
                    .set_len(*size)
                    .unwrap();
            }
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_complete_package_passes() {
        let build = &KNOWN_BUILDS[0];
        let sizes: Vec<_> = build.required_files.iter().map(|f| Some(f.size)).collect();
        let dir = package("complete", &sizes);
        assert_eq!(check_package(build, &dir), PackageCheck::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_or_resized_file_is_named() {
        let build = &KNOWN_BUILDS[0];
        let none: Vec<_> = build.required_files.iter().map(|_| None).collect();
        let dir = package("missing", &none);
        let check = check_package(build, &dir);
        assert_eq!(check.missing.len(), build.required_files.len());
        assert!(check.other_size.is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        let short: Vec<_> = build
            .required_files
            .iter()
            .map(|f| Some(f.size / 2))
            .collect();
        let dir = package("short", &short);
        let check = check_package(build, &dir);
        assert!(check.missing.is_empty());
        assert_eq!(
            check
                .other_size
                .iter()
                .map(|(f, n)| (f.path, *n))
                .collect::<Vec<_>>(),
            build
                .required_files
                .iter()
                .map(|f| (f.path, f.size / 2))
                .collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
