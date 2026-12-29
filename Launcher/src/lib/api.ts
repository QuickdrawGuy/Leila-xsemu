import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { enhancements } from "../i18n/en";

export type Feature = keyof typeof enhancements.features;
export type EnhancementPreset = keyof typeof enhancements.presets;
export type EnhancementChange = { preset: EnhancementPreset } | { toggle: [Feature, boolean] };
export type EnhancementPanel = {
  enabled: Feature[];
  blocked: Partial<Record<Feature, keyof typeof enhancements.reasons>>;
  presets: Partial<Record<EnhancementPreset, Feature[]>>;
  current: EnhancementPreset | null;
};

export type WarpFile = { file: string | null; good: boolean; chosen: boolean };

export type Family = "xbox" | "playstation" | "generic";
export type InputDevice = {
  family: Family;
  name: string;
  backend: string;
  vid: string | null;
  pid: string | null;
  button_count: number;
  axis_count: number;
  hat_count: number;
};
export type Captured = {
  source: string;
  kind: "key" | "mouse_button" | "button" | "axis" | "trigger" | "hat";
  vk?: number;
  device?: InputDevice;
  direction?: "positive" | "negative" | null;
};
export type PadAction = { id: string; kind: "axis" | "button" | "trigger"; playstation_label: string };
export type ControlPanel = {
  keyboard_actions: { id: string; label: string }[];
  pad_actions: PadAction[];
  controls_file: string;
  keyboard: Record<string, string>;
  profiles: Record<string, Record<string, string>>;
  warning: string | null;
  controller_warning: string | null;
};
export type ControlEdit =
  | { kind: "keyboard"; id: string; value: string | null }
  | { kind: "controller"; family: Family; device: string | null; raw: boolean; bindings: Record<string, string | null> }
  | { kind: "reset" };

export type Graphics = {
  detailDistance: number;
  grass: number;
  smallObjects: number;
  decorations: number;
  textureSharpness: number;
  fog: string;
  fullVolumetrics: boolean;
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
  levels?: Record<string, string>;
  extras?: string[];
};

export type Options = {
  preset: string;
  console: string;
  resolution: string;
  upscaler: string;
  dlss: string;
  dlssModel: string;
  frameGen: string;
  frameGenX: number;
  framePacing: string;
  fpsCap: number;
  textureDetail: number;
  textureAuto: boolean;
  textureNear: boolean;
  sharpening: number;
  reflex: string;
  watchdogOff: boolean;
  modMenu: boolean;
  discord: boolean;
  rtShadows: boolean;
  fullscreen: boolean;
  hdr: boolean;
  mouseKeyboard: boolean;
  fixes: Record<string, boolean>;
  overlay: string;
  prompts: string;
  triggers: string;
  haptics: string;
  touchpad: string;
  mouseSensitivity: number;
  invertMouse: boolean;
  reverb: boolean;
  pipelineWait: number;
  cpuThreads: number;
  streamBudgetMb: number | null;
  skipIntro: boolean;
  keptMipsMb: number | null;
  hudless: boolean;
  fsrMulti: boolean;
  evenSteps: boolean;
  paperWhite: number;
  stretch: boolean;
  dlssLog: boolean;
  graphics: Graphics;
};

export type Theme = "dark" | "winter" | "contrast";

export type Config = {
  theme: Theme;
  language: string;
  myPc: Pc | null;
  showPicker: boolean;
  askWish: boolean;
  gameDir: string | null;
  installDir: string;
  options: Options;
  dismissed: string[];
  offerImport: boolean;
  logsFolder: string | null;
};

export type Focus = "performance" | "balanced" | "quality";
export type Storage = "nvme" | "sata" | "hdd" | "unknown";
export type Pc = {
  focus: Focus;
  laptop: boolean;
  lowPower: boolean;
  gpu: string;
  vram: number;
  cpu: string;
  ram: number;
  avx2: boolean;
  avx512?: boolean;
  weakCpu: boolean;
  smallPageFile?: boolean;
  integrated: boolean;
  shared?: boolean;
  storage: Storage;
  cacheStorage: Storage;
  legacy?: boolean;
  noBarriers?: boolean;
  handheld?: boolean;
};
export type PcCard = { group: string; name: string; vendor: string; laptop: boolean; vram: number; shared?: boolean };
export type Picker = {
  detected: Pc;
  cards: PcCard[];
  cpu: { id: string; title: string }[];
  memory: { gb: number }[];
};
export type Plan = { tier: string; options: Options; advice: string[] };

