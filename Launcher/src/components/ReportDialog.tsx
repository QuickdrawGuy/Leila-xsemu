import { FolderOpen, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { api } from "../lib/api";
import { DISCORD } from "../lib/links";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Dialog } from "./Dialog";

export function ReportDialog({ onClose }: { onClose: () => void }) {
  const [copied, setCopied] = useState<boolean | null>(null);
  const [error, setError] = useState("");
  const begun = useRef(false);
  const make = () => {
    setError("");
    setCopied(null);
    api.reportProblem().then((made) => setCopied(made.copied), (e) => setError(String(e)));
  };
  useEffect(() => {
    if (begun.current) return;
    begun.current = true;
    make();
  }, []);
  const show = () => void api.showReport().catch((e) => setError(String(e)));

  return (
    <Dialog title="Report a problem" onClose={onClose}>
      <div className="dialog-body">
        {error ? <p className="inline-notice error" role="alert">{error}</p>
          : copied === null ? <p role="status"><Loader2 size={14} className="animate-spin" /> Collecting the report on this PC…</p>
          : copied ? <p role="status">Your report is ready and copied. Paste it in our Discord with Ctrl+V. It holds no names, saves or pictures.</p>
          : <p role="status">Your report is ready. Press Show the file, then drag it into our Discord. It holds no names, saves or pictures.</p>}
        <p className="muted">Leila sends nothing by itself.</p>
        <div className="check-actions">
          {error && <button className="primary-button" onClick={make}>Try again</button>}
          <button className={error ? "secondary-button" : "primary-button"} disabled={copied === null} onClick={() => void openUrl(DISCORD).catch((e) => setError(String(e)))}>Open Discord</button>
          <button className="secondary-button" disabled={copied === null} onClick={show}><FolderOpen size={14} /> Show the file</button>
        </div>
      </div>
    </Dialog>
  );
}
