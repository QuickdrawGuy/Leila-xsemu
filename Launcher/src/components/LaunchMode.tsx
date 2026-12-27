import { Layers } from "lucide-react";
import type { Mode, View } from "../lib/api";

export const FRAME_KINDS: Record<string, string> = { dlss: "DLSS", fsr: "FSR", xess: "XeSS", mvfg: "MVFG", ditto: "DittoSR" };

const INSTEAD: Record<string, string> = {
  card: "This graphics card cannot use XeSS frame generation, so FSR is used.",
  windows: "XeSS frame generation needs a newer Windows version, so FSR is used.",
  runtime: "XeSS frame generation needs a newer Microsoft runtime. Press Check this PC, then Install. FSR is used until then.",
  ditto: "The DittoSR files are missing, so FSR is used.",
};

export const insteadOf = (mode: Mode) => (mode.why ? INSTEAD[mode.why] : undefined);

export const times = (n: number) => (n > 2 ? `up to ${n}×` : `${n}×`);

export function modeLabel(mode: Mode) {
  const scale = mode.up === "off" ? "Game's own upscaling" : mode.up === "xess" ? "XeSS" : mode.up.toUpperCase();
  const fg = mode.times ? `${FRAME_KINDS[mode.kind] ?? "FSR"} frame generation ${times(mode.times)}` : "Frame generation off";
  return `${scale} · ${fg}`;
}

export function ModeLine({ view }: { view: View }) {
  const { mode, config: { options: o } } = view;
  return (
    <div className="mode-line">
      <strong><Layers size={14} /> Starts with · {modeLabel(mode)}</strong>
      {mode.why === "files" && mode.times && (o.upscaler !== "xess" || mode.up === "xess") ? <p>FSR adds the frames until the Intel files are ready. Leila gets them before the game starts.</p>
        : mode.pending ? <p>FSR is used until the {o.upscaler === "xess" && mode.up !== "xess" ? "Intel" : "NVIDIA"} files are ready. Leila gets them before the game starts.</p>
        : o.frameGen !== "off" && !mode.times ? <p>Turn on an upscaler to use frame generation.</p>
        : o.frameGen === "dlss" && mode.kind !== "dlss" ? <p>DLSS frame generation needs an RTX 40 or 50 card, or an RTX 30 card with DLSS upscaling. FSR is used.</p>
        : insteadOf(mode) ? <p>{insteadOf(mode)}</p> : null}
    </div>
  );
}
