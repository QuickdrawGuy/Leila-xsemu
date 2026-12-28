import { enhancements } from "../i18n/en";

export const SETTING_TABS = [
  { id: "new", name: "New in this update" },
  { id: "preset", name: "Preset & your PC" },
  { id: "enhancements", name: enhancements.title },
  { id: "display", name: "Display" },
  { id: "upscale", name: "Upscaling & frame generation" },
  { id: "graphics", name: "Graphics" },
  { id: "performance", name: "Performance" },
  { id: "input", name: "Input & controller" },
  { id: "audio", name: "Audio" },
  { id: "engine", name: "Advanced" },
  { id: "share", name: "Share and back up" },
  { id: "about", name: "About Leila" },
] as const;
