export const best = {
  title: "Best for this PC",
  undo: "Undo",
  recommended: "Recommended",
  wishes: [
    { id: "smoother", label: "Performance", line: "Smoother, softer picture" },
    { id: "balanced", label: "Balanced", line: "The best mix for your PC" },
    { id: "best-picture", label: "Better picture", line: "Looks first, fewer frames" },
  ],
  first: {
    title: "What matters most to you?",
    later: "You can change this any time on the Play page.",
  },
  own: "You changed some settings yourself. Pick one to go back to a setup made for this PC.",
  ran: { ask: "How did it run?", slow: "Too slow", good: "Good", nicer: "Could look better", changed: "Changed for you" },
} as const;

export const mine = {
  title: "My settings",
  hint: "Brings back the last settings you made yourself. Your controls, sound and brightness stay as they are now.",
  text: "You changed these settings yourself. Leila keeps them as My settings, so one click brings them back.",
  ask: "Replace your own settings?",
  use: "Use",
  stay: "Keep my settings",
} as const;

export const fit = {
  title: "Fits your card",
  lights: {
    fits: ["Should fit your card", "The settings you picked should fit into your graphics card's memory."],
    tight: ["May be tight on your card", "This may only just fit. After a long game textures can get blurry or the game can stutter."],
    over: ["Probably too much for your card", "This probably needs more video memory than your card has. The game can become very slow."],
    least: ["As light as it gets", "Your card is small for this game, and these are its lightest settings. Textures can take a moment to get sharp."],
  },
  would: "What would change",
  act: "Use settings that fit",
  heavy: { tight: "Uses much of your card's memory.", over: "Part of what may be too much for your card's memory." },
} as const;

export const important = {
  title: "Ready for your PC",
  upscaler: ["Upscaler", "Draws a smaller picture and sharpens it to your screen. Auto picks the one for your card."],
  frames: ["Frame generation", "Adds in-between frames for smoother motion. Controls still react at the normal speed."],
  count: ["Added frames", "How many frames you see for each real one."],
  fsr4: "Three added frames for each real one, the smoothest FSR can do. Experimental, moving edges can flicker.",
  dlss5: ["DLSS 5 (neural rendering)", "Redraws light and surfaces, so the game looks different. Costs a lot of speed. NVIDIA supports it on RTX 50 cards only."],
  on: "On",
  off: "Off",
  bar: {
    on: ["Resizable BAR is on", "Leila uses it by itself. Nothing to do."],
    "on-unused": ["Resizable BAR is on", "Leila does not use it, because you turned that off in its row."],
    "on-new": ["Resizable BAR is on", "Leila uses it in the new way, because you picked that in its row. It is experimental."],
    "on-needs-windows": ["Resizable BAR is on", "Leila can use it from Windows 11 24H2 on. Until then Leila uses its own way instead."],
    "on-needs-driver": ["Resizable BAR is on", "Your graphics driver does not let games use it yet. A newer driver may change that. Leila uses its own way instead."],
    off: ["Resizable BAR is off", "Your graphics card can use it. You turn it on in the PC's BIOS, not in Leila. It is optional, and the game runs without it."],
    "off-kept": ["Resizable BAR is off", "That is fine. Leila uses its own way instead."],
    "off-needs-windows": ["Resizable BAR is off", "Leila could only use it from Windows 11 24H2 on, so there is nothing to do now."],
    "not-this-card": ["Resizable BAR is not available for this card", "Leila uses its own way instead. Nothing to do."],
    "not-this-pc": ["Resizable BAR is not available on this PC", "Leila uses its own way instead. Nothing to do."],
  },
  own: ["Leila uses its own way instead.", "Leila uses the usual way instead."],
  how: {
    open: "How to turn it on",
    close: "Hide the steps",
    steps: [
      "Restart the PC and press Del or F2 while it starts, until the BIOS opens. The key can be another one on your PC.",
      "Turn on Above 4G Decoding first, then Resizable BAR. It can also be called Re-Size BAR or Smart Access Memory.",
      "Save, leave the BIOS and start Leila again. This line then says that it is on.",
    ],
    note: "No such option? Then this PC does not offer it, and that is fine. If your drive is encrypted with BitLocker, have your recovery key ready before you change the BIOS. Leave everything else there as it is.",
    keep: "Leave it off",
  },
  setting: "Show setting",
  driver: ["Your graphics driver is too old", "Your card can do what the game needs, but this driver cannot. Install the newest one before you play.", "Get driver"],
  dlss: ["NVIDIA DLSS files are missing", "You picked DLSS. Leila gets the files when you press Launch, or you can get them now.", "Download"],
  warp: ["NVIDIA Reflex 2 needs a file", "It is on, but NVIDIA's file was not found on this PC. The row shows where to get it.", "Show setting"],
  runtime: ["A Windows part is missing", "Install"],
  space: ["Little free space", "Leila needs about 20 GB for its own files.", "Leila's folder"],
  page: ["Page file needs a look", "Open settings"],
  commit: ["Little free memory", "Check this PC"],
  ram: ["Little memory in this PC", "See presets"],
  fine: ["Memory, page file and free space are fine", "Nothing to do."],
  busy: "Working…",
  fresh: "Worth a look",
  links: [
    { label: "Reflex 2", tab: "performance", row: "NVIDIA Reflex 2 (Frame Warp)" },
    { label: "Graphics presets", tab: "preset" },
  ],
} as const;
