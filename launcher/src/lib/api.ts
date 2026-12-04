import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Graphics = {
  detailDistance: number;
  grass: number;
  smallObjects: number;
  decorations: number;
  textureSharpness: number;
  fog: string;
  longShadows: boolean;
  particleShadows: boolean;
  tintedShadows: boolean;
  ambientOcclusion: number;
  waterReflections: string;
  screenReflections: boolean;
  motionBlur: boolean;
  motionBlurStrength: number;
  sharpen: boolean;
  sharpenStrength: number;
  fsrSharpness: number;
  treeTessellation: boolean;
  damageModels: boolean;
  gamma: number;
};

export type Options = {
  preset: string;
  console: string;
  resolution: string;
  dlss: string;
  frameGen: string;
  frameGenX: number;
  fpsCap: number;
  waterLight: boolean;
  ambient: number;
  watchdogOff: boolean;
  profileRun: boolean;
  modMenu: boolean;
  rayTracing: boolean;
  fullscreen: boolean;
  mouseKeyboard: boolean;
  englishKeyboard: boolean;
  starterPipelines: boolean | null;
  graphics: Graphics;
};

export type Config = {
  gameDir: string | null;
  installDir: string;
  options: Options;
  preloaded: string | null;
  starterDone: string | null;
};

export type View = {
  config: Config;
  engineBundled: boolean;
  engineReady: boolean;
  engineVersion: string | null;
  shadersReady: boolean;
  dlssReady: boolean;
  busy: boolean;
  settingsFound: boolean;
  appVersion: string;
};


export type Gpu = { name: string; vramMb: number; vendor: string };

export type Report = {
  specs: { cpu: string; threads: number; ramMb: number; gpu: Gpu | null; os: string; osBuild: number };
  estimate: {
    score: number;
    label: string;
    fps: string;
    basis: string;
    measured: { median: number; low: number; high: number; samples: number; when: number } | null;
    references: { pc: string; fps: string }[];
    preset: string;
    console: string;
    dlss: string;
    notes: string[];
  };
};

export type Check = { id: string; name: string; ok: boolean; required: boolean; detail: string; fix: string | null };

export type Progress = { stage: string; label: string; detail: string; current: number; total: number };

export type Status = { state: "idle" | "preparing" | "running" | "error"; message: string };

export const api = {
  state: () => invoke<View>("state"),
  setGameDir: (path: string) => invoke<View>("set_game_dir", { path }),
  setInstallDir: (path: string) => invoke<View>("set_install_dir", { path }),
  saveOptions: (options: Options) => invoke<View>("save_options", { options }),
  preset: (name: string) => invoke<Graphics>("preset", { name }),
  recommended: () => invoke<Options>("recommended"),
  report: () => invoke<Report>("system_report"),
  prerequisites: () => invoke<Check[]>("prerequisites"),
  fix: (id: string) => invoke<void>("fix", { id }),
  launch: () => invoke<void>("launch"),
  buildShaders: () => invoke<void>("build_shaders"),
  stop: () => invoke<void>("stop"),
  preloadAgain: () => invoke<View>("preload_again"),
  openFolder: (which: string) => invoke<void>("open_folder", { which }),
};

export const onProgress = (f: (p: Progress) => void) => listen<Progress>("progress", (e) => f(e.payload));
export const onStatus = (f: (s: Status) => void) => listen<Status>("status", (e) => f(e.payload));
