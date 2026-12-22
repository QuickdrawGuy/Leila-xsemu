import { Check, Sparkles, Undo2 } from "lucide-react";
import { useEffect, useState } from "react";
import { api, Options, PresetInfo, PresetStatus } from "../lib/api";

const CUSTOM = "custom";

let cache: PresetInfo[] = [];

export function usePresets(options: Options, saved: PresetStatus | undefined) {
  const [list, setList] = useState<PresetInfo[]>(cache);
  const [status, setStatus] = useState<PresetStatus | undefined>(saved);
  const key = JSON.stringify(options);
  useEffect(() => {
    if (cache.length) return;
    api.presetsList().then((l) => {
      cache = l;
      setList(l);
    }, () => {});
  }, []);
  useEffect(() => {
    let live = true;
    api.presetsStatus(JSON.parse(key) as Options).then((s) => live && setStatus(s), () => {});
    return () => {
      live = false;
    };
  }, [key]);
  useEffect(() => {
    if (saved) setStatus(saved);
  }, [saved]);
  const find = (id?: string) => list.find((p) => p.id === id);
  return { list: list.filter((p) => p.id !== CUSTOM), status, find };
}

export function giveUp(p: PresetInfo) {
  return p.givesUp ? `Gives up: ${p.givesUp}` : "Gives up: nothing, this is a full console picture.";
}

function usePresetActions(flush: () => Promise<void>, options: Options, onApplied: (o: Options) => void) {
  const [error, setError] = useState("");
  const [working, setWorking] = useState(false);
  const run = (task: () => Promise<Options>) => {
    setWorking(true);
    setError("");
    flush()
      .then(task)
      .then(onApplied, (e) => setError(String(e)))
      .finally(() => setWorking(false));
  };
  return {
    error,
    working,
    pick: (id: string) => run(() => api.presetsApply(id, options)),
    undo: () => run(() => api.presetsUndo()),
  };
}

type Props = {
  options: Options;
  saved?: PresetStatus;
  locked?: boolean;
  flush: () => Promise<void>;
  onApplied: (o: Options) => void;
  onCustom: () => void;
};

export function PresetPicker({ options, saved, locked, flush, onApplied, onCustom }: Props) {
  const { list, status, find } = usePresets(options, saved);
  const { error, working, pick, undo } = usePresetActions(flush, options, onApplied);
  const custom = status?.current === CUSTOM;
  const before = custom ? find(status?.chosen) : undefined;
  const suggested = find(status?.recommended);

  return (
    <section className="settings-card glass-card">
      <div className="enhancement-header">
        <h3>Preset</h3>
        {status?.canUndo && (
          <button className="secondary-button" onClick={undo} disabled={locked || working}>
            <Undo2 size={13} /> Undo
          </button>
        )}
      </div>
      <p className="card-description">One click sets up how the game looks. High is the default and the full Series S console picture. Low and Medium run lighter and say what they give up. Ultra is the sharper Series X picture and needs a stronger PC.</p>
      {suggested && status?.reason && (
        <p className="preset-reason">
          <Sparkles size={14} />
          <span>Suggestion: {status.reason}</span>
        </p>
      )}
      {locked && <p className="inline-notice">Close the game to change the preset.</p>}
      {error && <p className="inline-notice error">{error}</p>}
      <div className="preset-list">
        {list.map((p) => {
          const active = status?.current === p.id;
          return (
            <button key={p.id} className="preset-item" aria-pressed={active} disabled={locked || working} onClick={() => pick(p.id)}>
              <span className="preset-head">
                <strong>{p.name}</strong>
                {p.id === "console" && <span className="role-badge">Default</span>}
                {status?.recommended === p.id && <span className="role-badge">Suggested for your PC</span>}
                {active && <Check size={14} className="preset-check" />}
              </span>
              <span className="preset-text">{p.description}</span>
              {p.forWhom && <span className="preset-for">Best for: {p.forWhom}</span>}
              <span className={`preset-cost ${p.givesUp ? "" : "none"}`}>{giveUp(p)}</span>
              <span className="preset-for">{p.lines.map((l) => `${l.label}: ${l.value}`).join("  ·  ")}</span>
            </button>
          );
        })}
        <button className="preset-item" aria-pressed={custom} disabled={locked} onClick={onCustom}>
          <span className="preset-head">
            <strong>Custom</strong>
            {custom && <Check size={14} className="preset-check" />}
          </span>
          <span className="preset-text">Your own setup. Press this to open the settings and change anything you want: picture, upscaling, frame generation, textures, shadows, grass and more.</span>
          <span className="preset-for">{custom ? (before ? `You are on your own setup, started from: ${before.name}` : "You are on your own setup now.") : "Starts from the preset you have now. Leila switches to Custom as soon as you change a setting."}</span>
        </button>
      </div>
    </section>
  );
}

export function PresetQuick({ options, saved, locked, flush, onApplied, onCustom }: Props) {
  const { list, status, find } = usePresets(options, saved);
  const { error, working, pick, undo } = usePresetActions(flush, options, onApplied);
  const current = find(status?.current);
  return (
    <div className="quick-preset" role="group" aria-label="Preset">
      <div className="quick-preset-head">
        <span className="quick-label">
          <Sparkles size={13} />
          Preset
        </span>
        {status?.canUndo && (
          <button className="quick-undo" onClick={undo} disabled={locked || working}>
            <Undo2 size={12} /> Undo
          </button>
        )}
      </div>
      <div className="quick-preset-list">
        {list.map((p) => (
          <button key={p.id} aria-pressed={status?.current === p.id} disabled={locked || working} onClick={() => pick(p.id)} title={`${p.description} Best for: ${p.forWhom} ${giveUp(p)}`}>
            {p.name}
            {status?.recommended === p.id && <i>Suggested</i>}
          </button>
        ))}
        <button aria-pressed={status?.current === CUSTOM} disabled={locked} onClick={onCustom} title="Open the settings and change anything you want.">Custom</button>
      </div>
      <small className="quick-preset-note">
        {error || (current ? <>{current.description}<br />Best for: {current.forWhom}<br />{giveUp(current)}</> : status?.current === CUSTOM ? "Your own setup. Press Custom to change more, or pick a preset to go back to a known one." : "")}
      </small>
    </div>
  );
}

export function presetName(list: PresetInfo[], id?: string) {
  if (!id || id === CUSTOM) return "Custom";
  return list.find((p) => p.id === id)?.name ?? "Custom";
}
