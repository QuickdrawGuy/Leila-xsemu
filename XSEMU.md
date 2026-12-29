# Leila in XSEmu

Add `https://github.com/QuickdrawGuy/Leila-xsemu` as a custom source runner,
then build/install it. Starting this runner opens **Leila's original graphical
launcher** with XSEmu's selected game folder. Press Launch in Leila to start.

This version incorporates **Leila v2.4.1**, release commit
`c94ac0318bdeeb22b30ead179509556f5b0c8f2c`. Every file from that upstream
commit is preserved unchanged, including `Engine/`, `Launcher/`, `Content/`,
`Shaders/`, the documentation, and the standalone `build.ps1` entry point.
The previous upstream checkout/rename/patch assembly is no longer needed:
v2.4.1 includes the engine source directly.

Leila keeps its own hardware detection, automatic presets and Undo, settings,
controls, fixes, dependency preparation, shader cache handling, and save backup
and import/export. Its console and graphics settings take precedence over
XSEmu's generic console argument. The adapter retains the existing Windows
path normalization and completes Leila's own two-stage first-start presets before
saving a game folder supplied by XSEmu. It does not add rendering changes.

The release channel is used by default, as in upstream `build.ps1`. Existing
settings stay in `%APPDATA%\Leila\config.json`, and the installation defaults
to `%LOCALAPPDATA%\Leila`. Leila's own migration retains the versioned engine/cache folders and preserves
user-selected installation paths.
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
upstream's source-build instructions. Intel XeSS 3.0.2 is fetched from Intel's
official SDK, with the archive and all three DLLs checked against the upstream
checksums. Leila's unchanged build script embeds that pack for offline setup.
No engine-base repository is fetched.

The adapter's root Cargo lockfile preserves the registry dependency entries
from the upstream launcher lockfile. `crates/victory-formats/` mirrors the
v2.4.1 format crate under XSEmu's required package name; only its integration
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

## Official release shader assets

The public v2.4.1 source omits the compiled replacement shaders that the
launcher's default settings require. The adapter downloads the **official
leila.exe** from upstream's v2.4.1 release, checks its published SHA-256
and size, and reads only its shader resources without running that executable.
All 497 original shader files (425 DXIL programs plus view/interface metadata
and their variants) are bundled unchanged beside our source-built engine.
The download is cached under `Engine/target/xsemu-downloads/`.

The build fails if that pinned release is unavailable, changed or incomplete.
It never falls back to disabling replacement shaders, an empty shader folder,
a different release's shaders, or the downloaded engine. Upstream engine and
launcher source files remain unchanged. Tests check the complete installed
shader inventory and use the original shader loader, including an empty-folder
regression that would have caught the earlier startup failure.

Leila v2.4.1's native `--play` desktop shortcut and DLL loading restrictions
are retained by the runner entry point. Workshop, the new presets, and native
settings migrations use the unchanged upstream launcher.
