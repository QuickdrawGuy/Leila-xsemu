import { ChevronDown, Gamepad2, Keyboard, Layers, Maximize, SlidersHorizontal, Sparkles, Wand2 } from "lucide-react";
import { useState } from "react";
import { Mode, Options, PresetStatus, Report } from "../lib/api";
import { useRecommended } from "../lib/options";
import { PresetQuick, usePresets } from "./PresetPicker";

type Pick<T> = { value: T; label: string; disabled?: boolean };

function Line<T extends string | boolean>({
  icon,
  label,
  hint,
  value,
  rec,
  picks,
  onPick,
  disabled,
}: {
  icon: React.ReactNode;
  label: string;
  hint: string;
  value: T;
  rec?: T;
  picks: Pick<T>[];
  onPick: (v: T) => void;
  disabled?: boolean;
}) {
  return (
    <div className="quick-block">
      <div className="quick-line" role="group" aria-label={label} title={hint}>
        <span className="quick-label">
          {icon}
          {label}
        </span>
        <div className="quick-picks">
          {picks.map((p) => (
            <button key={String(p.value)} aria-pressed={p.value === value} disabled={disabled || p.disabled} onClick={() => onPick(p.value)}
              title={p.value === rec ? "Recommended" : undefined}>
              {p.label}
              {p.value === rec && <i aria-label="Recommended">★</i>}
            </button>
          ))}
        </div>
      </div>
      <small className="quick-hint">{hint}</small>
    </div>
  );
}

const QUALITY: Record<string, string> = { console: "As tested", dlaa: "Native", ultraquality: "Ultra Q.", quality: "Quality", balanced: "Balanced", performance: "Perf.", ultraperformance: "Ultra perf." };

export function QuickSettings({
  mode,
  options,
  presets,
  report,
  locked,
  flush,
  onChange,
  onPresetApplied,
  onMore,
  onCustom,
}: {
  mode: Mode;
  options: Options;
  presets?: PresetStatus;
  report: Report | null;
  locked: boolean;
  flush: () => Promise<void>;
  onChange: (o: Options) => void;
  onPresetApplied: (o: Options) => void;
  onMore: () => void;
  onCustom: () => void;
}) {
  const [open, setOpen] = useState(false);
  const o = options;
  const rec = useRecommended(o);
  const { status, find } = usePresets(o, presets);
  const gpu = report?.specs.gpu;
  const rtx = Boolean(gpu && gpu.vendor === "NVIDIA" && gpu.name.toUpperCase().includes("RTX"));
  const dlssFrames = Boolean(gpu && /RTX\s*(30|40|50)\d\d/i.test(gpu.name));
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const up = ["auto", "dlss", "fsr", "xess", "off"].includes(o.upscaler) ? (o.upscaler === "dlss" && !rtx ? "fsr" : o.upscaler) : "auto";
  const upName = up === "off" ? "off" : up === "xess" ? "XeSS" : up === "fsr" || !rtx ? "FSR" : "DLSS";
  const quality = QUALITY[o.dlss] ? o.dlss : "console";
  const presetLabel = status?.current === "custom" ? "Custom" : find(status?.current)?.name ?? "Preset";
  const onOff: Pick<boolean>[] = [
    { value: true, label: "On" },
    { value: false, label: "Off" },
  ];

  return (
    <aside className={`quick-panel ${open ? "open" : ""}`}>
      <button className="quick-head" onClick={() => setOpen(!open)} aria-expanded={open}>
        <span className="quick-title">
          <SlidersHorizontal size={13} /> Quick settings
        </span>
        <ChevronDown size={14} className="quick-chevron" />
      </button>
      {!open && (
        <button className="quick-chips" title="Open quick settings" onClick={() => setOpen(true)}>
          <span>
            <Sparkles size={12} />
            {presetLabel}
          </span>
          <span>
            {o.mouseKeyboard ? <Keyboard size={12} /> : <Gamepad2 size={12} />}
            {o.mouseKeyboard ? "Keyboard" : "Controller"}
          </span>
          <span>
            <SlidersHorizontal size={12} />
            {mode.up === "off" ? "Game's own" : `${mode.up === "xess" ? "XeSS" : mode.up.toUpperCase()} ${QUALITY[quality]}${mode.pending ? "*" : ""}`}
          </span>
          <span>
            <Layers size={12} />
            {mode.times ? `${mode.kind === "dlss" ? "DLSS" : "FSR"} ${mode.times}× frames` : "Frame gen off"}
          </span>
        </button>
      )}
      {open && (
        <div className="quick-body">
          <PresetQuick options={o} saved={presets} locked={locked} flush={flush} onApplied={onPresetApplied} onCustom={onCustom} />
          <Line
            icon={o.mouseKeyboard ? <Keyboard size={13} /> : <Gamepad2 size={13} />}
            label="Controls"
            hint="Play with keyboard and mouse, or with a controller only."
            value={o.mouseKeyboard}
            rec={rec.mouseKeyboard}
            disabled={locked}
            onPick={(v) => set({ mouseKeyboard: v })}
            picks={[
              { value: true, label: "Keyboard + mouse" },
              { value: false, label: "Controller" },
            ]}
          />
          <Line
            icon={<SlidersHorizontal size={13} />}
            label={upName === "off" ? "Upscaling" : upName}
            hint="Draws a smaller picture and sharpens it up to your screen. Lower is faster and softer."
            value={up === "off" ? "off" : quality}
            rec={rec.upscaler === "off" ? "off" : rec.dlss}
            disabled={locked}
            onPick={(v) => (v === "off" ? set({ upscaler: "off", frameGen: "off" }) : set({ upscaler: up === "off" ? "auto" : up, dlss: v }))}
            picks={[
              { value: "off", label: "Off" },
              { value: "console", label: "As tested" },
              { value: "quality", label: "Quality" },
              { value: "balanced", label: "Balanced" },
              { value: "performance", label: "Perf." },
            ]}
          />
          <Line
            icon={<Layers size={13} />}
            label="Frame gen"
            hint="Adds in-between frames for smoother motion. Controls still react at the normal speed. On a new setup it starts on with Quality Light and off with Quality."
            value={o.frameGen}
            rec={rec.frameGen}
            disabled={locked || up === "off"}
            onPick={(v) => set({ frameGen: v, frameGenX: 2 })}
            picks={[
              { value: "off", label: "Off" },
              { value: "dlss", label: "DLSS", disabled: !rtx || !dlssFrames || up === "fsr" || up === "xess" },
              { value: "fsr", label: "FSR" },
            ]}
          />
          <Line icon={<Maximize size={13} />} label="Fullscreen" hint="Fills the whole screen without a window border." value={o.fullscreen} rec={rec.fullscreen} disabled={locked} onPick={(v) => set({ fullscreen: v })} picks={onOff} />
          <Line icon={<Wand2 size={13} />} label="Mod menu" hint="Press F4 in the game to open Leila's menu." value={o.modMenu} rec={rec.modMenu} disabled={locked} onPick={(v) => set({ modMenu: v })} picks={onOff} />
          <div className="quick-foot">
            <small><i>★</i> Recommended</small>
            <button className="quick-more" onClick={onMore}>
              All settings
            </button>
          </div>
        </div>
      )}
    </aside>
  );
}
