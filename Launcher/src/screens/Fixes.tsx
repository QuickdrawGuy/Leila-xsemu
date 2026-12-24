import { Check, Info, Monitor, RotateCcw, Search, Wrench } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Fix, Options, Report, View } from "../lib/api";
import { FIX_GROUPS } from "../lib/fixes";
import { fixOn } from "../lib/issues";
import { reveal } from "../lib/reveal";

function toggle(o: Options, key: string, on: boolean): Options {
  switch (key) {
    case "LEILA_DS_TRIGGERS": return { ...o, triggers: on ? "1" : "auto" };
    case "LEILA_FG_HUDLESS": return { ...o, hudless: on };
    default: return { ...o, fixes: { ...o.fixes, [key]: on } };
  }
}

export function Fixes({ view, report, locked, spot, onChange, onReset }: {
  view: View;
  report: Report | null;
  locked: boolean;
  spot: string;
  onChange: (o: Options) => void;
  onReset: () => void;
}) {
  const [query, setQuery] = useState("");
  const spotted = useRef<HTMLElement>(null);
  useEffect(() => reveal(spotted.current), [spot]);
  const o = view.config.options;
  const gpu = report?.specs.gpu;
  const wrongCard = (f: Fix) => (!!f.vendor && gpu?.vendor !== f.vendor) || (!!f.notVendor && gpu?.vendor === f.notVendor);
  const search = query.trim().toLowerCase();
  const groups = FIX_GROUPS.map(group => ({
    ...group,
    rows: Object.entries(group.fixes).flatMap(([key, text]) => {
      const fix = view.fixes.find(f => f.switch === key);
      const words = [group.name, text.title, text.text, text.cost, fix?.title].join(" ").toLowerCase();
      return fix && words.includes(search) ? [{ fix, ...text }] : [];
    }),
  })).filter(group => group.rows.length);
  return (
    <div className="page fixes-page">
      <header className="panel fixes-header">
        <div>
          <h1><Wrench size={22} /> Fixes</h1>
          <p>Find what you see and turn on one switch at a time. Changes apply the next time the game starts.</p>
        </div>
        <button className="secondary-button" disabled={locked} onClick={onReset}>
          <RotateCcw size={15} /> Reset all fixes to recommended
        </button>
        <label className="fix-search">
          <Search size={16} />
          <input type="search" aria-label="Search fixes" placeholder="Search problems like water, glass or NVIDIA…" value={query} onChange={e => setQuery(e.target.value)} />
        </label>
        <span className="fix-gpu"><Monitor size={15} />{gpu ? `${gpu.name} · ${Math.round(gpu.vramMb / 1024)} GB video memory` : report ? "Graphics card not found" : "Checking your graphics card…"}</span>
      </header>
      {locked && <p className="inline-notice">Close the game before changing fixes.</p>}
      {!groups.length && <p className="panel fix-empty muted">No matching fixes. Try “water”, “glass” or “NVIDIA”.</p>}
      {groups.map(({ id, name, hint, rows }) => {
        const count = rows.filter(({ fix }) => fixOn(o, fix) && !wrongCard(fix)).length;
        return (
          <section key={id} className="fix-group" aria-labelledby={`fixes-${id}`}>
            <header>
              <h2 id={`fixes-${id}`}>{name}</h2>
              <small>{hint}</small>
              {count > 0 && <span className="option-tag">{count} on</span>}
            </header>
            <div className="panel fix-list">
              {rows.map(({ fix: f, title, text, cost }) => {
                const unavailable = wrongCard(f);
                const enabled = fixOn(o, f) && !unavailable;
                const descriptionId = `description-${f.switch}`;
                const recommended = f.default && !f.manualOnly;
                const here = f.switch === spot;
                return (
                  <article key={f.switch} ref={here ? spotted : undefined} tabIndex={here ? -1 : undefined}
                    aria-label={title} className={`fix-row ${enabled ? "is-on" : ""} ${here ? "spot" : ""}`}>
                    <div>
                      <h3>{title}
                        {f.experimental && <span className="fix-badge">Experimental</span>}
                        <span className="option-tag">Recommended: {recommended ? "On" : "Off"}</span>
                      </h3>
                      <div id={descriptionId}>
                        <p>{text}</p>
                        {cost && <p className="fix-note"><Info size={13} /> {cost}</p>}
                        {unavailable && <p className="fix-note">{gpu
                          ? f.notVendor ? "Not needed on this graphics card." : "Not available on this graphics card."
                          : report ? "Leila could not read your graphics card, so this switch cannot be used." : "Checking your graphics card…"}</p>}
                      </div>
                    </div>
                    <div className="fix-control">
                      <span>{enabled && <Check size={14} />}{enabled ? "On" : "Off"}</span>
                      <button className="toggle" role="switch" aria-checked={enabled} aria-label={title}
                        aria-describedby={descriptionId} disabled={locked || unavailable}
                        onClick={() => onChange(toggle(o, f.switch, !enabled))}><span /></button>
                    </div>
                  </article>
                );
              })}
            </div>
          </section>
        );
      })}
    </div>
  );
}
