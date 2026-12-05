# Leila in XSEmu

Add `https://github.com/QuickdrawGuy/Leila-xsemu` as a custom source runner,
then build/install it. Starting this runner opens **Leila's graphical launcher**
with XSEmu's selected game folder. Press Play in Leila to start the game.

Leila keeps its original hardware detection, automatic first-start presets,
settings pages, dependency setup and shader preparation. Its own console and
graphics settings take precedence over XSEmu's generic console argument.
Existing Leila settings are retained; this adapter does not reset them.

Settings remain in `%APPDATA%\Leila\config.json`. The default installation,
engine, cache and logs remain under `%LOCALAPPDATA%\Leila`; folders selected
in Leila's Settings are respected. XSEmu's separate generic pre-cache button
is not used: Leila's original launcher prepares its shaders.

## Build integration

XSEmu builds `victory.exe` using its normal locked Windows Cargo command.
That executable compiles the original launcher Rust sources and bundles the
original engine, built separately with `engine/Cargo.lock` and its original
release profile. Original files under `engine/`, `launcher/` and `scripts/`
are unmodified.

The four files under `apps/victory/frontend/` are the production output of
Leila V2's unchanged React sources and `launcher/package-lock.json`. They are
checked in so XSEmu users need only its usual Rust/MSVC tools, without Node.js.
To regenerate them, run the following with Node.js 20.19 or newer, then copy
the contents of `launcher/dist/` into `apps/victory/frontend/`:

```powershell
cd launcher
npm ci
npm run build
```

The adapter packages the same AMD FidelityFX DLLs as `scripts/build.ps1`,
from the same versioned upstream URLs and verified against the same SHA-256
hashes. Runtime downloads and preparation remain controlled by Leila's
original launcher. This adapter does not patch rendering or performance.
