import { CheckCheck, ChevronDown, Copy, FileArchive, FolderOpen } from "lucide-react";
import { HELP } from "../lib/help";

export function Help({ onOpen, onCopy, onCheck, onReport }: { onOpen: () => void; onCopy: () => void; onCheck: () => void; onReport: () => void }) {
  return (
    <div className="page help-page">
      <section className="panel help-intro" data-row="diagnostics" tabIndex={-1}>
        <h1>Help & diagnostics</h1>
        <div className="check-actions">
          <button className="secondary-button" onClick={onCheck}><CheckCheck size={16} /> Check this PC</button>
          <button className="secondary-button" onClick={onOpen}><FolderOpen size={16} /> Open logs</button>
          <button className="secondary-button" onClick={onCopy}><Copy size={16} /> Copy diagnostics</button>
          <button className="primary-button" onClick={onReport}><FileArchive size={16} /> Report a problem</button>
        </div>
        <p className="muted">Report a problem makes one file with what a helper needs, like your settings, the last logs and a check of this PC. It holds no names, saves or pictures.</p>
        <p className="muted">Copies your hardware, Leila version, settings and the latest error so you can share them. Nothing is sent.</p>
      </section>
      <section className="panel questions">
        {HELP.map(({ id, title, text }) => <details key={id} data-row={id} tabIndex={-1}>
          <summary>{title}<ChevronDown size={16} /></summary>
          <p>{text}</p>
        </details>)}
      </section>
    </div>
  );
}
