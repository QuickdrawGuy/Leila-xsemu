import { createContext, useContext } from "react";
import { onOff } from "../lib/options";
import { HeavyNote } from "./CardFit";

const SettingName = createContext("");

export type Note = { text: string; label?: string; act?: () => void };

export function Card({ title, description, children }: { title: string; description?: string; children: React.ReactNode }) {
  return (
    <section className="settings-card glass-card" data-card={title} tabIndex={-1}>
      <h3>{title}</h3>
      {description && <p className="card-description">{description}</p>}
      {children}
    </section>
  );
}

export function Row({ title, hint, rec, tag, blocked, note, children }: { title: string; hint?: string; rec?: string; tag?: string; blocked?: string | false; note?: Note | null; children: React.ReactNode }) {
  return (
    <div className={`setting-row ${blocked ? "row-blocked" : ""}`} role="group" aria-label={title} data-row={title} tabIndex={-1}>
      <div>
        <strong>
          {title}
          {tag && <span className="option-tag">{tag}</span>}
          {rec && <span className="option-tag">Recommended: {rec}</span>}
        </strong>
        {hint && <p>{hint}</p>}
        {blocked && <p className="row-reason">{blocked}</p>}
        <HeavyNote title={title} />
        {note && <p className="row-reason" role="status">{note.text}{note.act && <button type="button" className="text-button" onClick={note.act}>{note.label}</button>}</p>}
      </div>
      <SettingName.Provider value={title}><span className="row-control" inert={Boolean(blocked)}>{children}</span></SettingName.Provider>
    </div>
  );
}

export function Toggle({ title, hint, rec, checked, onChange, disabled, blocked }: { title: string; hint?: string; rec?: boolean; checked: boolean; onChange: (v: boolean) => void; disabled?: boolean; blocked?: string | false }) {
  return (
    <Row title={title} hint={hint} rec={rec === undefined ? undefined : onOff(rec)} blocked={blocked}>
      <button className="toggle" role="switch" aria-label={title} aria-checked={checked} onClick={() => onChange(!checked)} disabled={disabled}>
        <span />
      </button>
    </Row>
  );
}

export type Pick<T> = { value: T; label: string; disabled?: boolean; barred?: boolean };

export function Choice<T extends string | number>({ value, options, onChange, disabled, onBarred }: { value: T; options: Pick<T>[]; onChange: (v: T) => void; disabled?: boolean; onBarred?: (v: T) => void }) {
  const name = useContext(SettingName);
  if (options.length > 5 && !onBarred) return (
    <select className="pc-select" aria-label={name} value={String(value)} disabled={disabled} onChange={(e) => onChange(options.find((o) => String(o.value) === e.target.value)!.value)}>
      {options.map((o) => <option key={String(o.value)} value={String(o.value)} disabled={o.disabled}>{o.label}</option>)}
    </select>
  );
  return (
    <div className="segment-control">
      {options.map((o) => (
        <button key={String(o.value)} className={o.barred ? "barred" : undefined} aria-pressed={o.value === value} aria-disabled={o.barred || undefined} disabled={disabled || o.disabled}
          onClick={() => (o.barred ? onBarred?.(o.value) : onChange(o.value))}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function Range({ value, min, max, step, onChange, format }: { value: number; min: number; max: number; step: number; onChange: (v: number) => void; format?: (v: number) => string }) {
  return (
    <label className="range">
      <input aria-label={useContext(SettingName)} type="range" min={min} max={max} step={step} value={value} onChange={(e) => onChange(Number(e.target.value))} />
      <span>{format ? format(value) : value}</span>
    </label>
  );
}
