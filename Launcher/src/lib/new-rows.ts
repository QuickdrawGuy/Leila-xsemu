export type NewRow = { row: string; tab: string; text: string; name?: string };

export const NEW_ROWS: NewRow[] = [
  { row: "Added frames", tab: "upscale", text: "Pick 2x to 6x for every kind, with a table that shows what your card can do." },
  { row: "Frame generation", tab: "upscale", text: "Intel XeSS and Leila's own MVFG next to DLSS and FSR." },
  { row: "FSR 4x (experimental)", tab: "upscale", text: "AMD FSR with three added frames, on every card." },
  { row: "Even spacing of added frames", tab: "upscale", text: "Spreads added frames evenly at 4x to 6x. Experimental." },
  { row: "DLSS 5 (neural rendering)", tab: "upscale", text: "NVIDIA's model redraws light and surfaces. Needs a file from NVIDIA." },
  { row: "Performance preset", tab: "preset", name: "PS5 Pro preset", text: "A preset close to the PS5 Pro picture." },
  { row: "Texture detail", tab: "graphics", name: "Full up close", text: "Full texture detail in front of you, less memory farther away." },
  { row: "Resizable BAR / direct card memory", tab: "performance", text: "The processor writes straight into the card's memory, and the row shows which way your PC uses." },
  { row: "Lighter drawing of the world", tab: "performance", text: "Prepares only the shapes you can see." },
  { row: "Graphics card", tab: "performance", text: "Pick the card on PCs with more than one." },
  { row: "Fit to my processor (experimental)", tab: "performance", text: "For processors with few fast cores." },
  { row: "Native drawing (experimental)", tab: "performance", text: "A more direct way to draw. Off unless you turn it on." },
  { row: "Uploads straight to the card (experimental)", tab: "performance", text: "One of ten speed parts you can try." },
  { row: "Compare a speed part", tab: "engine", text: "See what a speed part does on your own PC." },
  { row: "Frame rate limit", tab: "performance", text: "More steps, now up to 300." },
  { row: "Aspect ratio", tab: "display", text: "Pick the shape of your screen, with more wide sizes." },
  { row: "Keyboard and mouse", tab: "input", text: "Turn it off to play with a controller only." },
  { row: "Controller speaker", tab: "input", text: "Phone calls come out of the DualSense." },
  { row: "Lights on other controllers", tab: "input", text: "Colours on controllers with their own lights." },
  { row: "Save photos to Pictures", tab: "display", text: "Your Photo Mode pictures as PNG files." },
  { row: "Shader progress bar", tab: "engine", text: "Hide the bar after the first start." },
  { row: "Pack logs for support", tab: "engine", text: "One button makes one file for support." },
];

export const EASIER_ROWS: NewRow[] = [
  { row: "NVIDIA Reflex 2 (Frame Warp)", tab: "performance", text: "Camera turns reach the screen sooner. Experimental." },
  { row: "DLSS Ray Reconstruction", tab: "enhancements", text: "Cleaner reflections and light on RTX cards." },
  { row: "Full-detail reflections (max ray tracing)", tab: "enhancements", text: "The sharpest reflections. Costs a lot of speed." },
  { row: "16x texture filtering", tab: "graphics", text: "Roads and walls stay sharp farther away." },
  { row: "Sharp textures at speed", tab: "graphics", text: "Textures stay sharp while you drive fast." },
  { row: "Steadier light", tab: "graphics", text: "Dark corners stop pulsing." },
  { row: "Leaf-shaped tree shadows", tab: "graphics", text: "Far trees cast the shadow of their leaves." },
  { row: "Reflections on glass", tab: "graphics", text: "Less blocky windows." },
  { row: "Real rain", tab: "graphics", text: "Rain falls and streets get wet." },
  { row: "Changing weather", tab: "graphics", text: "Rain, storms and fog come back as days pass." },
];
