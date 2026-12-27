import { Cpu, Laptop, Monitor, RotateCcw, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";
import { best } from "../i18n/home";
import { api, Focus, Pc, PcCard, Picker, Plan, PresetInfo, Storage } from "../lib/api";
import { Dialog } from "./Dialog";
import { FRAME_KINDS, times } from "./LaunchMode";
import { giveUp } from "./PresetPicker";

const QUALITY: Record<string, string> = {
  console: "Default", dlaa: "Native", ultraquality: "Ultra Quality", quality: "Quality",
  balanced: "Balanced", performance: "Performance", ultraperformance: "Ultra Performance",
};

const [smoother, balanced, picture] = best.wishes;
const focusWishes = { performance: smoother, balanced, quality: picture };

const storageNames: Record<Storage, string> = {
  nvme: "NVMe SSD (fast)",
  sata: "SATA / USB SSD (slow storage)",
  hdd: "Hard disk (mechanical)",
  unknown: "Unknown",
};
const storageLabel = (s: Storage | undefined) => storageNames[s ?? "unknown"];
const storageClasses: Storage[] = ["nvme", "sata", "hdd", "unknown"];

export function FocusChoice({ value, onChange }: { value: Focus; onChange: (focus: Focus) => void }) {
  return (
    <div className="focus-choice">
      <strong>Focus</strong>
      <div className="pc-choice" role="group" aria-label="Focus">
        {(["performance", "balanced", "quality"] as const).map(f =>
          <button key={f} title={focusWishes[f].line} aria-pressed={value === f}
            onClick={() => value !== f && onChange(f)}>{focusWishes[f].label}</button>)}
      </div>
      <p>{focusWishes[value].line}{value === "balanced" ? ` (${best.recommended.toLowerCase()})` : ""}</p>
    </div>
  );
}

const matches = (pc: Pc, card: PcCard) =>
  card.name === pc.gpu && card.vram === pc.vram && card.laptop === pc.laptop;

function Preview({ plan, preset, storage, cacheStorage }: { plan: Plan; preset?: PresetInfo; storage: Storage; cacheStorage: Storage }) {
  const { options: o } = plan;
  const g = o.graphics;
  const level = (key: string, on: boolean) => ({ default: "As on console", on: "On", off: "Off" })[g.levels?.[key] ?? (on ? "on" : "off")] ?? "Off";
  const fg = o.frameGen === "off" ? "Off" : (FRAME_KINDS[o.frameGen] ?? "FSR") + " " + times(o.frameGen === "fsr" || o.frameGen === "ditto" ? 2 : o.frameGenX);
  const resolution = o.resolution === "auto" ? "My screen" : o.resolution === "4k" ? "4K" : ["720", "936", "1080", "1440"].includes(o.resolution) ? o.resolution + "p" : o.resolution;
  return (
    <section className="pc-preview" aria-live="polite">
      <div className="pc-tier"><Sparkles size={17} /> {plan.tier} <span>Series {o.console === "series-x" ? "X" : "S"} · {resolution}</span></div>
      {preset && <p className="muted">{preset.description} {giveUp(preset)}</p>}
      <dl>
        <div><dt>Upscaler mode</dt><dd>{o.upscaler === "auto" ? "Auto" : o.upscaler === "xess" ? "XeSS" : o.upscaler.toUpperCase()} · {QUALITY[o.dlss] ?? "Default"}{o.upscaler === "dlss" && o.dlssModel !== "newest" && ` · version ${o.dlssModel}`}</dd></div>
        <div><dt>Frame generation</dt><dd>{fg}</dd></div>
        <div><dt>Ray-traced moving shadows</dt><dd>{level("rt_dynamic_shadows", o.rtShadows)}</dd></div>
        <div><dt>Sharp fog and light rays</dt><dd>{level("volumetrics_raymarch_resolution_unclamped", g.fullVolumetrics)}</dd></div>
        <div><dt>Texture detail · Texture memory</dt><dd>{o.textureNear ? "Full up close" : ["Full", "One step lower", "Two steps lower"][o.textureDetail] ?? "Full"} · {o.streamBudgetMb ? o.streamBudgetMb + " MB" : "Auto"}</dd></div>
        <div><dt>Drive</dt><dd>{storageLabel(storage)}{cacheStorage !== storage ? ` · Leila on ${storageLabel(cacheStorage)}` : ""}</dd></div>
      </dl>
      {plan.advice.map(note => <p className="pc-advice" key={note}>{note}</p>)}
    </section>
  );
}

export function PcPicker({ saved, first, onApply, onClose }: {
  saved: Pc | null;
  first: boolean;
  onApply: (pc: Pc | null) => Promise<void>;
  onClose: () => void;
}) {
  const [data, setData] = useState<Picker>();
  const [presets, setPresets] = useState<PresetInfo[]>([]);
  useEffect(() => {
    api.presetsList().then(setPresets, () => {});
  }, []);
  const [pc, setPc] = useState<Pc>();
  const [result, setResult] = useState<{ pc: Pc; plan: Plan }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    let current = true;
    api.picker().then(d => {
      if (!current) return;
      setData(d);
      const same = saved && saved.gpu === d.detected.gpu && saved.vram === d.detected.vram
        && saved.laptop === d.detected.laptop && saved.cpu === d.detected.cpu && saved.ram === d.detected.ram;
      setPc(saved && d.cards.some(g => matches(saved, g))
        ? (same ? { ...saved, smallPageFile: d.detected.smallPageFile, integrated: d.detected.integrated } : saved)
        : d.detected);
    }, e => { if (current) setError(String(e)); });
    return () => { current = false; };
  }, [saved]);
  useEffect(() => {
    if (!pc) return;
    let current = true;
    setError("");
    api.previewPc(pc).then(plan => {
      if (current) setResult({ pc, plan });
    }, e => { if (current) setError(String(e)); });
    return () => { current = false; };
  }, [pc]);

  const finish = async (choice: Pc | null) => {
    if (busy) return;
    if (!choice && !first) return onClose();
    setBusy(true);
    try {
      await onApply(choice);
      onClose();
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };
  const changeDevice = (laptop: boolean) => {
    if (!pc || !data || pc.laptop === laptop) return;
    const cards = data.cards.filter(g => g.laptop === laptop);
    const card = (laptop === data.detected.laptop && pc.gpu === data.detected.gpu
      ? cards.find(g => matches(data.detected, g)) : undefined)
      ?? cards.find(g => g.name === pc.gpu && g.vram === pc.vram)
      ?? cards.find(g => g.name === pc.gpu)
      ?? cards.find(g => g.name === "Other" && g.vram === pc.vram)
      ?? cards.find(g => g.name === "Other")!;
    setPc({ ...pc, laptop, lowPower: false, gpu: card.name, vram: card.vram,
      shared: Boolean(card.shared), integrated: Boolean(card.shared) || card.name === "Other" });
  };
  const cards = data?.cards.filter(card => card.laptop === pc?.laptop) ?? [];
  const groups = [...new Set(cards.map(g => g.group))];
  const preview = result?.pc === pc ? result?.plan : undefined;
  return (
    <Dialog title="Pick your PC" onClose={() => void finish(null)}>
      <div className="pc-picker">
        {error && <p className="inline-notice error" role="alert">{error}</p>}
        {pc && data ? <div className="pc-columns">
          <fieldset disabled={busy} className="pc-fields">
            <FocusChoice value={pc.focus} onChange={focus => setPc({ ...pc, focus })} />
            <div className="pc-choice" role="group" aria-label="Computer type">
              <button aria-pressed={!pc.laptop} onClick={() => changeDevice(false)}><Monitor size={17} /> Desktop</button>
              <button aria-pressed={pc.laptop} onClick={() => changeDevice(true)}><Laptop size={17} /> Laptop</button>
            </div>
            <label>Graphics card
              <select className="pc-select" aria-label="Graphics card" value={cards.findIndex(g => matches(pc, g))}
                onChange={e => {
                  const g = cards[Number(e.target.value)];
                  setPc({ ...pc, gpu: g.name, vram: g.vram,
                    shared: Boolean(g.shared), integrated: Boolean(g.shared) || g.name === "Other" });
                }}>
                {groups.map(group => <optgroup label={group} key={group}>
                  {cards.map((g, index) => g.group === group && <option key={index} value={index}>
                    {g.name}{g.laptop && g.name !== "Other" && !g.shared ? " Laptop" : ""} · {g.vram} GB{g.shared ? " shared" : ""}
                  </option>)}
                </optgroup>)}
              </select>
            </label>
            {pc.laptop && <label className="pc-power"><input type="checkbox" checked={pc.lowPower}
              onChange={e => setPc({ ...pc, lowPower: e.target.checked })} /> Thin, lower-power or on battery</label>}
            <label>Processor
              <select className="pc-select" aria-label="Processor" value={pc.cpu} onChange={e => setPc({ ...pc, cpu: e.target.value })}>
                {data.cpu.map(c => <option value={c.id} key={c.id}>{c.title}</option>)}
              </select>
            </label>
            <label>Drive with the game
              <select className="pc-select" aria-label="Drive with the game" value={pc.storage ?? "unknown"}
                onChange={e => setPc({ ...pc, storage: e.target.value as Storage })}>
                {storageClasses.map(s => <option value={s} key={s}>{storageNames[s]}</option>)}
              </select>
            </label>
            <label>Drive with Leila's files
              <select className="pc-select" aria-label="Drive with Leila's files" value={pc.cacheStorage ?? "unknown"}
                onChange={e => setPc({ ...pc, cacheStorage: e.target.value as Storage })}>
                {storageClasses.map(s => <option value={s} key={s}>{storageNames[s]}</option>)}
              </select>
            </label>
            <div>
              <strong>Memory</strong>
              <div className="pc-choice pc-ram" role="group" aria-label="Memory">
                {data.memory.map(m => <button key={m.gb} aria-pressed={pc.ram === m.gb} onClick={() => setPc({ ...pc, ram: m.gb })}>{m.gb} GB</button>)}
              </div>
              {pc.ram === 16 && <label className="pc-power"><input type="checkbox" checked={pc.smallPageFile}
                onChange={e => setPc({ ...pc, smallPageFile: e.target.checked })} /> Small or system-managed page file</label>}
            </div>
            <button className="pc-detect" onClick={() => setPc({ ...data.detected, focus: pc.focus })}><RotateCcw size={14} /> Use what Leila found</button>
          </fieldset>
          {preview ? <Preview plan={preview} preset={presets.find(p => p.name === preview.tier)} storage={pc.storage} cacheStorage={pc.cacheStorage} /> : <p role="status">{!error && "Working out settings…"}</p>}
        </div> : !error && <p>Reading hardware…</p>}
        <footer>
          <p><Cpu size={15} />This is a suggestion. You can change any setting later.</p>
          <button className="secondary-button" disabled={busy} onClick={() => void finish(null)}>{first ? "Skip for now" : "Cancel"}</button>
          <button className="primary-button" disabled={busy || !preview} onClick={() => pc && void finish(pc)}>Use these settings</button>
        </footer>
      </div>
    </Dialog>
  );
}
