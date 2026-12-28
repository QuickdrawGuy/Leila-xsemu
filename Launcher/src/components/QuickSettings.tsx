import { ChevronDown, Gamepad2, Keyboard, Maximize, SlidersHorizontal, Sparkles, Wand2 } from "lucide-react";
import { useState } from "react";
import type { Way } from "../lib/frames";
import { shownUpscaler } from "../lib/upscale";
import { Mode, Options, PresetStatus, Report } from "../lib/api";
import { useRecommended } from "../lib/options";
import { PresetQuick, usePresets } from "./PresetPicker";

export type Pick<T> = { value: T; label: string; disabled?: boolean; why?: Way };

export function Line<T extends string | boolean | number>({
  icon,
  label,
  hint,
  value,
  rec,
  picks,
  onPick,
  onWay,
  after,
  disabled,
}: {
  icon?: React.ReactNode;
  label: string;
  hint: string;
  value: T;
  rec?: T;
  picks: Pick<T>[];
  onPick: (v: T) => void;
  onWay?: (patch: Partial<Options>) => void;
  after?: React.ReactNode;
  disabled?: boolean;
}) {
  const [asked, setWay] = useState<Way>();
  const way = picks.some((p) => p.why?.text === asked?.text) ? asked : undefined;
  return (
    <div className="quick-block">
      <div className="quick-line" role="group" aria-label={label} title={hint}>
        <span className="quick-label">
          {icon}
          {label}
        </span>
        <div className="quick-picks">
          {picks.map((p) => (
            <button key={String(p.value)} aria-pressed={p.value === value} disabled={disabled || p.disabled} className={p.why ? "barred" : undefined} aria-disabled={p.why ? true : undefined}
              onClick={() => { setWay(p.why); if (!p.why) onPick(p.value); }}
              title={p.why?.text ?? (p.value === rec ? "Recommended" : undefined)}>
              {p.label}
              {p.value === rec && <i aria-label="Recommended">★</i>}
            </button>
          ))}
        </div>
      </div>
      <small className="quick-hint" role={way ? "status" : undefined}>{way ? <>{way.text}{way.patch && onWay && <button type="button" className="text-button" onClick={() => { setWay(undefined); onWay(way.patch!); }}>{way.label}</button>}</> : hint}{after}</small>
    </div>
  );
}

const QUALITY: Record<string, string> = { console: "Default", dlaa: "Native", ultraquality: "Ultra Q.", quality: "Quality", balanced: "Balanced", performance: "Perf.", ultraperformance: "Ultra perf." };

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
  const rtx = (report?.rtx ?? 0) >= 2;
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const up = shownUpscaler(o, rtx);
  const quality = QUALITY[o.dlss] ? o.dlss : "console";
  const presetLabel = status?.current === "custom" ? (status.best ? "Best for this PC" : "Custom") : find(status?.current)?.name ?? "Preset";
  const onOff: Pick<boolean>[] = [
    { value: true, label: "On" },
    { value: false, label: "Off" },
  ];

  return (
    <aside data-row="Quick settings" tabIndex={-1} className={`quick-panel ${open ? "open" : ""}`}>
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
            <Maximize size={12} />
            {o.fullscreen ? "Fullscreen" : "Window"}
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
            label="Upscaler mode"
            hint={up === "off" ? "Pick an upscaler first." : "Draws a smaller picture and sharpens it up to your screen. Lower is faster and softer."}
            value={up === "off" ? "" : quality}
            rec={rec.dlss}
            disabled={locked || up === "off"}
            onPick={(v) => set({ dlss: v })}
            picks={[
              { value: "console", label: "Default" },
              { value: "quality", label: "Quality" },
              { value: "balanced", label: "Balanced" },
              { value: "performance", label: "Perf." },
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
