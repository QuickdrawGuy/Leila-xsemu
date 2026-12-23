<p align="center">
  <img src="Docs/Media/banner.png" width="100%" alt="Leila v2.2">
</p>

<h1 align="center">Leila v2.2</h1>

<h2 align="center">The console picture on your PC, for NVIDIA and AMD</h2>

<p align="center">
  <b>More frames. Better textures. Almost 1:1 with the console.</b><br>
  By tshado.
</p>

<p align="center">
  <a href="https://github.com/tshadofr/Leila/releases/latest"><img src="https://img.shields.io/badge/Download-Leila%20V2.2-111111?style=for-the-badge&logo=windows&logoColor=white" alt="Download"></a>
  <a href="https://discord.gg/5TTPDJ26z"><img src="https://img.shields.io/badge/Discord-Join%20the%20Leila%20server-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord"></a>
  <a href="https://ko-fi.com/tshado"><img src="https://img.shields.io/badge/Support-Ko--fi-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support on Ko-fi"></a>
</p>

Leila is a Windows launcher and an engine in one file. It runs a console game build on your PC. Pick your game folder, press Launch, and play.

Leila does not provide any game files.

## Contents

- [What is new in v2.2](#what-is-new-in-v22)
- [How to use](#how-to-use)
- [The launcher](#the-launcher)
- [Presets](#presets)
- [PC checks](#pc-checks)
- [Fixes](#fixes)
- [Common issues](#common-issues)
- [Help](#help)
- [In the game](#in-the-game)
- [Keyboard, mouse and controllers](#keyboard-mouse-and-controllers)
- [Saves, backups and sharing](#saves-backups-and-sharing)
- [Requirements](#requirements)
- [Check your download](#check-your-download)
- [Building](#building)
- [Credits](#credits)
- [Community](#community)
- [Licence](#licence)
- [Disclaimer](#disclaimer)

## What is new in v2.2

The biggest Leila update so far. Faster, sharper and rebuilt from the inside: the speed, the picture and the whole launcher.

### The game

- **Higher frame rate.** The engine does less work for every frame, on both the graphics card and the processor, so you get more frames than in our earlier builds.
- **Shorter frame times.** Each frame is ready sooner, so the game feels more responsive.
- **Almost 1:1 with the console.** Our closest console picture yet. Light, shadows, reflections and colours are matched to how the game itself draws them, and nothing is cut in secret: if a preset gives something up, it says so.
- **Better textures.** Textures stay sharper from the side and far away, load with fewer hiccups, and use graphics memory better. Ultra uses them at full size.
- **Cleaner light and shadows.** Finer contact shadows, cleaner lamp light and fewer white specks in ray-traced light.
- **Water that looks right on Radeon.** The broken water reflections are fixed, and the fix turns on by itself.
- **Fewer hitches.** Effects you have already seen stay ready, and new ones hold the game up less.
- **NVIDIA and AMD each get their own setup.** Leila sees your card and uses what works best on it.
- **DLSS, FSR and frame generation** built in, with Reflex on NVIDIA.
- **First-person view,** on foot and in cars.
- **See it for yourself.** The FPS counter shows your frame rate, frame time and lows while you play.
- **New in-game menus.** Settings on F1 and the mod menu on F4.

### The launcher

- **Presets.** One click sets everything, and Undo brings back what you had.
- **Pick your PC.** Tell Leila about your PC, or let it look, and it suggests settings.
- **Fixes page.** One switch for each known problem, with what it costs.
- **Common issues on the Play page.** Pick what you see and Leila takes you to the right place.
- **Quick settings on the Play page.** Change the most used options without leaving it.
- **Enhancements.** Extra picture options for NVIDIA RTX, Radeon RX 9000 and very wide screens.
- **Controls screen.** Change any key or button, for keyboard, mouse and controller.
- **Save tools.** Automatic backups, import from other installs, and export as a ZIP or folder.
- **No separate shader step.** Press Launch and the game starts. It gets smoother as you play.
- **Updates that leave the old version alone.** Each version keeps its own files, and your saves come with you.

## How to use

1. Download `Leila.V2.2.exe` from [Releases](https://github.com/tshadofr/Leila/releases/latest). Only get it there, and check its SHA-256 (see [Check your download](#check-your-download)).
2. Open Leila. In **Library**, choose **Add your build** and pick your game folder. An SSD works best.
3. Pick your PC, or skip that and keep the High preset.
4. Press **Launch**.

The first start is long and can stutter. That is normal and gets better as you play. Leila may also download a graphics update from Microsoft (about 35 MB) and, on RTX cards, the NVIDIA DLSS files (about 120 MB). Each is downloaded once.

## The launcher

One file, no installer. The left side has **Play**, **Library**, **Settings**, **Controls**, **Fixes** and **Help**. The top bar has the look of the launcher (Dark, Winter or High contrast), Ko-fi and Discord.

### Play

- **Launch** starts the game, and **Stop** or **Cancel** ends it. The launcher hides while you play and comes back after.
- **Quick settings:** preset with Undo, controls, upscaling, frame generation, fullscreen and mod menu. A star marks the recommended choice.
- **Common issues:** pick a problem and go straight to the answer.
- **Before you play:** short notes when the page file or the graphics driver's shader storage is too small. On NVIDIA cards, Leila can change the shader storage for you after Windows asks for permission.
- **If something goes wrong:** the error shows a first thing to try, with buttons for Check this PC, fixes, logs and Copy diagnostics.

### Library

- **Add your build,** play from the cover, open the game folder or change the build.
- **Install directory.** Move Leila's files to another drive. You can move everything, copy only your saves, use the saves already there, or add only the newer ones.
- **Prerequisites.** Shows if anything your PC needs is missing.
- **Community.** GitHub, X, Discord and credits.

### Settings

Every setting has one plain sentence and shows its recommended value. Settings are locked while the game runs, and changes count from the next start.

<details>
<summary><b>Preset & your PC</b></summary>

| Setting | What it does |
|---|---|
| Preset | Sets everything at once. See [Presets](#presets). |
| Undo | Brings back the setup you had before the last preset. |
| Pick your PC | Suggests settings from your PC. You can use what Leila found or choose yourself. |
| Focus | Performance, Balanced or Quality. |
| Your parts | Desktop or laptop, graphics card, processor, memory, page file size, and the drives that hold the game and Leila's files. |
| Back to my PC's settings | Returns to the settings suggested for your PC. |

</details>

<details>
<summary><b>Enhancements</b></summary>

All are off by default. The tab checks your graphics card and says why an option is not available. Ready-made choices: **Default**, **Best look on NVIDIA RTX**, **Best look on AMD** and **Custom**.

| Setting | Works on | What it does |
|---|---|---|
| Sharper ray-traced shadows | NVIDIA RTX with DLSS | Finer sun shadows and cleaner ray-traced light. Slows the game down. |
| Cleaner ray-traced light | NVIDIA RTX with DLSS | Removes grain from ray-traced light. The first start after turning it on takes longer. |
| Quicker camera turns | NVIDIA only | Moves the camera just before the picture shows, so turning feels quicker. Edges can bend a little. Needs an extra NVIDIA file that Leila does not include. |
| Cleaner reflections on Radeon | Radeon RX 9000 only | Removes grain from ray-traced reflections. Needs an extra AMD file that Leila does not include. |
| Softer screen edges | Screens wider than 16:9, on cards that support it | Saves work by softening the far sides while the centre stays sharp. Needs upscaling below Native. |

</details>

<details>
<summary><b>Display</b></summary>

| Setting | What it does |
|---|---|
| Console profile | Run the game as Series S or Series X. |
| Output resolution | My screen, 720p, 1080p, 1440p, 3440×1440, 5120×1440 or 4K. Starts at 1080p, or at My screen on very wide screens. |
| Brightness | How bright the picture is. 15 is normal. |
| Fullscreen | Fill the screen, or play in a window. |
| HDR | For HDR screens. Turn HDR on in Windows first. |
| HDR menu brightness | How bright menus and text are in HDR. Shown when HDR is on. |
| Stretch to fill | Stretches the picture to remove black bars, which changes its shape. |

</details>

<details>
<summary><b>Upscaling & frame generation</b></summary>

| Setting | What it does |
|---|---|
| Upscaler | Draws fewer pixels and rebuilds the full picture. Auto, DLSS (NVIDIA RTX), FSR (any card) or the game's own. Auto picks DLSS on RTX cards and FSR on others. |
| Upscaling quality | As tested, Native, Ultra Quality, Quality, Balanced, Performance or Ultra Performance. |
| DLSS version | Auto, J, K, L, M or Classic. NVIDIA RTX only. |
| Upscaler sharpness | Off up to 1.0. |
| Frame generation | Adds in-between frames for smoother motion. Controls still react at the normal speed. Starts on, with FSR at 2x. DLSS on RTX 30, 40 and 50 (experimental on RTX 30, with a community mod that Leila sets up), or FSR on any card. |
| Added frames | 2x, 3x or 4x with DLSS. 3x and 4x are experimental on RTX 30 and 40, and use a community mod that Leila sets up for you. FSR is always 2x. |
| Frame timing | Let NVIDIA or Leila time the added frames. RTX 40 and 50 only. |
| Keep menus out of added frames | Keeps menus and the on-screen display sharp. May lower FPS a little. |

</details>

<details>
<summary><b>Graphics</b></summary>

| Group | Setting | What it does |
|---|---|---|
| World detail | Detail distance | How far away things keep their full detail. |
| | Grass | How much grass and ground plants are drawn: Little, Console, More or Most. |
| | Small things far away | Show more, the console amount, or fewer. |
| | Decorations | How sharp road markings, posters and other painted details are. |
| | Texture sharpness | How crisp surfaces stay at an angle or far away. |
| | Texture detail | Full, one step lower or two steps lower. Lower saves graphics memory. |
| | Rounder trees | Rounder, more detailed trees up close. |
| | Damage | Shows damage on vehicles and objects. |
| Light | Ray-traced moving shadows | Ray-traced shadows for things that move. |
| | Sharp fog and light rays | Draws fog and light rays at full sharpness. Costs a lot of speed. |
| | Contact shadows | How finely small shadows are drawn where things touch: 1, 2 or 4. |
| Shadows | Long shadows | Shadows reach farther, most of all at sunrise and sunset. |
| | Smoke and fire shadows | Smoke and fire cast shadows. |
| | Coloured shadows | Shadows through coloured glass take on its colour. |
| Reflections | Water reflections | Low, Medium or High. |
| | Water reflects the screen | Water also mirrors what is on screen. |
| Finishing | Motion blur | Blurs fast movement. |
| | Motion blur strength | How strong that blur is. |
| | Sharpening | The game's own sharpening. Only used with the game's own upscaler. |
| | Sharpening strength | How strong that sharpening is. |

</details>

<details>
<summary><b>Performance</b></summary>

| Setting | What it does |
|---|---|
| FPS counter | Off, Small or Detailed. |
| Frame rate limit | No limit, 20, 30, 45, 60, 90 or 120. |
| Effect wait | How long a frame waits for a new effect to be ready. Off, or up to 16 ms. |
| Processor use | Fast, or Together to keep the game's main work on the same cores. |
| Texture memory | How much graphics memory textures may use. Auto, or 2000 to 6000 MB. |
| Recent texture memory | The most graphics memory used to keep textures you just passed. Auto, 128, 256 or 512 MB. |
| NVIDIA Reflex | Lowers the delay between your input and the picture. Off, On or Boost. NVIDIA only. |
| First-person view | See through the character's eyes on foot and in cars. F7 switches it in the game. Game version 1.0.2.1 only. |

</details>

<details>
<summary><b>Input & controller</b></summary>

| Setting | What it does |
|---|---|
| Mouse and keyboard | On, you can swap between keyboard and controller at any time. Off means controller only. |
| Button pictures | Auto, Keys, Xbox or PlayStation. |
| Mouse sensitivity | How fast the camera turns, from 0.25× to 3×. |
| Invert vertical look | Moving the mouse up looks down. |
| Adaptive triggers | Trigger resistance and light bar effects on a DualSense. |
| USB rumble | Fine rumble on a DualSense plugged in by cable. |
| Touchpad | Auto uses it for the map and swipes. Also Map only, Split (the right side opens the menu) and Off. |

</details>

<details>
<summary><b>Audio</b></summary>

| Setting | What it does |
|---|---|
| Room echo | The echo of rooms and streets. Turn it off only if sound stutters. |

</details>

<details>
<summary><b>Advanced</b></summary>

| Setting | What it does |
|---|---|
| Skip intro movie | Goes past the intro. |
| Extra DLSS details in the log | Helps us find a DLSS problem. |
| Stay open on very slow loads | Stops the game closing itself when loading takes very long. |
| Leila mod menu | F4 in the game. Turn it off to leave it out completely. |
| Discord status | Shows what you are doing in the game on your Discord profile. |
| Copy diagnostics | Copies your hardware, version, settings and latest error. Nothing is sent. |
| Install folder | Change or open the folder with Leila's files. |
| Logs folder | Change it, go back to the default, or open it. |
| Reset launcher options | Puts the launcher's options back to the start. |
| Version | The Leila and engine versions. |

</details>

**Share and back up** is explained under [Saves, backups and sharing](#saves-backups-and-sharing). **About Leila** shows the credits.

### Controls

- One tab for keyboard and mouse, one for controllers, with search.
- Change any action by pressing the new key or button, or pick it from a list.
- Give one action more than one key, unbind it, or reset one row or all of them.
- A warning shows when two actions share a key.
- Controllers have separate setups for Xbox, PlayStation and other pads, or for one exact controller.
- Swap the sticks or invert any stick direction.

## Presets

High is the default. Leila marks the one it suggests for your PC, but the choice is yours. If you change a single option you are on **Custom**.

| Preset | For | Gives up |
|---|---|---|
| **Low** | 4 GB of video memory or less, laptops without a separate graphics card, or less than 12 GB of memory | Some sharpness, texture detail, view distance, grass, reflections, and frame generation |
| **Medium** | About 6 GB of video memory, or bigger cards that need more speed | Some sharpness, some texture detail, and frame generation |
| **High (Series S)** | Most gaming PCs, with 8 GB of video memory and 16 GB of memory | Textures are one step lower so it fits 8 GB cards. Everything else is the full Series S picture. |
| **Ultra (Series X)** | RTX 40 or 50 class cards with 12 GB of video memory or more, and 32 GB of memory | Nothing. This is a full console picture. |
| **Slower processor** | Older or smaller processors, with 4 cores or fewer | Some view distance, grass, small objects far away, reflections, and any frame rate above 30 |

## PC checks

Press **Check this PC** on Play, Library or Help. Some checks have a button that fixes them.

<details>
<summary><b>Everything Leila checks</b></summary>

**Needed to play**

| Check | What it looks for |
|---|---|
| Game folder | Your game is there. |
| Windows 10 2004 or newer | Your Windows version. |
| DirectX 12 graphics card | A card and driver that can run the game. Button: Get driver. |
| Processor | Support for AVX2. |
| Microsoft Visual C++ Runtime | Installed. Button: Install. |
| Leila's files | Complete and not damaged. |

**Good to have**

| Check | What it looks for |
|---|---|
| Radeon RX 5000 card | Warns that these cards will probably not start the game. |
| Video memory | Enough for your settings. |
| Game storage | The kind of drive the game is on. An SSD is better. |
| Leila's folder | The kind of drive Leila's files are on. |
| Water-edge fix | Warns when this fix may use too much graphics memory. |
| 16 GB of memory | The least that is advised. |
| Recommended memory | 32 GB. |
| Free memory | Enough free right now, with the page file. |
| Page file | 24 GB or more on PCs that need it. Button: Open settings. |
| 20 GB of free space | Room for Leila's files. |
| NVIDIA DLSS files | Installed, on RTX cards. Button: Download. |

</details>

## Fixes

Only turn on a fix if you see its problem, and try one at a time. A fix counts from the next start. **Reset all fixes to recommended** puts everything back.

**Experimental** means it helps on some PCs, not all.

### Picture

| What you see | What it does | What it costs |
|---|---|---|
| **Blurry flickering** | Helps when the whole picture goes blurry for a moment. Turns off background blur. | Backgrounds stay sharp in close-ups and cutscenes. FPS may drop a little. |
| **Black cutscenes on Radeon RX 6000** (experimental, AMD only) | Brings back an effect that Leila skips on Radeon cards. | Can crash the game in a cutscene. Turn it off again if it does. |
| **Black or flickering car glass on Radeon built-in graphics** (experimental, AMD only) | For Radeon graphics built into the processor. | Do not use it on RX 9000 cards. |
| **Tearing in fullscreen** | Stops the picture splitting into two halves. | Can turn off G-Sync or FreeSync. |
| **Ghosting around menus with frame generation** (on by default) | Keeps menus and the on-screen display sharp when frames are added. | May lower FPS a little. |

### Water and lighting

| What you see | What it does | What it costs |
|---|---|---|
| **Specks or blue outlines on water** (experimental) | Cleans up stray dots and outlines on water. | The first start after turning it on takes longer. |
| **Coloured edges near water** (experimental) | For blue, purple or green edges where plants and rocks meet water at dusk or night. Mostly for cards under 10 GB. | May use more graphics memory. |
| **Green or red water edges** (experimental) | For colours bleeding at the waterline. Mostly for cards under 10 GB. | About 1.4 GB more graphics memory. |
| **Grainy water or strange lighting** (experimental) | Turns off Leila's own speed-ups for the picture. | Lower FPS, rooms may look too dark or too bright, and a much longer first start. |

### Stutter and speed

| What you see | What it does | What it costs |
|---|---|---|
| **Hitches right after loading** (experimental) | Smooths the first moments after loading. | More memory. |
| **Hitches when you come back to an area** (on by default) | Keeps effects you have already seen ready. | More memory. |
| **Hitches when things fade in** (experimental) | Gets the fade-in look of things ready early. | More memory. |
| **Stutter on some processors** (experimental) | Keeps the game's main work on the same cores. For some Ryzen X3D processors. | May lower FPS. |
| **Texture pop-in on slow drives** (experimental) | Keeps recent textures in memory. | Up to about 0.8 GB more memory. |
| **Stalls when Leila's files are on a hard disk** (experimental) | Stops extra texture writes to the disk. | More work for the processor. Leave it off on an SSD. |
| **Low graphics memory** (experimental) | Saves graphics memory on cards with 4 to 6 GB. | Nothing known. |
| **NVIDIA cards with Resizable BAR** (experimental, NVIDIA only) | Sends small pieces of data straight to the card. Does nothing when Resizable BAR is off. | A little graphics memory. |

### Starting the game

| What you see | What it does | What it costs |
|---|---|---|
| **Will not start on a card without ray tracing** (experimental) | Tries to start the game anyway. | Weaker lighting, and the game may stall or crash. |

### Other

| What you see | What it does | What it costs |
|---|---|---|
| **Missing DualSense trigger resistance** | Turns on trigger resistance when the controller is not found on its own. | Nothing known. |

## Common issues

| Problem | What to do |
|---|---|
| **The picture goes blurry for a moment** | Turn on the fix **Blurry flickering**. |
| **Grainy water or strange lighting** | Turn on the fix with the same name. FPS will be lower. |
| **Coloured edges or specks on water** | Try **Specks or blue outlines on water** first, then the ones below it. |
| **Low FPS** | Choose a lighter [preset](#presets). |
| **Long loading or stutter at first** | Normal the first time. It gets better as you play. |
| **Will not start, or crashes** | Press **Check this PC**. It shows if something is missing or memory is low. |
| **Black cutscenes on Radeon RX 6000** | Turn on the fix with the same name. It can crash the game. |

## Help

The launcher's Help page has these answers, with search.

<details>
<summary><b>Can my PC run Leila?</b></summary>

Press **Check this PC**. An SSD, 32 GB of memory and a recent DirectX 12 graphics card are recommended. 16 GB of memory can work.
</details>

<details>
<summary><b>How do I add my game?</b></summary>

In Library, choose **Add your build** and pick your game folder. An SSD with 30 to 40 GB free works best.
</details>

<details>
<summary><b>How do I update Leila?</b></summary>

Download the new version and open it. It keeps its own files, never touches an older version, and your saves come with you. The version is at the bottom of the left side.
</details>

<details>
<summary><b>Which preset should I pick?</b></summary>

High is the default and right for most gaming PCs. If the game runs slowly, pick a lighter one. Undo brings back your previous setup.
</details>

<details>
<summary><b>How do I turn on DLSS, FSR or frame generation?</b></summary>

Open **Settings → Upscaling & frame generation**. Auto picks DLSS on RTX cards and FSR on others.
</details>

<details>
<summary><b>Where are my saves? How do I move my progress?</b></summary>

**Settings → Share and back up** shows where they are. Close the game first, then find saves on this PC, or pick a ZIP or folder.
</details>

<details>
<summary><b>How do I use a controller or change keys?</b></summary>

Plug it in and play. Open **Controls** to change any key or button. To play with a controller only, turn off **Mouse and keyboard** in **Settings → Input & controller**.
</details>

<details>
<summary><b>Why is loading long or stuttery at first?</b></summary>

Leila gets the game's effects ready as you play. It can happen again after an update of Leila or your graphics driver, or after turning on some fixes. If it stays, try a lighter preset and keep the game on an SSD.
</details>

<details>
<summary><b>Why are textures missing, white or flickering?</b></summary>

Try a lighter preset, then restart. Make sure the game is on an SSD with free space. For coloured edges near water, look in Fixes.
</details>

<details>
<summary><b>What if the game will not start, crashes or shows a black screen?</b></summary>

Update your graphics driver, then press **Check this PC** and fix what it finds. Check the page file and free space. If you ask for help, use **Copy diagnostics** and read it over before you share it.
</details>

<details>
<summary><b>How do I change the page file?</b></summary>

The page file is drive space that Windows uses when memory is full. Press **Check this PC**, then **Open settings** next to Page file. Choose Advanced, then Change. Turn off the automatic setting, choose Custom size, type 24576 in both boxes, press Set, then OK. Restart Windows.
</details>

<details>
<summary><b>What does Windows error 225 mean?</b></summary>

Windows security blocked a file. Look in Protection history. Only use downloads from the official release page, and keep protection on.
</details>

<details>
<summary><b>Is Linux supported?</b></summary>

Leila is made for Windows. Other systems may work but are not supported.
</details>

## In the game

### Shortcuts

| Key | What it does |
|---|---|
| F1 | Opens and closes the settings menu. On a controller: View + Menu, or LB + RB + View. |
| F4 | Opens and closes the mod menu. |
| F5 | Keeps the on-foot keys active, even in a vehicle. Press again to go back. |
| F6 | Frees the mouse, or captures it again. |
| F7 | Switches first-person view. Game version 1.0.2.1 only. |
| F8 | Changes how the camera returns behind a vehicle, where the game version supports it. |
| [ and ] | Lowers or raises mouse sensitivity. |
| Alt + Enter | Switches between window and full screen. |

On game version 1.0.2.1 the pause menu also has rows for Leila's settings and for quitting the game.

### Settings menu (F1)

Move with the arrow keys, change tab with Q and E, choose with Enter, and go back with Esc. Space resets one row and F resets the tab. It also works with a controller. Leila's own text comes in eleven languages: English, German, Spanish, French, Italian, Polish, Brazilian Portuguese, Russian, Turkish, Simplified Chinese and Traditional Chinese.

Some options are set in the launcher and show as fixed here: resolution, frame-rate cap, upscaler, frame generation, texture detail, window mode and Reflex.

<details>
<summary><b>Display</b></summary>

| Option | What it does |
|---|---|
| FPS counter | Shows the frame rate while you play. |
| Counter layout | Normal or Detailed. |
| Console | Series S or Series X. The launcher sets this. |
| Window mode | Window or full screen. |
| Resolution | Size of the final picture. |
| Frame-rate cap | The highest frame rate. |
| Sync interval | How many screen refreshes each frame lasts. |
| Gamma | Brightness of the middle tones. |
| Exposure (EV) | Makes the finished picture brighter or darker. |
| Language | Language of Leila's own text. |
| Stretch to the window | Fills the window instead of showing bars. |
| Menu background transparency | How much of the game shows through the menu. |
| Interface text size | Small, Medium, Large or Extra large. |
| Export settings | Saves the menu's settings to one file you can share. |
| Import settings | Loads such a file. |
| Restart game | Closes the game and starts it again. |
| Quit game | Ends the game. |
| HUD placement (experimental) | Moves the radar towards the centre or edge on very wide screens. |
| HUD scale (experimental) | Size of the radar. |

</details>

<details>
<summary><b>Controls</b></summary>

| Option | What it does |
|---|---|
| Mouse sensitivity | How fast the camera turns. |
| Invert mouse Y axis | Turns up and down around. |
| Invert mouse wheel | The wheel scrolls the other way. |
| First-person view | See through the character's eyes. Game version 1.0.2.1 only. |
| Auto-center the camera when driving | The camera turns back behind the vehicle. |
| Keyboard driving | W and S are gas and brake. Needs a restart. |
| Input mode | Automatic, keyboard and mouse, or controller. |
| Button icons | Automatic, Xbox, PlayStation or keyboard. |
| DualSense adaptive triggers | Trigger resistance and trigger rumble. |
| DualSense trigger intensity | Strong, Medium, Weak or Off. |
| DualSense light bar | Follows the game, stays one colour (blue, red, amber, magenta or white), or off. |
| DualSense USB haptics | Fine rumble over a USB cable. |
| DualSense haptics gain | How strong that rumble is. |

</details>

<details>
<summary><b>Key bindings</b></summary>

- **Key layout:** Classic PC (the default), Modern PC or Custom.
- **Reset every key** puts all keys back to Classic PC.
- Every key can be changed, in sections for on foot, menus and camera, vehicles, aircraft and puzzles. Changes count at once.

</details>

<details>
<summary><b>HUD and stats</b></summary>

| Option | What it does |
|---|---|
| Start-up advice | Writes tips about your PC to the log at the start. |
| FPS counter at launch | Which counter shows when the game starts. |
| Panel corner | Which corner the counter sits in. |
| Panels size | 50% to 150%. |
| Panel background | How see-through the counter is. |
| Panel colour | Black, Plum, Graphite, Navy, Petrol, Forest green, Wine, Violet, Brown or Midnight blue. |
| Frame time and 1% low | Adds these to the normal counter. |

</details>

<details>
<summary><b>Memory</b></summary>

| Option | What it does |
|---|---|
| Streaming budget | Memory kept for textures and shapes. |
| VRAM limit | The most graphics memory Leila may use. |
| NVIDIA shader heap | More room for shaders in the NVIDIA driver, which helps avoid crashes. Windows asks for permission. |
| NVAPI CPU-Visible VRAM (CVV) | Sends data straight to the card. NVIDIA with Resizable BAR only. |

</details>

<details>
<summary><b>Upscaling</b></summary>

| Option | What it does |
|---|---|
| Upscaler | How the full picture is rebuilt. Some choices in the list need extra files that Leila does not include. |
| Render scale (title's) | The game's own render size, used when no upscaler is on. |
| Upscaler mode | From ultra performance to native. |
| Upscaler sharpening | How sharp the upscaled picture is. |
| FSR Ray Regeneration | Cleaner ray-traced reflections. Radeon RX 9000 only. |
| Ray Reconstruction | Cleaner ray-traced light. NVIDIA RTX only. |
| Ray Reconstruction model | Which NVIDIA model it uses. |
| RT quality (experimental) | A ready-made setup for sharper ray tracing. Needs DLSS. |
| RR reflection distance | Gives Ray Reconstruction the distance of reflections. |
| RR reactive mask | Uses the game's own mask for effects. |
| RR reflection history to 1 | Keeps only one past frame for reflections. |
| RR skip reflection blur (experimental) | Turns off the game's blur on reflections. |
| RT sampling resolution | Draws ray tracing with more pixels. Needs Ray Reconstruction. |
| Foveated rendering | Softens the sides of very wide screens and keeps the centre sharp. Only shown on supported wide screens. |
| Foveated rendering: sharp width | How much of the centre stays sharp. |
| Foveated rendering: transition | How gradual the change is. |
| Foveated rendering: edge shading | How soft the edges get. |
| Temporal anti-aliasing | Smooths jagged edges. |
| Texture detail | Full, or one or two steps lower. |
| Performance preset | Faster upscaling and lower textures in one step, with a way back. It cannot change options the launcher has fixed. |

For DLSS 5, which needs an NVIDIA file that Leila does not include: **DLSS 5 neural rendering**, **DLSS 5 intensity**, **DLSS 5 structure**, **DLSS 5 tone**, **DLSS 5 characters**, **DLSS 5 look** and **DLSS 5 auto mask**.

</details>

<details>
<summary><b>Frames</b></summary>

| Option | What it does |
|---|---|
| Frame generation | Adds in-between frames. Needs an upscaler. |
| Frame generator | Which method makes them. Some choices need extra files that Leila does not include. |
| Frame generation pacing | Who times the added DLSS frames. |
| MFG Unlocker | More added frames with DLSS on RTX cards. The launcher turns it on when needed. |
| NVIDIA Reflex | Less input delay. NVIDIA only. |
| AMD Anti-Lag 2 | Less input delay. Supported AMD cards only, and off while frame generation runs. |
| Frame warp (experimental) | Moves the picture towards your latest input just before it shows. |
| Frame warp strength | How strong that is. |
| Frame warp lead | How far ahead it looks. |
| Motion blur | Blurs fast movement. |
| Motion blur limit | The longest a blur can be. |
| Motion blur scale | How strong the blur is. |

</details>

<details>
<summary><b>Advanced graphics: Quality</b></summary>

The last four tabs hold the game's own finer options. The defaults are right for most people.

| Option | What it changes |
|---|---|
| Global illumination quality | Light bouncing into shaded places. |
| Lighting quality | Scene lighting. |
| Mirror quality | Mirrors. |
| Reflection quality | Reflections. |
| Screen-space samples | Fine reflections and contact shading. |
| Ray-tracing structure quality | Detail that ray tracing works from. |
| Particle quality | Smoke, sparks and dust. |
| Subsurface scattering | Light inside skin. |
| Light through thin surfaces | Light through leaves and cloth. |
| Tessellation | Rounder shapes. |
| Tree quality | Trees. |
| Tree tessellation | Rounder trees. |
| Imposter quality | Flat stand-ins for far things. |
| Decal quality | Marks and dirt on surfaces. |
| Deep surface quality | Mud, sand and snow. |
| Parallax occlusion quality | Depth in flat surfaces such as brick. |
| Fur display quality | Fur. |
| Hair simulation quality | How hair moves. |
| Hair memory budget | Memory for hair. |
| Damage models | Damage on vehicles and objects. |
| High-detail vehicles | How many vehicles are in high detail at once. |
| Lens flare resolution shift | Sharpness of lens flares. |
| Time-of-day quality | Effects that follow the time of day. |
| Map multisampling | Smooth edges on the map. |
| Variable-rate shading | Less work on parts of the picture. |
| Asynchronous compute | Lets the card do two kinds of work at once. |
| Transfer queues | A separate path for copying data. |

**Desired frame rate**, **Graphics quality preset**, **Sharpening strength (adv.)** and **Texture quality** (under Textures) are also in the list. Use **Frame-rate cap**, the launcher's presets, **Upscaler sharpening** and **Texture detail** instead.

</details>

<details>
<summary><b>Advanced graphics: Shadows</b></summary>

| Option | What it changes |
|---|---|
| Sun shadow quality | Shadows from the sun. |
| Sun screen-space shadows | Fine contact shadows from the sun. |
| Local shadow quality | Shadows from lamps and other near lights. |
| Height-map shadow quality | Large, far shadows of the land. |
| Ray-traced sun shadows | Ray tracing for the sun. |
| Ray-traced local shadows | Ray tracing for near lights. |
| Ray-traced distant lights | Ray tracing for far lights. |
| Ray-traced moving shadows | Ray tracing for things that move. |
| See-through shadow quality | Shadows of leaves and other see-through things. |
| Tinted see-through shadows | Colour in those shadows. |
| Grass shadows | Shadows of grass. |
| Long shadows | Longer shadows when the sun is low. |
| Particle shadows | Shadows of smoke and other particles. |
| Soft shadows | Softer shadow edges. |

</details>

<details>
<summary><b>Advanced graphics: Textures</b></summary>

| Option | What it changes |
|---|---|
| Texture level bias | Below zero is sharper, above zero is softer. |
| Texture streaming quality | How textures load. |
| Texture upgrades a frame | How many textures get sharper in one frame. |
| Decoration texture shift | Texture size of surface details. |
| People texture limit | Highest texture quality of people. |
| People props texture limit | Highest texture quality of what people carry. |
| Vehicle texture limit | Highest texture quality of vehicles. |
| Weapon texture limit | Highest texture quality of weapons. |
| Vehicle detail bias | How detailed vehicles are. |
| Object detail distance | How far objects keep their detail. |
| Grass detail distance | How far grass keeps its detail. |
| Small object cull size | How small a thing must be before it is not drawn. |

How far textures stay sharp, for each kind: **Texture distance, all**; **Texture distance, high mat.**; **Texture distance, medium mat.**; **Texture distance, low mat.**; **Texture distance, buildings**; **Texture distance, objects**; **Texture distance, HD models**; **Texture distance, lone HD**; **Texture distance, distant**; **Texture distance, far 1**; **Texture distance, far 2**; **Texture distance, far 3**; **Texture distance, far 4**.

</details>

<details>
<summary><b>Advanced graphics: Water and volumetrics</b></summary>

| Option | What it changes |
|---|---|
| Water quality | Water as a whole. |
| Water lighting quality | Light on water. |
| Water reflection width | Width of the water reflection. |
| Water reflection height | Height of the water reflection. |
| Water screen-space reflection | Water mirrors what is on screen. |
| Water simulation quality | How water moves. |
| Water wave simulation | Small waves. |
| Water tessellation | Finer water surface. |
| Volumetrics quality | Fog and light rays. |
| Volumetric lighting quality | Light inside fog. |
| Volumetric full resolution | Fog and light rays in finer detail. |

</details>

### Mod menu (F4)

Works with keyboard, mouse and controller. Turn it off in the launcher and it is left out completely.

| Page | What is in it |
|---|---|
| **Player** | Heal and armour, Wanted level (0 to 5), Clear wanted level, Never wanted |
| **World** | Hour, Sunrise, Noon, Sunset, Midnight, Freeze time, Weather (Extra sunny, Clear, Clouds, Overcast, Foggy, Rain, Thunder, Smog or Windy), Freeze weather, Normal weather |
| **Info** | Position, Time, Weather, Wanted level, Frame rate |
| **Music** | Plays the game's music, with groups, search, and names you can give each song |
| **FPS counter** | FPS counter on or off, Layout (Normal or Detailed) |

### FPS counter

- **Normal** shows the frame rate and a graph, with frame time and 1% low if you want them.
- **Detailed** adds 1% and 0.1% lows, the longest frame, how busy the card is and how memory is used.
- Turn it on in the launcher, the settings menu or the mod menu.

### Discord status

Shows on your Discord profile if you are in a menu, exploring, driving or flying, with the area, weather, time and wanted level. It is on by default and can be turned off in the launcher. It only talks to the Discord app on your PC. The weather, time and wanted level need the mod menu to be on.

### Mods folder

Leila loads `.dll` and `.asi` mods from a folder named `mods` in `%LOCALAPPDATA%\Leila`. Only use mods you trust, because they run as programs on your PC.

## Keyboard, mouse and controllers

### Default keys

This is the Classic PC layout. Click in the game to capture the mouse.

<details>
<summary><b>On foot and in menus</b></summary>

| Action | Key |
|---|---|
| Move | W A S D |
| Look | Mouse |
| Shoot | Left mouse button or X |
| Aim | Right mouse button or Z |
| Jump, climb, confirm | Space |
| Sprint | Shift |
| Walk (hold) | G |
| Crouch, back | Ctrl |
| Melee | B |
| Enter a vehicle, interact | F or E |
| Weapon wheel (hold) | Tab |
| Change weapon | Mouse wheel |
| Cover, next panel | Q or middle mouse button |
| Look behind | C |
| Focus | Caps Lock |
| Phone | T or Up |
| D-pad | Arrow keys |
| Camera, view | V or M |
| Pause | Esc or P |
| Confirm, cancel | Enter, Backspace |
| Mouse as right stick (hold) | Alt |

</details>

<details>
<summary><b>Vehicles</b></summary>

| Action | Key |
|---|---|
| Steer | A and D |
| Gas, brake | Left and right mouse button, or W and S with Keyboard driving on |
| Handbrake | Space |
| Horn | G |
| Radio, vehicle menu | Q |
| Headlights | H |

</details>

<details>
<summary><b>Aircraft</b></summary>

| Action | Key |
|---|---|
| Throttle up, down | W and S, or Num + and Num - |
| Turn left, right | A and D, or Num 7 and Num 9 |
| Nose down, up | I and K, or Num 8 and Num 5 |
| Roll left, right | J and L, or Num 4 and Num 6 |
| Fire | Space or Num 0 |
| Landing gear | G |

</details>

<details>
<summary><b>Puzzles</b></summary>

| Action | Key |
|---|---|
| Drag with the right stick (hold) | R or mouse button 5 |
| Drag with the left stick (hold) | Mouse button 4 |

</details>

The launcher's Controls screen can also give the map, a second melee and a second pause their own keys.

### Controllers

- **Xbox controllers,** and other pads that Windows sees as an Xbox controller.
- **Nintendo Switch Pro, 8BitDo and other USB or Bluetooth pads.** If a pad is not recognised, set up its buttons in **Controls**.
- **DualSense, DualSense Edge and DualShock 4,** by USB or Bluetooth, with nothing else to install.
- **DualSense extras:** adaptive triggers, light bar, and fine rumble by USB cable.
- **Touchpad:** drag to move the map, pinch to zoom, and swipe for the D-pad.
- **Flydigi Apex 4:** the game's trigger effects.
- **Up to four pads,** and you can plug one in while playing.
- **Button pictures** follow the pad in your hands.
- If a PlayStation pad acts strangely, close Steam or other programs that take over the pad.

## Saves, backups and sharing

Everything is in **Settings → Share and back up**. Close the game first.

- **Your saves come with you.** Leila can bring saves and settings from an older version. The originals are not changed.
- **Automatic backups.** Saves are backed up at every start if they changed, and before every import. The newest 30 are kept, and you can restore any of them.
- **Back up now** at any time.
- **Saves out:** export as a ZIP or as a folder.
- **Saves in:** find saves on this PC, pick a ZIP or folder, or drag one in. Choose single slots, see which copy is newer, or replace all your saves.
- **Launcher profile:** export and import all launcher settings as one file.
- **In-game settings:** export and import them as one file. Folders and anything tied to your PC are left out.

## Requirements

- Windows 10 (version 2004 or newer) or Windows 11, 64-bit
- A processor with AVX2
- A DirectX 12 graphics card with ray tracing, 8 GB of video memory for the High preset, and a recent driver. The Low preset is for cards with 4 GB.
- 16 GB of memory. 32 GB is recommended.
- A page file of 24 GB or more on PCs with 16 GB of memory
- An SSD, with 30 to 40 GB free

Radeon RX 5000 and older cards will probably not start the game. A card without ray tracing can only be tried with the fix [Will not start on a card without ray tracing](#starting-the-game).

## Check your download

Each release's notes give the SHA-256 of its exe. In PowerShell, in the folder you downloaded it to:

```powershell
Get-FileHash .\Leila.V2.2.exe -Algorithm SHA256
```

If the hash is not the one in the release notes, do not run the file. Leila is only released here.

## Building

Only needed if you build Leila yourself. Players just download `Leila.V2.2.exe`.

You need Windows, Git, [Rust](https://rustup.rs), [Node.js](https://nodejs.org) 20.19 or newer, and the Visual Studio Build Tools with "Desktop development with C++" and a Windows SDK.

```powershell
git clone https://github.com/tshadofr/Leila
cd Leila
powershell -ExecutionPolicy Bypass -File build.ps1
```

`build.ps1` builds the engine from [`Engine`](Engine), gets the Direct3D 12 files from Microsoft, and packs both into the launcher from [`Launcher`](Launcher).

The exe ends up in `Launcher\src-tauri\target\release\leila.exe`. Its SHA-256 will not match the released one, because every build is a little different.

A few files in the released exe are not in this repository: some ready-made shaders, and the files from AMD (for FSR) and SDL (for Switch Pro and 8BitDo pads). To add the AMD and SDL files to your build, make a folder named `extras` next to `build.ps1`, with `SDL3.dll` in it and AMD's FidelityFX loader, upscaler and frame generation files in `extras\amd`.

## Credits

**Founder:** tshado

**Developers:** miz, ysaak, ribbon

Built on Base L.

## Community

- Discord: https://discord.gg/5TTPDJ26z
- X: https://x.com/tshadofx
- GitHub: https://github.com/tshadofr/Leila
- Support the project: https://ko-fi.com/tshado

Found a bug? Tell us on Discord what happened, your Leila version, and what **Copy diagnostics** gives you. Read it over before you share it.

## Licence

GNU General Public License v3.0. See [`LICENSE`](LICENSE). Work from other projects is listed with its licence in [`NOTICES.txt`](Docs/licenses/NOTICES.txt). NVIDIA DLSS, AMD FidelityFX and the Microsoft Direct3D 12 Agility SDK have their own licences.

## Disclaimer

Leila does not provide any game files, and is not affiliated with or endorsed by the game's publisher.
