import { Check, CheckCheck, ShieldCheck, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Ask, saveList } from "../lib/workshop";
import { Dialog } from "./Dialog";
import { moment } from "./WorkshopText";

const ONE_COLUMN = 6;

export function SavePicker({ ask, onPick }: { ask: Ask; onPick: (picks: string[] | null) => void }) {
  const { rows, most, note } = saveList(ask.check);
  const half = rows.length > ONE_COLUMN ? Math.ceil(rows.length / 2) : 0;
  const [picks, setPicks] = useState<string[]>(() => (ask.picks ?? []).filter((p) => rows.some((r) => r.pick === p)).slice(0, most));
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => list.current?.querySelector("input")?.focus({ preventScroll: true }), []);
  const full = picks.length >= most;
  const chosen = rows.map((r) => r.pick).filter((p) => picks.includes(p));
  const flip = (id: string) => setPicks((now) => (now.includes(id) ? now.filter((p) => p !== id) : now.length < most ? [...now, id] : most === 1 ? [id] : now));
  const fill = () => setPicks(rows.map((r) => r.pick).filter((p) => !picks.includes(p)).slice(0, most - picks.length).concat(picks));
  return (
    <Dialog title="Which saves do you want?" dismissOnBackdrop={false} onClose={() => onPick(null)}>
      <form className="shop-ask shop-saves" onSubmit={(e) => { e.preventDefault(); if (chosen.length) onPick(chosen); }}>
        <div className="shop-saves-top">
          <p><strong translate="no">{ask.name}</strong><span id="shop-saves-note"><ShieldCheck size={14} aria-hidden="true" /> <span>{note}</span></span></p>
          <button type="button" className="text-button" onClick={() => (full ? setPicks([]) : fill())}>
            {full ? <><X size={14} /> Pick none</> : <><CheckCheck size={14} /> {most < rows.length ? `Pick ${most}` : "Pick all"}</>}
          </button>
        </div>
        <ul ref={list} className={half ? "two" : undefined} style={half ? { gridTemplateRows: `repeat(${half},auto)` } : undefined} aria-describedby="shop-saves-note">
          {rows.map((row) => {
            const on = picks.includes(row.pick);
            return (
              <li key={row.pick}>
                <label className={on ? "on" : undefined}>
                  <input type="checkbox" checked={on} disabled={!on && full && most > 1} onChange={() => flip(row.pick)}
                    onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); e.currentTarget.form?.requestSubmit(); } }} />
                  <i aria-hidden="true">{on && <Check size={13} strokeWidth={3} />}</i>
                  <span><strong translate="no" title={row.title}>{row.title}</strong><small>{row.auto && <b>Autosave</b>}{row.date > 0 && <span translate="no">{moment(row.date)}</span>}</small></span>
                </label>
              </li>
            );
          })}
        </ul>
        <footer>
          <p className="shop-picked" role="status">{chosen.length} of {rows.length} picked</p>
          <button type="button" className="secondary-button" onClick={() => onPick(null)}>Cancel</button>
          <button type="submit" className="primary-button" disabled={!chosen.length}>{chosen.length > 1 ? `Add ${chosen.length} saves` : "Add this save"}</button>
        </footer>
      </form>
    </Dialog>
  );
}
