import { useCallback, useEffect, useState } from "react";
import { ChevronDown, Gamepad2, Keyboard, RefreshCw, RotateCcw, Search } from "lucide-react";
import { Dialog } from "../components/Dialog";
import { api, ControlEdit, ControlPanel, Family, InputDevice } from "../lib/api";
import { families, padLabel, padRows, Row, split, stickAxis, swapSticks, usbId } from "../lib/controls";
import { BindingEditor } from "./BindingEditor";

function Sticks({ rows, disabled, update }: {
  rows: Row[]; disabled: boolean; update: (bindings: Record<string, string>) => void;
}) {
  const values = Object.fromEntries(rows.map(r => [r.id, r.value]));
  const axes = ["lx", "ly", "rx", "ry"];
  const names: Record<string, string> = { lx: "left stick sideways", ly: "left stick up and down", rx: "right stick sideways", ry: "right stick up and down" };
  const swapped: Record<string, string> = swapSticks(values);
  const isSwapped = axes.every(id => swapped[id]?.replace("!", "") === id);
  const standard = isSwapped || axes.every(id => values[id]?.replace("!", "") === id);
  return <div className="stick-options">
    <p className="muted stick-hint">Swap sticks trades the left and right stick, and each invert switch flips one stick direction. Recommended: all off.</p>
    <button className="secondary-button" aria-pressed={standard ? isSwapped : undefined}
      disabled={disabled || axes.every(id => values[id] === "none")} onClick={() => update(swapped)}>
      Swap sticks
    </button>
    {axes.map(id => {
      const current = values[id];
      const inverted = current?.startsWith("!");
      const available = stickAxis.test(current);
      return <label key={id} title={available ? undefined : "Set a whole stick here first to invert it."}>
        Invert {names[id]}
        <button className="toggle" role="switch" aria-checked={available && inverted} disabled={disabled || !available}
          onClick={() => update({ [id]: inverted ? current.slice(1) : "!" + current })}><span /></button>
      </label>;
    })}
  </div>;
}

