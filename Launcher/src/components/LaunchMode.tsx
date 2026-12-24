import { Layers } from "lucide-react";
import type { Mode, View } from "../lib/api";

export function modeLabel(mode: Mode) {
  const scale = mode.up === "off" ? "Game's own upscaling" : mode.up === "xess" ? "XeSS" : mode.up.toUpperCase();
  const fg = mode.times ? `${mode.kind === "dlss" ? "DLSS" : "FSR"} frame generation ${mode.times}×` : "Frame generation off";
  return `${scale} · ${fg}`;
}

export function ModeLine({ view }: { view: View }) {
  const { mode, config: { options: o } } = view;
  return (
    <div className="mode-line">
      <strong><Layers size={14} /> Starts with · {modeLabel(mode)}</strong>
      {mode.pending ? <p>FSR is used until the {o.upscaler === "xess" ? "Intel" : "NVIDIA"} files are ready. Leila gets them before the game starts.</p>
        : o.frameGen !== "off" && !mode.times ? <p>Turn on an upscaler to use frame generation.</p>
        : o.frameGen === "dlss" && mode.kind !== "dlss" ? <p>DLSS frame generation needs a supported NVIDIA RTX card and DLSS upscaling.</p> : null}
    </div>
  );
}
