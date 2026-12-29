import { useContext } from "react";
import { fit as t } from "../i18n/home";
import { api, Options, View } from "../lib/api";
import { HeavyRows, useCardFit } from "../lib/fit";
import { usePresetActions } from "./PresetPicker";

const gb = (mb: number) => (mb / 1024).toFixed(1);

export function CardFitLine({ view, locked, flush, onApplied }: { view: View; locked: boolean; flush: () => Promise<void>; onApplied: (o: Options) => void }) {
  const o = view.config.options;
  const fit = useCardFit(o, view);
  const { error, working, apply } = usePresetActions(flush, o, onApplied);
  if (!fit) return null;
  const [title, text] = t.lights[fit.light];
  return (
    <div className="card-fit" data-light={fit.light} data-row="Fits your card" tabIndex={-1} role="status">
      <i aria-hidden="true" />
      <div>
        <strong>{title}</strong>
        <small>{text} {`Estimate: this needs about ${gb(fit.needsMb)} GB. Your card can give the game about ${gb(fit.roomMb)} GB.`}</small>
        {fit.changes.length > 0 && (
          <small><b>{t.would}</b>{fit.changes.map(([row, value]) => <span key={row}>{row}: {value}</span>)}</small>
        )}
        {error && <small className="best-error" role="alert">{error}</small>}
      </div>
      {fit.changes.length > 0 && <button className="secondary-button" disabled={locked} aria-disabled={working} onClick={() => apply(() => api.fitApply(o))}>{t.act}</button>}
    </div>
  );
}

export function HeavyNote({ title }: { title: string }) {
  const { rows, over, act } = useContext(HeavyRows);
  if (!rows.includes(title)) return null;
  return <p className={`row-heavy ${over ? "over" : ""}`}><i aria-hidden="true" />{over ? t.heavy.over : t.heavy.tight}{act && <button type="button" className="text-button" onClick={act}>{t.act}</button>}</p>;
}