export default function Controls({ locked, keyboardEnabled }: { locked: boolean; keyboardEnabled: boolean }) {
  const [panel, setPanel] = useState<ControlPanel>();
  const [devices, setDevices] = useState<InputDevice[]>([]);
  const [controller, setController] = useState(false);
  const [family, setFamily] = useState<Family>("xbox");
  const [device, setDevice] = useState("");
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [probeError, setProbeError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [editor, setEditor] = useState<{ row: Row; capture: boolean }>();
  const [reset, setReset] = useState(false);
  const close = useCallback(() => { setEditor(undefined); setReset(false); setError(""); }, []);

  useEffect(() => {
    if (locked) return;
    let active = true;
    setLoading(true);
    setError("");
    setProbeError("");
    setDevice("");
    setDevices([]);
    Promise.resolve().then(async () => {
      if (!active) return;
      try {
        const next = await api.controlPanel();
        if (!active) return;
        setPanel(next);
        if (!next.warning) {
          try {
            const found = await api.inputDevices();
            if (active) setDevices(found);
          } catch (e) {
            if (active) setProbeError(String(e));
          }
        }
      } catch (e) {
        if (active) { setPanel(undefined); setError(String(e)); }
      } finally {
        if (active) setLoading(false);
      }
    });
    return () => { active = false; };
  }, [locked, refresh]);

  const save = async (edit: ControlEdit) => {
    if (!panel) return;
    setSaving(true);
    setError("");
    try {
      setPanel(await api.editControls(panel.controls_file, edit));
      close();
      if (edit.kind === "reset") { setDevice(""); setQuery(""); }
    } catch (e) {
      setError(String(e));
    } finally { setSaving(false); }
  };

  const disabled = locked || loading || saving;
  const connected = devices.filter(d => d.family === family);
  const byId = new Map(connected.filter(usbId).map(d => [usbId(d), d]));
  const offline = Object.keys(panel?.profiles ?? {}).filter(k => /^device [\da-f]{4}:[\da-f]{4}$/.test(k))
    .map(k => k.slice(7)).filter(id => !devices.some(d => usbId(d) === id));
  const raw = byId.get(device)?.backend === "sdl_joystick";
  const update = (bindings: Record<string, string | null>) =>
    save({ kind: "controller", family, device: device || null, raw, bindings });
  const bind = (id: string, value: string | null) =>
    controller ? update({ [id]: value }) : save({ kind: "keyboard", id, value });
  const rows: Row[] = !panel ? [] : controller ? padRows(panel, family, device, raw)
    : panel.keyboard_actions.map(a => ({ ...a, kind: "keyboard", value: panel.keyboard[a.id] }));
  const shown = rows.filter(r => [r.id, r.label, r.value].join(" ").toLowerCase().includes(query.trim().toLowerCase()));
  const label = (source: string) => {
    if (source.toLowerCase() === "none") return "Unbound";
    const action = controller && panel?.pad_actions.find(a => a.id === source);
    return action ? padLabel(action, family) : source;
  };
  const tab = (pad: boolean) => { setController(pad); setQuery(""); };
  const warning = panel?.warning || probeError;
  return <div className="page fixes-page controls-page">
    <header className="panel fixes-header">
      <div>
        <h1><Keyboard size={22} /> Controls</h1>
        <p>Pick any action to change its key or button. Changes apply the next time the game starts.</p>
      </div>
      <button className="secondary-button" disabled={!panel || disabled} onClick={() => setReset(true)}>
        <RotateCcw size={15} /> Reset all to default
      </button>
      <div className="segment-control" role="group" aria-label="Input type">
        <button aria-pressed={!controller} onClick={() => tab(false)}><Keyboard size={15} /> Keyboard &amp; Mouse</button>
        <button aria-pressed={controller} onClick={() => tab(true)}><Gamepad2 size={16} /> Controller</button>
      </div>
      <label className="fix-search">
        <Search size={16} /><input type="search" aria-label="Search bindings" placeholder="Search bindings…" value={query} onChange={e => setQuery(e.target.value)} />
      </label>
    </header>
    {locked ? <p className="inline-notice">Close the game before changing controls.</p> :
      loading ? <p className="muted" role="status">Reading controls and checking devices…</p> :
      (warning || (error && !editor && !reset)) && <div role="alert" className="inline-notice">
        {error || warning} {warning && "You can still choose bindings from the list."}
        <button className="text-button" onClick={() => setRefresh(n => n + 1)}>Retry</button>
      </div>}
    {!controller && !keyboardEnabled && <p className="inline-notice">Turn on Mouse and keyboard in Settings to use these keys.</p>}
    {panel && <>
      {controller && panel.controller_warning && <p className="inline-notice" role="alert">{panel.controller_warning}</p>}
      {controller && <section className="panel controller-options">
        <div className="controller-profile">
          <div className="segment-control" role="group" aria-label="Controller family">
            {(Object.keys(families) as Family[]).map(f => <button key={f} aria-pressed={family === f}
              onClick={() => { setFamily(f); setDevice(""); }}>{families[f]}</button>)}
          </div>
          <select className="pc-select" aria-label="Controller device" value={device} disabled={disabled}
            onChange={e => setDevice(e.target.value)}>
            <option value="">All {families[family]} controllers</option>
            {[...byId].map(([id, d]) => <option value={id} key={id}>{d.name} · {id}</option>)}
            {connected.filter(d => !usbId(d)).map((d, i) => <option disabled key={i}>{d.name} · cannot be set on its own</option>)}
            {offline.map(id => <option key={id} value={id}>Saved device · {id} (offline)</option>)}
          </select>
          <button className="icon-button" disabled={disabled} aria-label="Refresh devices" title="Refresh devices"
            onClick={() => setRefresh(n => n + 1)}><RefreshCw size={15} /></button>
        </div>
        <p className="muted">{device
          ? "These settings are only for this exact controller. Reset a row to use the general setting."
          : "Choose which button on your controller does each job. Settings for one exact controller win over these."}
          {family === "playstation" && " Includes DualSense and DualShock."}
          {family === "generic" && " For other controllers, press each button to set it up."}
        </p>
        <Sticks rows={rows} disabled={disabled} update={update} />
      </section>}
      <section className="panel fix-list" aria-label="Bindings">
        <div className="binding-row binding-head">
          <span>{controller ? "Controller button" : "Action"}</span><span>Current binding</span>
        </div>
        {shown.map(row => <article className="binding-row" key={row.id}>
          <h2>{row.label}</h2>
          <button className="binding-value" disabled={disabled} aria-label={"Choose from list for " + row.label}
            title={row.value} onClick={() => setEditor({ row, capture: false })}>
            <span>{split(row.value).map(label).join(" / ")}</span><ChevronDown size={14} />
          </button>
          <button className="secondary-button" disabled={disabled} onClick={() => setEditor({ row, capture: !panel.warning })}>Change</button>
          <button className="text-button" disabled={disabled} onClick={() => bind(row.id, null)}><RotateCcw size={13} /> Reset to default</button>
        </article>)}
        {!shown.length && <p className="muted">No matching bindings.</p>}
      </section>
      <p className="muted save-location">{controller ? panel.controls_file.replace(/controls\.ini$/i, "controller-remaps.ini") : panel.controls_file}</p>
      {editor && <BindingEditor row={editor.row} capture={editor.capture} rows={rows}
        family={family} device={device} pad={controller ? panel.pad_actions : undefined} saving={saving}
        error={error} onSave={v => bind(editor.row.id, v)} onClose={close} />}
      {reset && <Dialog title="Reset all controls?" onClose={saving ? () => {} : close}>
        <div className="dialog-body">
          <p>This brings back the standard keyboard and mouse keys and clears every controller change, including those for one exact controller.</p>
          {error && <p className="inline-notice error" role="alert">{error}</p>}
          <div className="source-options">
            <button className="secondary-button" disabled={saving} onClick={close}>Cancel</button>
            <button className="primary-button" disabled={saving} onClick={() => save({ kind: "reset" })}>Reset all to default</button>
          </div>
        </div>
      </Dialog>}
    </>}
  </div>;
}
