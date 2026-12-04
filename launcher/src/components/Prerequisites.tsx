import { CheckCircle2, CircleAlert, Loader2, RefreshCw, Wrench, XCircle } from "lucide-react";
import { useEffect, useState } from "react";
import { api, Check, Progress } from "../lib/api";
import { Dialog } from "./Dialog";

const FIX: Record<string, string> = { vcredist: "Install", dlss: "Download", engine: "Unpack", pagefile: "Open settings", driver: "Get driver" };

export function Prerequisites({ onClose, progress }: { onClose: () => void; progress: Progress | null }) {
  const [checks, setChecks] = useState<Check[] | null>(null);
  const [fixing, setFixing] = useState<string | null>(null);
  const [error, setError] = useState("");

  const load = () => {
    setChecks(null);
    api.prerequisites().then(setChecks).catch((e) => setError(String(e)));
  };
  useEffect(load, []);

  const fix = async (id: string) => {
    setFixing(id);
    setError("");
    try {
      await api.fix(id);
    } catch (e) {
      setError(String(e));
    }
    setFixing(null);
    load();
  };

  const live = fixing && progress?.stage === "fix" ? progress : null;
  const pct = live && live.total > 0 ? (live.current / live.total) * 100 : null;

  return (
    <Dialog title="Prerequisites" onClose={() => !fixing && onClose()}>
      <div className="dialog-body">
        <p>Anything in red must be fixed before you play.</p>
        {error && <p className="inline-notice error">{error}</p>}
        {!checks ? (
          <p className="verify-progress muted" style={{ display: "flex", gap: 10, alignItems: "center" }}>
            <Loader2 size={15} className="animate-spin" /> Checking this PC...
          </p>
        ) : (
          <div className="check-list">
            {checks.map((c) => (
              <div className="build-row" key={c.id}>
                {c.ok ? <CheckCircle2 size={18} className="ok" /> : c.required ? <XCircle size={18} className="bad" /> : <CircleAlert size={18} className="warn" />}
                <div>
                  <strong>{c.name}</strong>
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
        <button className="secondary-button" disabled={fixing != null} onClick={load}>
          <RefreshCw size={14} /> Check again
        </button>
      </div>
    </Dialog>
  );
}
