import { Check, Sparkles, TriangleAlert, Undo2 } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { mine as own } from "../i18n/home";
import { api, Options, PresetInfo, PresetStatus } from "../lib/api";
import { Asked, MineButton, ReplaceOwn } from "./OwnSettings";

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

const GROUPS = [
  { id: "speed", name: "More speed", hint: "Faster than Quality. Each one says what it gives up for that." },
  { id: "console", name: "Like the console", hint: "The world as the consoles show it." },
  { id: "picture", name: "Better picture", hint: "Nicer than Quality, for a stronger PC." },
];

function grouped(list: PresetInfo[]) {
  return GROUPS.map((g) => ({ ...g, presets: list.filter((p) => p.group === g.id) })).filter((g) => g.presets.length);
}

export function giveUp(p: PresetInfo) {
  return p.givesUp ? `Gives up: ${p.givesUp}` : "";
}

export function usePresetActions(flush: () => Promise<void>, options: Options, onApplied: (o: Options) => void, status?: PresetStatus) {
  const [asked, setAsked] = useState<Asked>();
  const [error, setError] = useState("");
  const [working, setWorking] = useState(false);
  const busy = useRef(false);
  const run = (task: () => Promise<Options>) => {
    if (busy.current) return;
    busy.current = true;
    setWorking(true);
    setError("");
    flush()
      .then(task)
      .then(onApplied, (e) => setError(String(e)))
      .finally(() => {
        busy.current = false;
        setWorking(false);
      });
  };
  const ask = (name: string, task: () => Promise<Options>, before?: () => void) => {
    const go = () => { before?.(); run(task); };
    if (status?.own) setAsked({ name, go });
    else go();
  };
  return {
    error,
    working,
    apply: run,
    ask,
    question: <ReplaceOwn asked={asked} close={() => setAsked(undefined)} />,
    pick: (p: PresetInfo) => ask(p.name, () => api.presetsApply(p.id, options)),
    mine: () => run(() => api.presetsMine(options)),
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
  const { error, working, pick, undo, mine, question } = usePresetActions(flush, options, onApplied, status);
  const custom = status?.current === CUSTOM;
  const before = custom ? find(status?.chosen) : undefined;

  return (
    <section className="settings-card glass-card preset-card" data-row="Performance preset" tabIndex={-1}>
      {question}
      <div className="enhancement-header">
        <h3>Performance preset</h3>
        {status?.canUndo && (
          <button className="secondary-button" onClick={undo} disabled={locked} aria-disabled={working}>
            <Undo2 size={13} /> Undo
          </button>
        )}
      </div>
      <p className="card-description">One click sets up how the game looks. Quality is the one the others are compared with. A preset keeps your resolution, brightness, weather and controls.</p>
      {status?.reason && (
        <p className="preset-reason">
          <Sparkles size={14} />
          <span>{status.reason}</span>
        </p>
      )}
      <p className="card-description">Frame generation is {options.frameGen === "off" || options.upscaler === "off" ? "off" : "on"} now. A preset keeps your choice, but 6 GB Cards and 4 GB Cards turn it off. A new setup starts with it on, except on those two, so use the same choice when you compare presets.</p>
      {locked && <p className="inline-notice">Close the game to change the preset.</p>}
      {error && <p className="inline-notice error" role="alert">{error}</p>}
      {grouped(list).map((g) => (
        <div key={g.id} className="preset-group" role="group" aria-label={g.name}>
          <h4>{g.name}<small>{g.hint}</small></h4>
          <div className="preset-list">
            {g.presets.map((p) => {
              const active = status?.current === p.id;
              const warning = status?.tooSmall?.[p.id];
              return (
                <button key={p.id} data-row={`preset:${p.id}`} className="preset-item" aria-pressed={active} disabled={locked} aria-disabled={working} onClick={() => pick(p)}>
                  <span className="preset-head">
                    <strong>{p.name}</strong>
                    {active && <Check size={14} className="preset-check" />}
                    {status?.recommended === p.id && <span className="option-tag">Suggested for your PC</span>}
                  </span>
                  <span className="preset-text">{p.description}</span>
                  {warning && <span className="preset-warning"><TriangleAlert size={13} />{warning}</span>}
                  <span className="preset-for">Best for: {p.forWhom}</span>
                  {p.givesUp && <span className="preset-cost">{giveUp(p)}</span>}
                  {active && <span className="preset-for">{p.lines.map((l) => `${l.label}: ${l.value}`).join("  ·  ")}</span>}
                </button>
              );
            })}
          </div>
        </div>
      ))}
      <div className="preset-group" role="group" aria-label="Your own setup">
        <h4>Your own setup</h4>
        <div className="preset-list">
          <button data-row="preset:custom" className="preset-item" aria-pressed={custom} disabled={locked} onClick={onCustom}>
            <span className="preset-head">
              <strong>Custom</strong>
              {custom && <Check size={14} className="preset-check" />}
            </span>
            <span className="preset-text">Opens the settings, where you can change anything you want.</span>
            <span className="preset-for">{custom ? (status?.best && before ? `Leila fitted these settings to this PC, starting from ${before.name}.` : before ? `You are on your own setup, started from ${before.name}.` : "You are on your own setup now.") : "Starts from the preset you have now. Leila shows Custom as soon as you change how the game looks."}</span>
          </button>
          {status?.mine && (
            <button data-row="preset:mine" className="preset-item" aria-pressed={false} disabled={locked} aria-disabled={working} onClick={mine}>
              <span className="preset-head"><strong>{own.title}</strong></span>
              <span className="preset-text">{own.hint}</span>
            </button>
          )}
        </div>
      </div>
    </section>
  );
}

export function PresetQuick({ options, saved, locked, flush, onApplied, onCustom }: Props) {
  const { list, status, find } = usePresets(options, saved);
  const { error, working, pick, undo, mine, question } = usePresetActions(flush, options, onApplied, status);
  const [over, setOver] = useState("");
  const [focused, setFocused] = useState("");
  const looking = over || focused;
  const noteId = useId();
  const shown = find(looking || status?.current);
  const warning = shown && status?.tooSmall?.[shown.id];
  return (
    <div className="quick-preset" role="group" aria-label="Preset">
      {question}
      <div className="quick-preset-head">
        <span className="quick-label">
          <Sparkles size={13} />
          Preset
        </span>
        {status?.canUndo && (
          <button className="quick-undo" onClick={undo} disabled={locked} aria-disabled={working}>
            <Undo2 size={12} /> Undo
          </button>
        )}
      </div>
      {grouped(list).map((g) => (
        <div key={g.id} className="quick-preset-group" role="group" aria-label={g.name}>
          <small>{g.name}</small>
          <div className="quick-preset-list">
            {g.presets.map((p) => (
              <button key={p.id} aria-pressed={status?.current === p.id} disabled={locked} aria-disabled={working} aria-describedby={looking === p.id ? noteId : undefined}
                onClick={() => pick(p)} onMouseEnter={() => setOver(p.id)} onMouseLeave={() => setOver("")}
                onFocus={() => { setFocused(p.id); setOver(""); }} onBlur={() => setFocused("")}>
                {p.name}
                {status?.recommended === p.id && <i>Suggested</i>}
                {status?.tooSmall?.[p.id] && <TriangleAlert size={11} aria-label="May be too much for your PC" />}
              </button>
            ))}
          </div>
        </div>
      ))}
      <div className="quick-preset-group" role="group" aria-label="Your own setup">
        <small>Your own setup</small>
        <div className="quick-preset-list">
          <button aria-pressed={status?.current === CUSTOM} disabled={locked} onClick={onCustom} title="Open the settings and change anything you want.">Custom</button>
          <MineButton status={status} disabled={locked || working} onPick={mine} className="" />
        </div>
      </div>
      <small className="quick-preset-note" id={noteId}>
        {error || (shown ? <>
          {looking && <><b>{shown.name}</b><br /></>}
          {shown.description}<br />
          {warning ? <><span className="quick-preset-warning">{warning}</span><br /></> : <>Best for: {shown.forWhom}<br /></>}
          {giveUp(shown)}
        </> : status?.current === CUSTOM ? (status.best ? "Leila fitted these settings to this PC. " : "Your own setup. ") + "Press Custom to change more, or pick a preset to go back to a known one." : "")}
      </small>
    </div>
  );
}
