<p align="center">
  <img src="launcher/src/assets/logo.png" width="140" alt="Leila">
</p>

<h1 align="center">Leila V2</h1>

<h2 align="center">Now runs on AMD and NVIDIA cards</h2>

<p align="center">
  <b>Your game on PC with one click.</b><br>
  By tshado.
</p>

<p align="center">
  <a href="https://github.com/tshadofr/Leila/releases/latest"><img src="https://img.shields.io/badge/Download-leila.exe-111111?style=for-the-badge&logo=windows&logoColor=white" alt="Download leila.exe"></a>
  <a href="https://discord.gg/5TTPDJ26z"><img src="https://img.shields.io/badge/Discord-Join%20the%20Leila%20server-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Join the Leila Discord"></a>
</p>

<p align="center">
  <b>Big thanks to <a href="https://github.com/mizzied">miz</a> for lots of the texture fixes.</b>
</p>

<p align="center">
  Built on the V engine. Built on the D engine.
</p>

## How to use

1. Download `leila.exe` from [Releases](https://github.com/tshadofr/Leila/releases/latest). Only get it there, and check its SHA-256 (see [Check your download](#check-your-download)).
2. Open it and pick your game folder.
3. Press Play.

That's all. Leila picks good starting settings for your PC the first time it opens. The first start builds the shaders, with progress shown. Everything else can be changed in the launcher.

Leila does not include the game or any of its files. You need your own copy.

## Features

**Launcher**

- One portable exe, no installer.
- Starting settings picked for your PC, so the first start already looks and runs its best.
- Quick settings on the Play page: graphics, upscaling, frame generation and frame rate, one click each.
- NVIDIA DLSS on RTX cards, AMD FSR upscaling and FSR frame generation on every other card.
- DLSS frame generation on RTX 30 cards through [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker), set up for you (experimental).
- Shaders built before the first start, and again only when an update changes them.
- A check of what your PC needs (Visual C++ runtime, drivers, memory, page file, free space) with one-click fixes where possible.
- A frame rate estimate from your own past runs.

**In the game**

- Leila's own look for every in-game box, the frame rate line and the stats panel.
- **Mod menu** (F4): heal and armour, wanted level, time of day, weather and more. It can be switched off in Settings.
- **F1**: save export and import, key bindings, the frame rate line and the stats panel.
- Story saves also written as readable JSON.
- Ray-traced lighting for fast PCs (off by default).
- Fixes for AMD cards: no driver crash when the pipeline cache loads, no device resets from copy work.
- Leila's name and icon on the game window and the taskbar.

## Requirements

- Windows 10 or 11, 64-bit
- A CPU with AVX2
- A Direct3D 12 graphics card with a recent driver (NVIDIA, AMD or Intel)
- 16 GB of RAM at least (32 GB recommended), and a page file of 24 GB or more on 16 GB
- An SSD with room for the shader cache

## Building

Only needed if you build Leila yourself. Players just download `leila.exe`.

You need Windows, Git, [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 20.19 or newer, and the Visual Studio Build Tools with "Desktop development with C++".

```powershell
git clone https://github.com/tshadofr/Leila
cd Leila
powershell -ExecutionPolicy Bypass -File .\scripts\build.ps1
```

`engine` holds the engine's source and `launcher` the launcher's. The script builds the engine, fetches AMD's FidelityFX DLLs (checked against fixed SHA-256 hashes), builds the launcher with the engine inside it and prints the exe's path and SHA-256.

## Credits

Leila is made by tshado.

- **miz** ([mizzied](https://github.com/mizzied)): lots of the texture fixes.
- Built on the V engine and the D engine.
- Third-party code in the engine keeps its licences: see `engine/THIRD-PARTY-NOTICES.txt`.
- DLSS frame generation on RTX 30: [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker) by dashdogy, brought into Leila by nexpid.
- Downloaded or bundled, each under its own licence: NVIDIA DLSS (Streamline), AMD FidelityFX, Microsoft's Direct3D 12 Agility SDK and MFG Unlocker.

## Check your download

Each release's notes give the SHA-256 of its `leila.exe`. In PowerShell, in the folder you downloaded it to:

```powershell
Get-FileHash .\leila.exe -Algorithm SHA256
```

If the hash is not the one in the release notes, do not run the file. Leila is only released here.

## Community and bugs

- Discord: **https://discord.gg/5TTPDJ26z**
- Bugs: open an [issue](https://github.com/tshadofr/Leila/issues) with what happened, your PC (CPU, GPU, RAM, Windows version), your Leila version and the newest log (Settings, Engine, Open logs).

## License

GNU General Public License v3.0. See `LICENSE`.

## Disclaimer

Leila does not provide the game or any of its files, and is not affiliated with or endorsed by the game's publisher.
