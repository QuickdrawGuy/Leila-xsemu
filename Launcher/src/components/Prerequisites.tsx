import { CheckCircle2, CircleAlert, Loader2, RefreshCw, Wrench, XCircle } from "lucide-react";
import { useEffect, useState } from "react";
import { api, Check, Progress } from "../lib/api";
import { Dialog } from "./Dialog";

const FIX: Record<string, string> = { vcredist: "Install", dlss: "Download", engine: "Unpack", pagefile: "Open settings", driver: "Get driver" };

export function Prerequisites({ onClose, progress, initial, nextLabel, onContinue }: {
  onClose: () => void; progress: Progress | null; initial?: Check[]; nextLabel?: string; onContinue?: () => void;
}) {
  const [checks, setChecks] = useState<Check[] | null>(initial ?? null);
  const blocked = checks?.some(c => !c.ok && c.required);
  const shown = onContinue ? checks?.filter(c => !c.ok) : checks;
  const [fixing, setFixing] = useState<string | null>(null);
  const [error, setError] = useState("");

  const load = () => {
    setChecks(null);
    setError("");
    api.prerequisites().then(setChecks).catch((e) => setError(String(e)));
  };
  useEffect(() => { if (!initial) load(); }, []);

  const fix = async (id: string) => {
    setFixing(id);
    setError("");
    try {
      await api.fix(id);
      load();
    } catch (e) {
      setError(String(e));
    } finally {
      setFixing(null);
    }
  };

  const live = fixing && progress?.stage === "fix" ? progress : null;
  const pct = live && live.total > 0 ? (live.current / live.total) * 100 : null;

  return (
    <Dialog title={onContinue ? "Before you start" : "Check this PC"} onClose={() => !fixing && onClose()}>
      <div className="dialog-body">
        <p>{blocked ? "Fix the required items first. The other items are only advice." : onContinue && shown?.length ? "These are only advice. You can start now." : "Checks the game, your PC and free space."}</p>
        {error && <p className="inline-notice error">{error}</p>}
        {!checks && error ? null : !checks ? (
          <p className="verify-progress muted" style={{ display: "flex", gap: 10, alignItems: "center" }}>
            <Loader2 size={15} className="animate-spin" /> Checking this PC...
          </p>
        ) : (
          <div className="check-list">
            {shown?.map((c) => (
              <div className="build-row" key={c.id}>
                {c.ok ? <CheckCircle2 size={18} className="ok" /> : c.required ? <XCircle size={18} className="bad" /> : <CircleAlert size={18} className="warn" />}
                <div>
                  <strong>{!c.ok && (c.required ? "Required · " : "Advice · ")}{c.name}</strong>
                  <small title={c.detail}>{c.detail}</small>
                </div>
                {c.fix && (
                  <button className="secondary-button" disabled={fixing != null} onClick={() => void fix(c.fix!)}>
                    {fixing === c.fix ? <Loader2 size={14} className="animate-spin" /> : <Wrench size={14} />}
                    {FIX[c.fix] ?? "Fix"}
                  </button>
                )}
              </div>
            ))}
          </div>
        )}
        {live && (
          <div className="launch-progress" style={{ maxWidth: "100%" }}>
            <div>
              <span>{live.label}</span>
              <span>{live.detail}</span>
            </div>
            <div className={`launch-track ${pct == null ? "indeterminate" : ""}`}>
              <div className="launch-fill" style={pct != null ? { width: `${pct}%` } : undefined} />
            </div>
          </div>
        )}
        <div className="check-actions">
          {onContinue && checks && !blocked && <button className="primary-button" disabled={!!fixing} onClick={onContinue}>{nextLabel}</button>}
          <button className="secondary-button" disabled={fixing != null} onClick={load}>
            <RefreshCw size={14} /> Check again
          </button>
          {onContinue && <button className="secondary-button" disabled={!!fixing} onClick={onClose}>Cancel</button>}
        </div>
      </div>
    </Dialog>
  );
}
