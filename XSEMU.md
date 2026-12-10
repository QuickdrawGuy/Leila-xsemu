# Leila in XSEmu

Add `https://github.com/QuickdrawGuy/Leila-xsemu` as a custom source runner,
then build/install it. Starting this runner opens **Leila's graphical launcher**
with XSEmu's selected game folder. Press Play in Leila to start the game.

This version incorporates **Leila v2.1.0 (Winter Update)**, upstream commit
`7eff88ea619c6e0ae5ec457a8369a65152a2b578`. Original files under `engine/`,
`launcher/` and `scripts/`, as well as the upstream README, are unchanged.

Leila keeps its original hardware detection, automatic first-start presets,
settings pages, dependency setup, shader preparation, settings/save import and
export, and the new F1 menu. Its own console and graphics settings take
precedence over XSEmu's generic console argument. Existing Leila settings are
retained; this adapter does not reset them or force frame generation on.

Settings remain in `%APPDATA%\Leila\config.json`. The default installation,
engine, cache and logs remain under `%LOCALAPPDATA%\Leila`; folders selected
in Leila's Settings are respected. XSEmu's separate generic pre-cache button
is not used: Leila's original launcher prepares its shaders. Upstream v2.1.0
requires shader preparation again on the first start after updating.

## Build integration

XSEmu builds `victory.exe` using its normal locked Windows Cargo command.
That executable compiles the original launcher Rust sources and bundles the
original engine. The engine is assembled from `engine/BASE` and all patches
under `engine/patches/`, following upstream's `engine/build.ps1`, then built
with its own Cargo lockfile and original release profile.

The adapter reproduces upstream's rename step in Rust, so XSEmu users need
its usual Git/Rust/MSVC tools without an additional Python installation. Its
output has been compared with upstream's Python script and patch assembly.
The wrapper checks the original script's SHA-256 and refuses an unreviewed
change to that script. Generated engine sources and artifacts are cached in
`engine/work/`; a changed base or patch set regenerates those sources.
Windows build paths retain the previous MSVC path normalization fix.

`crates/victory-formats/` contains the unchanged, pure Rust format sources
from this patched engine, under the package name XSEmu expects. The engine
itself uses its own original `leila-formats` crate.

The files under `apps/victory/frontend/` are the production output of the
unchanged v2.1.0 React sources and `launcher/package-lock.json`. They are
checked in so XSEmu users do not need Node.js. To regenerate them, run the
following with Node.js 20.19 or newer, then replace the contents of
`apps/victory/frontend/` with `launcher/dist/`:

```powershell
cd launcher
npm ci
npm run build
```

The adapter bundles the full replacement-shader directory and the same SDL
and AMD FidelityFX DLLs as `engine/build.ps1`, using the same versioned URLs
and SHA-256 checks. Runtime downloads and preparation remain controlled by
Leila's original launcher. This adapter does not patch rendering or performance.
