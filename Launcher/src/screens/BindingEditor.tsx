import { useEffect, useRef, useState } from "react";
import { Plus, X } from "lucide-react";
import { Dialog } from "../components/Dialog";
import { api, Captured, Family, PadAction } from "../lib/api";
import { capturedSource, conflicts, keyboardGroups, padLabel, Row, split } from "../lib/controls";

function SourcePicker({ value, pad, family, onChange }: {
  value: string; pad?: PadAction[]; family: Family; onChange: (value: string) => void;
}) {
  if (!pad) {
    const current = value.toUpperCase().replace(/^0X/, "0x");
    return <select className="pc-select" aria-label="Key or mouse button" value={current} onChange={e => onChange(e.target.value)}>
      {!Object.values(keyboardGroups).flat().includes(current) && <option value={current}>{value}</option>}
      {Object.entries(keyboardGroups).map(([group, list]) => <optgroup key={group} label={group}>
        {list.map(key => <option key={key} value={key}>{key}</option>)}
      </optgroup>)}
    </select>;
  }

  const [source, index, hat] = value.replace(/^[~!]+|[+-]$/g, "").split(".");
  const axis = source === "raw_axis" || pad.some(a => a.id === source && a.kind === "axis");
  const trigger = pad.some(a => a.id === source && a.kind === "trigger");
  const modifier = value.match(/^[~!]*/)?.[0] ?? "";
  const direction = value.match(/[+-]$/)?.[0] ?? "";
  const base = value.slice(modifier.length, direction ? -1 : undefined);
  const extra: Record<string, string> = {
    raw_button: "Button number", raw_axis: "Stick or pedal number", raw_hat: "D-pad number", sdl_button: "Extra button",
  };
  return <>
    <select className="pc-select" aria-label="Controller source" value={source} onChange={e => {
      const next = e.target.value;
      onChange(next === "raw_hat" ? "raw_hat.0.up" : extra[next] ? next + ".0" : next);
    }}>
      {pad.map(a => <option key={a.id} value={a.id}>{padLabel(a, family)}</option>)}
      <optgroup label="Other controllers">
        {Object.entries(extra).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
      </optgroup>
    </select>
    {index && <select className="pc-select" aria-label="Input number" value={index}
      onChange={e => onChange(modifier + source + "." + e.target.value + (hat ? "." + hat : "") + direction)}>
      {Array.from({ length: source === "sdl_button" ? 26 : 256 }, (_, i) =>
        <option key={i} value={i}>{source === "sdl_button" && i === 20 ? "20 · Touchpad" : i}</option>)}
    </select>}
    {hat && <select className="pc-select" aria-label="D-pad direction" value={hat}
      onChange={e => onChange(source + "." + index + "." + e.target.value + direction)}>
      {["up", "right", "down", "left"].map(d => <option key={d} value={d}>{d}</option>)}
    </select>}
    {(axis || trigger) && <select className="pc-select" aria-label="Axis mode" value={modifier}
      onChange={e => onChange(e.target.value + base + direction)}>
      <option value="">Normal</option><option value="!">Inverted</option>
      {axis && <><option value="~">Pedal</option><option value="~!">Inverted pedal</option></>}
    </select>}
    <select className="pc-select" aria-label="Direction" value={direction}
      onChange={e => onChange(modifier + base + e.target.value)}>
      <option value="">Full</option><option value="+">Positive (+)</option><option value="-">Negative (−)</option>
    </select>
  </>;
}

export function BindingEditor({ row, rows, pad, family, device, capture, saving, error, onSave, onClose }: {
  row: Row; rows: Row[]; pad?: PadAction[]; family: Family; device: string; capture: boolean;
  saving: boolean; error: string; onSave: (value: string) => void; onClose: () => void;
}) {
  const [parts, setParts] = useState(() => row.value.toLowerCase() === "none" ? [] : split(row.value));
  const [listening, setListening] = useState(capture);
  const [message, setMessage] = useState("");
  const first = pad ? "a" : "A";
  const single = !pad && ["aim_key", "shoot_key", "handbrake", "right_stick_mouse"].includes(row.id);
  const value = parts.join(", ") || "none";
  const shared = conflicts(rows, row, value);
  const request = useRef<Promise<Captured | null> | null>(null);

  useEffect(() => {
    if (!listening) return;
    let active = true;
    const stop = () => {
      active = false;
      onClose();
    };
    const key = (e: KeyboardEvent) => {
      e.preventDefault();
      if (e.key === "Escape") stop();
    };
    window.addEventListener("keydown", key, true);
    window.addEventListener("blur", stop);
    Promise.resolve().then(async () => {
      if (!active) return;
      try {
        request.current = api.captureInput();
        const input = await request.current;
        if (!active) return;
        if (!input) setMessage("Nothing was pressed in time. Try again or choose from the list.");
        else if (input.vk === 27) onClose();
        else setParts([capturedSource(input, row, family, device)]);
      } catch (e) {
        if (active) setMessage(String(e) + " Try again or choose from the list.");
      } finally {
        request.current = null;
        if (active) setListening(false);
      }
    });
    return () => {
      active = false;
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("blur", stop);
      if (request.current) void api.cancelCapture();
    };
  }, [listening, row, family, device, onClose]);

  return <Dialog title={row.label} dismissOnBackdrop={!listening} onClose={saving ? () => {} : onClose}>
    <div className="dialog-body binding-editor" onContextMenu={e => e.preventDefault()}>
      {listening ? <>
        <strong role="status">Press a button or key… Esc to cancel</strong>
        <p>{pad ? "Use the selected controller. Move a stick or press a button to use it." : "You can also press a mouse button."}</p>
      </> : <>
        {message && <p className="inline-notice" role="alert">{message}</p>}
        <p>Current binding · <strong>{row.value}</strong></p>
        {!parts.length && <strong>Unbound</strong>}
        {parts.map((part, i) => <div key={i} className="source-options">
          <SourcePicker value={part} pad={pad} family={family}
            onChange={v => setParts(parts.map((p, n) => n === i ? v : p))} />
          <button className="icon-button" aria-label="Remove input" onClick={() => setParts(parts.filter((_, n) => n !== i))}><X size={15} /></button>
        </div>)}
        <div className="source-options">
          {(!single || !parts.length) && <button className="text-button" onClick={() => setParts([...parts, first])}><Plus size={14} /> Add input</button>}
          {!!parts.length && <button className="text-button" onClick={() => setParts([])}>Unbind</button>}
        </div>
        {!!shared.length && <p role="alert" className="inline-notice">Already used by {shared.join(", ")}. Saving keeps the other bindings too.</p>}
        {error && <p role="alert" className="inline-notice error">{error}</p>}
        <footer className="source-options">
          <button className="secondary-button" disabled={saving} onClick={() => { setMessage(""); setListening(true); }}>Press a button instead</button>
          <button className="primary-button" disabled={saving} onClick={() => onSave(value)}>Save binding</button>
        </footer>
      </>}
    </div>
  </Dialog>;
}
