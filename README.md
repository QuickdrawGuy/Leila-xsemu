<p align="center">
  <img src="Docs/Media/banner.png" width="100%" alt="Leila v2.3">
</p>

<h1 align="center">Leila v2.3</h1>

<h2 align="center">Close to the console picture on your PC, for NVIDIA, AMD and Intel</h2>

<p align="center">
  <b>Your game on PC with one click.</b><br>
  By tshado.
</p>

<p align="center">
  <a href="https://github.com/tshadofr/Leila/releases/latest"><img src="https://img.shields.io/badge/Download-Leila%20V2.3-111111?style=for-the-badge&logo=windows&logoColor=white" alt="Download"></a>
  <a href="https://discord.gg/leilamod"><img src="https://img.shields.io/badge/Discord-Join%20the%20Leila%20server-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord"></a>
</p>

## What is new in v2.3

**Speed**

- **Faster in our tests.** The engine moves less data around for every frame.
- **Better use of mixed processors.** On processors with fast and slow cores, the game's work is shared out better.

**A much bigger mod menu (F4)**

- **Vehicles.** More than 300 to spawn, by kind or by name. Repair, flip, wash, refuel, add nitro or make your vehicle indestructible.
- **Weapons.** More than 100 weapons and items, with ammo you can refill or keep full.
- **Teleport.** Go to your waypoint, jump ahead, undo it, or save your own spots.
- **World.** Game speed, gravity, traffic and people, next to time and weather.
- **Player.** Stamina, running speed, breath, money and more, next to health and stars.

**Presets**

- **12 presets with clear names,** in three groups: More speed, Like the console and Better picture.
- **Each one is honest.** It says who it is for and what it gives up, and warns you if it may be too much for your card.
- **Your settings stay.** Some names changed: High is now Quality Light, Medium is 6 GB Cards, Low is 4 GB Cards and Slower processor is Older Processor. If you used Ultra, pick it again to get its new, finer version.

**Picture**

- **Intel XeSS** as a new upscaler choice, next to DLSS and FSR.
- **People, Traffic and Draw distance** as options of their own.
- **New extras,** off unless you choose them or the Maximum preset (rain is always your choice): 16x anisotropic filtering for sharper roads and walls, steadier light, leaf-shaped tree shadows, cleaner glass reflections and real rain (game version 1.0.2.1 only).
- **More levels to choose from** for light, shadows, mirrors, water, fog, hair and trees.

**Fixes**

- **Cleaner water,** with the fixes for specks, blue outlines and foam rings now on by default.
- **No small squares in reflections** on NVIDIA and Intel cards, also on by default.
- **One switch to try for flicker or crackling sound.** It turns off all of the newest speed-ups together.

