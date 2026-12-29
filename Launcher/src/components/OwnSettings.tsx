import { History } from "lucide-react";
import { mine as t } from "../i18n/home";
import type { PresetStatus } from "../lib/api";
import { Dialog } from "./Dialog";

export type Asked = { name: string; go: () => void } | undefined;

export function ReplaceOwn({ asked, close }: { asked: Asked; close: () => void }) {
  if (!asked) return null;
  return (
    <Dialog title={t.ask} onClose={close}>
      <div className="replace-own">
        <p>{t.text}</p>
        <div>
          <button className="secondary-button" onClick={close}>{t.stay}</button>
          <button className="primary-button" onClick={() => { close(); asked.go(); }}>{t.use}: {asked.name}</button>
        </div>
      </div>
    </Dialog>
  );
}

export function MineButton({ status, disabled, onPick, className = "text-button" }: { status?: PresetStatus; disabled?: boolean; onPick: () => void; className?: string }) {
  if (!status?.mine) return null;
  return <button type="button" className={className} title={t.hint} disabled={disabled} onClick={onPick}><History size={13} aria-hidden="true" />{t.title}</button>;
}
