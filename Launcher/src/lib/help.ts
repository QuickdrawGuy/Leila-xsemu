export const HELP: { id: string; title: string; text: string }[] = [
  {
    id: "can-run",
    title: "Can my PC run Leila?",
    text: "Press Check this PC. An SSD, 32 GB of memory and a recent DirectX 12 graphics card are best. 16 GB of memory can work. Settings → Preset & your PC suggests a preset for your PC.",
  },
  {
    id: "add-game",
    title: "How do I add my game?",
    text: "In Library, choose Add your build and pick the folder with game_scarlett_master.exe. An SSD with 30–40 GB free works best. Leila does not provide any game files.",
  },
  {
    id: "update",
    title: "How do I update Leila?",
    text: "The version shows at the bottom of the left rail. A new version keeps its own files and never touches an older one, and your saves come with you. News is under Library → Community.",
  },
  {
    id: "which-preset",
    title: "Which preset should I pick?",
    text: "Quality shows the world of the Series S and suits most cards with 8 GB of video memory or more. Quality Light looks close to it and leaves 8 GB cards more room, and there are presets for 6 GB and 4 GB cards. For more speed try More FPS, High FPS or Max FPS. Maximum is only for the strongest PCs. Each preset says what it is best for and what it gives up. Leila marks the one it suggests for your PC, but the choice is yours. Undo brings back your previous setup.",
  },
  {
    id: "upscaling",
    title: "How do I turn on DLSS, FSR or frame generation?",
    text: "Open Settings → Upscaling & frame generation. Auto picks DLSS on NVIDIA RTX cards and FSR on others. Frame generation adds in-between frames for smoother motion, and you can pick DLSS, FSR, XeSS or MVFG for it. Turn off other programs or driver options that add frames. Controls still react at the normal speed. A new setup starts with it on, except on cards with 4 or 6 GB, with little memory or with shared graphics memory.",
  },
  {
    id: "anisotropic",
    title: "How do I turn on anisotropic filtering (16x)?",
    text: "Open Settings → Graphics and find 16x texture filtering under Textures. It keeps roads, pavements and walls sharp farther away with 16x anisotropic filtering and costs a little speed. The Maximum preset already uses it. If you change it, Leila shows your preset as Custom.",
  },
  {
    id: "saves",
    title: "Where are my saves? How do I move my progress?",
    text: "Settings → Share and back up shows where your saves are. Close the game first. Find saves on this PC lists other installs it can copy from, or you can pick a ZIP or folder. Your saves are backed up before every import and every start.",
  },
  {
    id: "controls",
    title: "How do I use a controller or change keys?",
    text: "In Settings → Input & controller, turn off Keyboard and mouse to play with a controller only, and choose which button pictures to show. Open Controls in the left rail to change any key or button.",
  },
  {
    id: "first-start",
    title: "Why is loading long or stuttery at first?",
    text: "Leila gets the game's effects ready as you play. Long loading and stutter are normal the first time and get better as you play. It can happen again after you update Leila or your graphics driver, or after you turn on some fixes. If it stays, try a lighter preset and keep the game on an SSD.",
  },
  {
    id: "textures",
    title: "Why are textures missing, white or flickering?",
    text: "Try a lighter preset, then restart. Make sure the game is on an SSD with free space. For coloured edges near water, look in Fixes.",
  },
  {
    id: "crash",
    title: "What if the game will not start, crashes or shows a black screen?",
    text: "Update your graphics driver, then press Check this PC and fix anything it finds. Check the page file and free space on your drives. Copy diagnostics and look them over before sharing them.",
  },
  {
    id: "page-file",
    title: "How do I change the page file?",
    text: "The page file is space on your drive that Windows uses when memory is full. The game needs it. Press Check this PC, then Open settings next to Page file. Choose Advanced, then Change. Turn off the automatic setting, choose Custom size, enter 24576 in both boxes, press Set, then OK. Restart Windows after.",
  },
  {
    id: "blocked",
    title: "What does Windows error 225 mean?",
    text: "Windows security blocked a file. Look in Protection history and only use downloads from the official release page. Keep protection on.",
  },
  {
    id: "linux",
    title: "Is Linux supported?",
    text: "Leila is made for Windows. Other systems may work but are not supported.",
  },
];