The full list is under [Features](#features).

## How to use

1. Download Leila from [Releases](https://github.com/tshadofr/Leila/releases/latest). Only get it there, and check its SHA-256 (see [Check your download](#check-your-download)).
2. Open it. In **Library**, choose **Add your build** and pick your game folder.
3. Press **Launch**.

Leila suggests a preset for your PC. The first start is long and can stutter. It gets better as you play.

**Updating?** Download the new version and open it. Your saves and settings stay.

Leila does not provide any game files. You need your own copy.

## Presets

Leila marks the one it suggests for your PC, but the choice is yours. Quality is the one the others are compared with. Change how the game looks and you are on **Custom**. **Undo** takes the last preset back.

| Preset | Best for | Gives up |
|---|---|---|
| **More speed** | | |
| Max FPS | The most speed, 8 GB of video memory or more | A lot of sharpness, some texture detail, half of the draw distance, more than half of the people and traffic |
| Performance | More speed, 8 GB or more | Some sharpness and draw distance, half of the people and traffic |
| Balanced | A little more speed, 8 GB or more | A little draw distance, a quarter of the people and traffic |
| 6 GB Cards | Cards with about 6 GB | A lot of sharpness and texture detail, some grass, reflections and shadows, and frame generation |
| 4 GB Cards | Cards with 4 GB or less, built-in graphics, or less than 12 GB of memory | A lot of sharpness and texture detail, draw distance, most of the grass, some reflections and shadows, and frame generation |
| Older Processor | Older processors, or 4 cores or fewer, 8 GB or more | Some texture detail, draw distance, most of the grass, some reflections and shadows, and any frame rate above 30 |
| **Like the console** | | |
| Quality | Most gaming PCs, 8 GB or more | Nothing. The detail of the Series S with full textures |
| Quality Light | 8 GB or more, and 16 GB of memory | Some texture detail, grass, reflections and shadows |
| Ultra (Series X) | Strong PCs, 10 GB or more, and 32 GB of memory | Speed and video memory |
| **Better picture** | | |
| Extra Sharp | PCs that run Quality with room to spare, 8 GB or more | Some speed |
| Cinematic | Strong PCs, 12 GB or more, for slow and beautiful play | Speed, video memory, and any frame rate above 30 |
| Maximum | Only the strongest PCs, 16 GB or more | A lot of speed and video memory |

## Features

### Launcher

- **One portable exe.** No installer, nothing to set up.
- **A suggestion for your PC,** worked out from its graphics card, memory and processor.
- **Every option explained** in plain words, with the recommended choice marked.
- **Quick settings on the Play page:** preset, upscaling, frame generation and more.
- **Fixes page** with one switch per known problem, and a shortcut to it on the Play page.
- **PC check:** Visual C++ runtime, drivers, memory, page file and free space, with one-click fixes where possible.
- **Safe updates.** Each version keeps its own engine files. Your saves and settings come with you.
- **Save tools.** Automatic backups, import from other installs, and export as a ZIP or folder.
- **Controls screen.** Change any key or button, swap the sticks or invert a stick direction.

### Picture

- **Upscaling:** NVIDIA DLSS on RTX cards, AMD FSR on any card, Intel XeSS, or the game's own. Auto picks DLSS on RTX cards and FSR on others. The Intel files are downloaded only if you choose XeSS (about 80 MB).
- **Frame generation:** AMD FSR at 2x on any card. NVIDIA DLSS on RTX 40 and 50, and on RTX 30 as an experiment. Controls still react at the normal speed.
- **NVIDIA Ray Reconstruction,** and **AMD FSR Ray Regeneration** on Radeon RX 9000.
- **World:** draw distance, people, traffic, grass, trees and small things far away.
- **Light and shadows:** sun, lamps, ray-traced shadows, long shadows and shadows from smoke and fire.
- **Reflections and water:** mirrors, glass, water detail and water reflections.
- **Fog, particles, hair, skin and textures,** each with its own level.
- **Resolution** up to 4K, very wide screens, fullscreen or window, HDR and brightness.
- **Foveated rendering** for very wide screens. It softens the far sides to save work.
- **Motion blur and sharpening** you can set.

### Speed and smoothness

- **NVIDIA Reflex** and **AMD Anti-Lag 2** for less input delay on supported cards.
- **Frame rate limit** from 20 to 120, or none.
- **Memory limits** for textures and video memory.

### Controllers

- **Xbox controllers,** as on the console.
- **DualSense, DualSense Edge and DualShock 4,** over USB and Bluetooth. Nothing else to install.
- **DualSense extras:** adaptive triggers and the light bar.
- **Switch Pro, 8BitDo and other USB or Bluetooth pads.**
- **The right button pictures** for the pad in your hands, or set by hand.
- **Plug in while playing.** A pad connected after the start is picked up.

### Mouse and keyboard

- **Full mouse and keyboard play,** with a Classic PC and a Modern PC key layout.
- **Change any key** in the launcher or in the game.
- **Separate keys** for on foot, vehicles, aircraft, menus and puzzles.
- **Mouse sensitivity,** invert look and invert wheel.
- **Switches by itself** between controller and mouse and keyboard as you use them.

### In the game

| Key | What it does |
|---|---|
| F1 | Settings menu |
| F4 | Mod menu |
| F7 | First-person view, on foot and in vehicles (game version 1.0.2.1 only) |
| F9 | FPS counter |

- **Settings menu** with more than a hundred options, two styles, and a background you can make see-through.
- **Export and import your settings** as one file to share or keep.
- **Mod menu** with a music player. It can be switched off in the launcher.
- **FPS counter** with frame time, 1% low and 0.1% low, in any corner.
- **Interface text size:** small, medium, large or extra large.
- **Eleven languages** for Leila's own text in the game: English, German, Spanish, French, Italian, Polish, Brazilian Portuguese, Russian, Turkish, Simplified Chinese and Traditional Chinese.
- **Mods folder.** Only use mods you trust, because they run as programs on your PC.
- **Discord status,** which can be turned off.

## Requirements

- Windows 10 (version 2004 or newer) or Windows 11, 64-bit
- A processor with AVX2
- A DirectX 12 graphics card with ray tracing and a recent driver. 8 GB of video memory or more is best. There are presets for 6 GB and 4 GB cards.
- 16 GB of memory (32 GB is best). With less, the game may not run well. On 16 GB or less, set a page file of 24 GB or more.
- An SSD with 30 to 40 GB free

Radeon RX 5000 and older cards will probably not start the game.

## Inside the repository

| Folder | What lives there |
|---|---|
| `Engine` | The engine: its source and tools |
| `Launcher` | The launcher: its screens and the program behind them |
| `Shaders` | A shared file for the replacement shaders |
| `Content` | In-game text in eleven languages |
| `Docs` | An example controls file, pictures and licences |

Players do not need any of this. Just download the launcher.

## Credits

**Founder:** tshado

**Developers:** miz, ysaak, ribbon

Built on Base L.

Downloaded or bundled, each under its own licence: NVIDIA DLSS (Streamline), AMD FidelityFX, Intel XeSS and Microsoft's Direct3D 12 Agility SDK.

## Check your download

Each release's notes give the SHA-256 of its file. In PowerShell, in the folder you downloaded it to:

```powershell
Get-FileHash .\Leila*.exe -Algorithm SHA256
```

If the hash is not the one in the release notes, do not run the file. Leila is only released on its own releases page.

## Building

Only needed if you build Leila yourself.

You need Windows, Git, [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 20.19 or newer, and the Visual Studio Build Tools with "Desktop development with C++" and a Windows SDK.

```powershell
git clone https://github.com/tshadofr/Leila
cd Leila
powershell -ExecutionPolicy Bypass -File build.ps1
```

`build.ps1` builds the engine from [`Engine`](Engine), gets the Direct3D 12 files from Microsoft, and packs both into the launcher from [`Launcher`](Launcher).

The exe ends up in `Launcher\src-tauri\target\release\leila.exe`. Its SHA-256 will not match the released one, because every build is a little different.

A few files in the released exe are not in this repository: some ready-made shaders, and the files from AMD (for FSR) and SDL (for Switch Pro and 8BitDo pads). To add the AMD and SDL files to your build, make a folder named `extras` next to `build.ps1`, with `SDL3.dll` in it and AMD's FidelityFX loader, upscaler and frame generation files in `extras\amd`.

## Community and bugs

- Discord: **https://discord.gg/leilamod**
- GitHub: **https://github.com/tshadofr/Leila**
- Bugs: tell us on Discord what happened, your Leila version, and what **Copy diagnostics** on the Help page gives you. Read it over before you share it.

## License

GNU General Public License v3.0. See [`LICENSE`](LICENSE). Work from other projects is listed with its licence in [`NOTICES.txt`](Docs/licenses/NOTICES.txt). Notices inside source files stay with the code they describe.

## Disclaimer

Leila does not provide the game or any of its files, and is not affiliated with or endorsed by the game's publisher.
