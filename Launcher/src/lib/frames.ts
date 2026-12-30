import type { Options, Report } from "./api";

export type Way = { text: string; label?: string; patch?: Partial<Options> };
export type FrameCard = { rtx: number; arc: boolean; noXess: boolean; ditto: boolean; known: boolean };

export const KINDS = [
  { value: "off", label: "Off" },
  { value: "dlss", label: "DLSS" },
  { value: "fsr", label: "FSR" },
  { value: "xess", label: "XeSS" },
  { value: "mvfg", label: "MVFG" },
  { value: "ditto", label: "DittoSR" },
];
export const COUNTS = [2, 3, 4, 5, 6];

export function frameCard(report: Report | null, ditto: boolean): FrameCard {
  const gpu = report?.specs.gpu;
  return {
    rtx: (report?.rtx ?? 0) * 10,
    arc: gpu?.vendor === "Intel" && /arc/i.test(gpu.name),
    noXess: report?.xessFrames === false,
    ditto,
    known: Boolean(gpu),
  };
}

const mvfg = (n: number): Partial<Options> => ({ frameGen: "mvfg", frameGenX: n });
const usesDlss = (o: Options) => o.upscaler === "auto" || o.upscaler === "dlss";

export function whyNotKind(kind: string, o: Options, card: FrameCard): Way | undefined {
  if (kind === "off") return undefined;
  if (kind === "dlss" && card.rtx < 30) return { text: "DLSS frames need an RTX 30 card or newer. Pick FSR, or MVFG for more than 2x.", label: "Use FSR", patch: { frameGen: "fsr", frameGenX: 2 } };
  if (o.upscaler === "off") return { text: "Frame generation needs an upscaler. This also turns one on.", label: "Turn on", patch: { upscaler: "auto", frameGen: kind, ...(kind === o.frameGen ? {} : { frameGenX: 2 }) } };
  if (kind === "dlss" && card.rtx < 40 && !usesDlss(o)) return { text: "On this card DLSS frames also need DLSS as the upscaler.", label: "Use DLSS", patch: { upscaler: "dlss", frameGen: "dlss", frameGenX: 2 } };
  if (kind === "xess" && card.noXess) return { text: "This card or this Windows version cannot use XeSS frames. Pick FSR, or MVFG for more than 2x.", label: "Use FSR", patch: { frameGen: "fsr", frameGenX: 2 } };
  if (kind === "ditto" && !card.ditto) return { text: "DittoSR needs files that you add yourself in Leila's folder, and they are not there. Pick FSR, or MVFG for more than 2x.", label: "Use FSR", patch: { frameGen: "fsr", frameGenX: 2 } };
  return undefined;
}

export function whyNotCount(kind: string, n: number, o: Options, card: FrameCard): Way | undefined {
  if (kind === "off") return { text: "Turn on Frame generation first.", label: "Use FSR", patch: { frameGen: "fsr", frameGenX: 2, ...(o.upscaler === "off" ? { upscaler: "auto" } : {}) } };
  const why = whyNotKind(kind, o, card);
  if (why || n <= 2) return why;
  const instead = { label: "Use MVFG", patch: mvfg(n) };
  if (kind === "fsr" && n === 3) return { text: "AMD's FSR makes 2x or 4x. For 3x pick MVFG, which works on every card.", ...instead };
  if (kind === "fsr" && n > 4) return { text: "AMD's FSR makes at most 4x. For more pick MVFG, which works on every card.", ...instead };
  if (kind === "ditto") return { text: "DittoSR adds one frame here. For this count pick MVFG, which works on every card.", ...instead };
  if (kind === "xess" && n > 4) return { text: "XeSS makes up to 4x. For this count pick MVFG.", ...instead };
  if (kind === "xess" && !card.arc) return { text: "XeSS makes more than 2x only on Intel Arc cards. Pick MVFG.", ...instead };
  if (kind === "dlss" && card.rtx >= 40 && card.rtx < 50 && o.framePacing === "leila") return { text: "Set Frame timing to NVIDIA Streamline for more than 2x.", label: "Switch", patch: { framePacing: "streamline", frameGenX: n } };
  return undefined;
}

export function timedBy(o: Options, card: FrameCard): "streamline" | "xessFrames" | undefined {
  if (whyNotKind(o.frameGen, o, card)) return undefined;
  if (o.frameGen === "xess") return "xessFrames";
  return o.frameGen === "dlss" && (card.rtx < 40 || o.framePacing !== "leila") ? "streamline" : undefined;
}

const kept = new Map<string, number>();

export function pickKind(kind: string, o: Options, card: FrameCard): Partial<Options> {
  if (o.frameGen !== "off") kept.set(o.frameGen, o.frameGenX);
  const n = kept.get(kind) ?? 2;
  return { frameGen: kind, frameGenX: whyNotCount(kind, n, { ...o, frameGen: kind }, card) ? 2 : n };
}

export const pickCount = (kind: string, n: number): Partial<Options> => ({ frameGenX: n, ...(kind === "fsr" && n === 4 ? { fsrMulti: true } : {}) });

const waits = (o: Options) => o.frameGen === "fsr" && !o.fsrMulti;

export const shownCount = (o: Options, card: FrameCard) => (o.frameGen !== "off" && (waits(o) || whyNotCount(o.frameGen, o.frameGenX, o, card)) ? 2 : o.frameGenX);

export type MakerRow = { kind: string; name: string; upscales: boolean; works: boolean; note: string; counts: boolean[] };

export function makers(card: FrameCard): MakerRow[] {
  const free = { upscaler: "auto", framePacing: "streamline", fsrMulti: true } as Options;
  const row = (kind: string, name: string, upscales: boolean, note: string): MakerRow => {
    const counts = COUNTS.map((n) => !whyNotCount(kind, n, free, card));
    return { kind, name, upscales, works: upscales || counts[0], note, counts };
  };
  return [
    row("dlss", "NVIDIA DLSS", card.rtx > 0, card.rtx === 30 ? "RTX cards. On your card added frames use a community mod and are experimental" : card.rtx === 40 ? "RTX cards. On your card more than 2x uses a community mod and is experimental" : "RTX cards. Frames from RTX 30 on, 5x and 6x only when driver and card allow it"),
    row("fsr", "AMD FSR", true, "Every card. 4x is experimental"),
    row("xess", "Intel XeSS", true, "Every card. More than 2x on Intel Arc"),
    row("mvfg", "MVFG (Leila)", false, "Every card. 5x and 6x are experimental"),
    row("ditto", "DittoSR", card.ditto, "Your own files"),
  ];
}
