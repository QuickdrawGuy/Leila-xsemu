import type { Graphics, Options } from "./api";

const RECOMMENDED: Partial<Options> = {
  console: "series-s",
  resolution: "1080",
  upscaler: "auto",
  dlss: "console",
  dlssModel: "newest",
  frameGen: "fsr",
  frameGenX: 2,
  framePacing: "streamline",
  fpsCap: 0,
  textureDetail: 1,
  sharpening: 0.3,
  reflex: "boost",
  watchdogOff: false,
  modMenu: true,
  discord: true,
  rtShadows: false,
  fullscreen: true,
  hdr: false,
  mouseKeyboard: true,
  fixes: {},
  overlay: "off",
  prompts: "auto",
  triggers: "auto",
  haptics: "auto",
  touchpad: "auto",
  mouseSensitivity: 1,
  invertMouse: false,
  reverb: true,
  pipelineWait: 0,
  streamBudgetMb: null,
  skipIntro: false,
  keptMipsMb: null,
  hudless: true,
  paperWhite: 150,
  stretch: false,
  dlssLog: false,
};

const RECOMMENDED_GRAPHICS: Partial<Graphics> = {
  detailDistance: 1,
  grass: 0.5,
  smallObjects: 1,
  decorations: 1,
  textureSharpness: -1.5,
  fullVolumetrics: false,
  longShadows: false,
  particleShadows: false,
  tintedShadows: false,
  ambientOcclusion: 2,
  waterReflections: "medium",
  screenReflections: false,
  motionBlur: true,
  motionBlurStrength: 1,
  sharpen: true,
  sharpenStrength: 1,
  treeTessellation: false,
  damageModels: true,
  gamma: 15,
};

export function recommended(options: Options): Options {
  return { ...options, ...RECOMMENDED, graphics: { ...options.graphics, ...RECOMMENDED_GRAPHICS } };
}

export function pick<T>(list: { value: T; label: string }[], value: T): string | undefined {
  return list.find((o) => o.value === value)?.label;
}

export function nearest(list: { value: number }[], value: number): number {
  return list.reduce((best, o) => (Math.abs(o.value - value) < Math.abs(best - value) ? o.value : best), list[0].value);
}

export const onOff = (v: boolean) => (v ? "On" : "Off");