export type Mode = { up: "off" | "fsr" | "dlss" | "xess"; kind: string; times: number | null; pending: boolean; why: "card" | "windows" | "runtime" | "files" | "ditto" | null };
export type Fix = {
  switch: string;
  title: string;
  description: string;
  cost: string;
  cards: string;
  note: string | null;
  vendor: string | null;
  notVendor: string | null;
  experimental: boolean;
  manualOnly: boolean;
  default: boolean;
  on: string;
  off: string | null;
};

export type Warning = { id: string; title: string; text: string; code?: FailureCode | null };

export type View = {
  warnings: Warning[];
  status?: Status | null;
  fixes: Fix[];
  mode: Mode;
  savesDir: string;
  config: Config;
  engineBundled: boolean;
  engineReady: boolean;
  engineVersion: string | null;
  dlssReady: boolean;
  dittoReady: boolean;
  dlss5Found: boolean;
  busy: boolean;
  settingsFound: boolean;
  appVersion: string;
  title: string;
  testBuild: boolean;
  logsDir: string;
  importFrom: string | null;
  engineBuild: string;
  presets: PresetStatus;
  firstStart: boolean;
  askRun: boolean;
  runChange: string | null;
};

export type PresetLine = { label: string; value: string; lower: boolean };
export type PresetInfo = { id: string; name: string; group: string; description: string; givesUp: string; forWhom: string; lines: PresetLine[]; levels: Record<string, string> };
export type Wish = "lightest" | "lighter" | "smoother" | "balanced" | "best-picture";
export type Felt = "slow" | "good" | "nicer";
export type BestPlan = { wish: Wish; preset: string; name: string; reason: string; on: boolean; options: Options };
export type PresetStatus = { current: string; chosen: string; recommended: string; reason: string; best: Wish | null; canUndo: boolean; own: boolean; mine: boolean; tooSmall: Record<string, string> };

export type CardFit = { light: "fits" | "tight" | "over" | "least"; needsMb: number; roomMb: number; changes: [string, string][] };

export type InstallCheck = { dir: string; official: boolean; hasData: boolean; cloud: boolean; hasSaves: boolean };
export type Bring = "move" | "copy" | "add" | "use";
export type Moved = { left: string[]; spare: string | null };

export type Gpu = { name: string; vramMb: number; vendor: string; deviceId: number; sharedMb: number; integrated: boolean };

export type PageFile = { configured: boolean; managed: boolean; maxMb: number; commitLimitMb: number | null };

export type Report = {
  specs: {
    cpu: string; cores: number; threads: number; avx2: boolean; avx512: boolean; avx2Half?: boolean;
    ramMb: number; gpu: Gpu | null; os: string; osBuild: number;
    hybrid?: boolean; onBattery?: boolean; batterySaver?: boolean;
    pageFile?: PageFile | null;
    platform?: { uploadHeaps: boolean };
  };
  xessFrames: boolean;
  rtx: number;
  cards: [string, string][];
  outputs: string[];
};

export type Check = { id: string; name: string; ok: boolean; required: boolean; detail: string; fix: string | null };
export type Bar = "on" | "on-needs-windows" | "on-needs-driver" | "off" | "off-needs-windows" | "not-this-card" | "not-this-pc";
export type CardState = { bar: Bar | null; oldDriver: boolean };
export type Heap = { set: boolean; mb: number | null; cache: string | null; cacheOk: boolean };

export type ShareOutcome = { count: number; skipped: number; backup: string | null; file: string };
export type SaveSlot = { id: string; name: string; date: number; mine: number | null; pick: boolean };
export type SaveSet = { id: string; user: string; newest: number; slots: SaveSlot[] };
export type SavePreview = { sets: SaveSet[]; chosen: number };
export type SaveInstall = { name: string; path: string; slots: number; newest: number };
export type SaveBackup = { file: string; date: number; slots: number };

export type Progress = { stage: string; label: string; detail: string; current: number; total: number };

export type FailureCode = "folder" | "running" | "other-running" | "blocked" | "old-card" | "driver" | "ray-tracing" | "memory" | "files" | "game-files" | "waited" | "mod" | "frames" | "ours" | "closed" | "permission" | "other";
export type Status = { state: "idle" | "preparing" | "running" | "error"; message: string; code?: FailureCode | null; playing?: boolean };

