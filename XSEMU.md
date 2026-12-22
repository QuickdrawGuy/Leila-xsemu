# Leila in XSEmu

Add `https://github.com/QuickdrawGuy/Leila-xsemu` as a custom source runner,
then build/install it. Starting this runner opens **Leila's original graphical
launcher** with XSEmu's selected game folder. Press Launch in Leila to start.

This version incorporates **Leila v2.2.0**, release commit
`8c58ecf9ff15c9615b618f4cffc4d0be7b1da4df`. Every file from that upstream
commit is preserved unchanged, including `Engine/`, `Launcher/`, `Content/`,
`Shaders/`, the documentation, and the standalone `build.ps1` entry point.
The previous upstream checkout/rename/patch assembly is no longer needed:
v2.2.0 includes the engine source directly.

Leila keeps its own hardware detection, automatic presets and Undo, settings,
controls, fixes, dependency preparation, shader cache handling, and save backup
and import/export. Its console and graphics settings take precedence over
XSEmu's generic console argument. The adapter retains the existing Windows
path normalization and initializes Leila's own first-start presets before
saving a game folder supplied by XSEmu. It does not add rendering changes.

The release channel is used by default, as in upstream `build.ps1`. Existing
settings stay in `%APPDATA%\Leila\config.json`, and the installation defaults
to `%LOCALAPPDATA%\Leila`. Leila's own v2.2.0 migration handles its new
versioned engine/cache folders and preserves user-selected installation paths.
XSEmu's generic pre-cache button is not used; the native launcher manages this.

## Build integration

XSEmu's normal command builds the runner:

```powershell
cargo build --locked --release --target x86_64-pc-windows-msvc -p victory --bin victory
```

The adapter compiles the unchanged launcher Rust sources and bundles the engine
built from the separate `Engine` workspace, using its original lockfile, release
profile and `x86-64-v3` CPU baseline. The original Direct3D 12 preparation script
fetches and verifies Microsoft's Agility runtime. The existing SHA-256-pinned
SDL3 and FidelityFX runtimes are retained as the optional extras described by
upstream's source-build instructions. No engine-base repository is fetched.

The adapter's root Cargo lockfile preserves the registry dependency entries
from the upstream launcher lockfile. `crates/victory-formats/` mirrors the
v2.2.0 format crate under XSEmu's required package name; only its integration
test's crate import is renamed. The engine uses its original format crate.

`apps/victory/frontend/` is the production output of the unchanged upstream
launcher source and npm lockfile. It is committed so XSEmu users do not need
Node.js. To regenerate it with Node.js 20.19 or newer:

```powershell
cd Launcher
npm ci
npm run build
```

Replace `apps/victory/frontend/` with the resulting `Launcher/dist/` contents.

As upstream's README explains, its public source omits some ready-made shaders
included in the official executable. This adapter does not invent replacements
or transplant shaders from a different engine version. Its native engine and
launcher sources match the public v2.2.0 release tag.