export type ShopKind = "mod" | "menu" | "save" | "preset" | "controls";
export type ShopItem = {
  id: string; kind: ShopKind; name: string; by: string; text: string; about: string;
  use?: string | null; key?: string | null; slot?: string | null;
  pictures: number; size: number; version: string; added: string; changes?: string | null;
  gameOk: boolean; source: "workshop" | "try" | "mine";
  installed: { version: string; on: boolean; update: boolean; date: number } | null;
  liked: boolean; gone: boolean;
  needs?: string[]; adds?: { id: string; name: string }[]; licence?: string | null; page?: string | null; failed?: string | null;
};
export type ShopView = { items: ShopItem[]; offline: boolean; empty: boolean; checked: number; note: string | null; allOff?: boolean; mods?: number; failed?: { name: string; text: string }[] };
export type ShopClash = {
  kind: "file" | "said" | "key" | "save" | "settings" | "controls" | "needs"; soft: boolean; blocked: boolean; what: string;
  withId: string | null; withName: string | null; mine: number | null; theirs: number | null;
};
export type ShopSave = { pick: string; title: string; from: string; to: string | null; date: number };
export type ShopCheck = { clashes: ShopClash[]; accept: string; saves?: ShopSave[] };
export type ShopAction = "install" | "turnOn" | "turnOff" | "remove";
export type ShopChoice = "plain" | "back" | "keep";
export type ShopAnswer = { done: true; view: ShopView } | { done: false; check: ShopCheck };

export const api = {
  state: () => invoke<View>("state"),
  controlPanel: () => invoke<ControlPanel>("control_panel"),
  editControls: (expectedFile: string, edit: ControlEdit) => invoke<ControlPanel>("edit_controls", { expectedFile, edit }),
  inputDevices: () => invoke<InputDevice[]>("input_devices"),
  captureInput: () => invoke<Captured | null>("capture_input"),
  cancelCapture: () => invoke<void>("cancel_capture"),
  enhancementPanel: () => invoke<EnhancementPanel>("enhancement_panel"),
  changeEnhancement: (action: EnhancementChange) => invoke<View>("change_enhancement", { action }),
  warpFile: () => invoke<WarpFile>("warp_file"),
  chooseWarpFile: (path: string | null) => invoke<WarpFile>("choose_warp_file", { path }),
  removeOlder: () => invoke<number>("remove_older"),
  packLogs: () => invoke<string>("pack_logs"),
  addShortcut: () => invoke<void>("add_shortcut"),
  reportProblem: () => invoke<{ copied: boolean }>("report_problem"),
  showReport: () => invoke<void>("show_report"),
  compared: () => invoke<string | null>("compared"),
  setTheme: (theme: Theme) => invoke<void>("set_theme", { theme }),
  language: () => invoke<string>("launcher_language"),
  setLanguage: (language: string) => invoke<void>("set_launcher_language", { language }),
  setGameDir: (path: string) => invoke<[View, string | null]>("set_game_dir", { path }),
  checkInstallDir: (path: string) => invoke<InstallCheck>("check_install_dir", { path }),
  setInstallDir: (path: string, bring: Bring, allowOfficial: boolean) =>
    invoke<[View, Moved]>("set_install_dir", { path, bring, allowOfficial }),
  setLogsDir: (path: string | null) => invoke<View>("set_logs_dir", { path }),
  importOfficial: (accept: boolean) => invoke<string>("import_official", { accept }),
  saveOptions: (options: Options) => invoke<View>("save_options", { options }),
  preset: (name: string) => invoke<Graphics>("preset", { name }),
  bestPlans: (options: Options) => invoke<BestPlan[]>("best_plans", { options }),
  bestApply: (wish: Wish, options: Options) => invoke<Options>("best_apply", { wish, options }),
  recommended: (tier?: string) => invoke<Options>("recommended", { tier }),
  picker: () => invoke<Picker>("pc_picker"),
  previewPc: (pc: Pc) => invoke<Plan>("preview_pc", { pc }),
  firstWish: (wish: Wish | null) => invoke<View>("first_wish", { wish }),
  runRated: (felt: Felt) => invoke<{ view: View; atTheEnd: boolean }>("run_rated", { felt }),
  applyPc: (pc: Pc | null) => invoke<View>("apply_pc", { pc }),
  resetFixes: () => invoke<Options>("reset_fixes"),
  profile: (path: string, isImport: boolean) => invoke<Options>("launcher_profile", { path, import: isImport }),
  report: () => invoke<Report>("system_report"),
  cardState: () => invoke<CardState | null>("card_state"),
  prerequisites: () => invoke<Check[]>("prerequisites"),
  fix: (id: string) => invoke<void>("fix", { id }),
  pagefile: () => invoke<Check>("pagefile"),
  shaderHeap: () => invoke<Heap | null>("shader_heap"),
  raiseShaderHeap: () => invoke<Heap>("raise_shader_heap"),
  skipShaderHeap: () => invoke<void>("skip_shader_heap"),
  raiseShaderCache: () => invoke<Heap>("raise_shader_cache"),
  dismiss: (id: string) => invoke<void>("dismiss", { id }),
  launch: () => invoke<void>("launch"),
  stop: () => invoke<void>("stop"),
  closeGame: () => invoke<void>("close_game"),
  openFolder: (which: string) => invoke<void>("open_folder", { which }),
  gameOptions: () => invoke<[string, string | null][]>("game_options"),
  hdrScreen: () => invoke<boolean | null>("hdr_screen"),
  setGameOption: (key: string, value: string) => invoke<void>("set_game_option", { key, value }),
  backup: () => invoke<ShareOutcome>("share", { kind: "backup", import: false, path: "" }),
  share: (kind: "settings" | "saves" | "folder", isImport: boolean, path: string) => invoke<ShareOutcome>("share", { kind, import: isImport, path }),
  findSaves: () => invoke<SaveInstall[]>("find_saves"),
  previewSaves: (path: string) => invoke<SavePreview>("preview_saves", { path }),
  importSaves: (path: string, set: string, picks: string[], replaceAll: boolean) =>
    invoke<ShareOutcome>("import_saves", { path, set, picks, replaceAll }),
  saveBackups: () => invoke<SaveBackup[]>("save_backups"),
  presetsList: () => invoke<PresetInfo[]>("presets_list"),
  presetsStatus: (options: Options) => invoke<PresetStatus>("presets_status", { options }),
  presetsApply: (id: string, options: Options) => invoke<Options>("presets_apply", { id, options }),
  presetsReset: () => invoke<Options>("presets_reset"),
  presetsUndo: () => invoke<Options>("presets_undo"),
  presetsMine: (options: Options) => invoke<Options>("presets_mine", { options }),
  cardFit: (options: Options) => invoke<CardFit | null>("card_fit", { options }),
  fitApply: (options: Options) => invoke<Options>("fit_apply", { options }),
  workshopState: (refresh: boolean) => invoke<ShopView>("workshop_state", { refresh }),
  workshopPicture: (id: string, index: number) => invoke<string>("workshop_picture", { id, index }),
  workshopCheck: (id: string, action: ShopAction) => invoke<ShopCheck>("workshop_check", { id, action }),
  workshopInstall: (id: string, accept: string, picks?: string[]) => invoke<ShopAnswer>("workshop_install", { id, accept, picks }),
  workshopStop: (id: string) => invoke<void>("workshop_stop", { id }),
  workshopTurn: (id: string, on: boolean, accept: string) => invoke<ShopAnswer>("workshop_turn", { id, on, accept }),
  workshopRemove: (id: string, choice: ShopChoice, accept: string) => invoke<ShopAnswer>("workshop_remove", { id, choice, accept }),
  workshopLike: (id: string, on: boolean) => invoke<ShopView>("workshop_like", { id, on }),
  workshopAll: (on: boolean) => invoke<ShopView>("workshop_all", { on }),
  workshopAddFile: (path: string) => invoke<ShopAnswer & { id?: string }>("workshop_add_file", { path }),
};

export const onMode = (f: (mode: Mode) => void) => listen<Mode>("launch-mode", (e) => f(e.payload));
export const onProgress = (f: (p: Progress) => void) => listen<Progress>("progress", (e) => f(e.payload));
export const onStatus = (f: (s: Status) => void) => listen<Status>("status", (e) => f(e.payload));
export const onWorkshop = (f: (p: { id: string; got: number; total: number }) => void) => listen<{ id: string; got: number; total: number }>("workshop-progress", (e) => f(e.payload));
