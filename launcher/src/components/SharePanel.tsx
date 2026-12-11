import { open, save } from "@tauri-apps/plugin-dialog";
import { Download, FolderOpen, Upload } from "lucide-react";
import { useState } from "react";
import { api } from "../lib/api";

type Kind = "settings" | "saves";

const KINDS: Record<Kind, { title: string; about: string; name: string; ext: string; filter: string }> = {
  settings: {
    title: "In-game settings",
    about: "Everything you set in the F1 menu, in one small file you can send to a friend. Folders and anything specific to your PC stay out.",
    name: "leila-settings.ini",
    ext: "ini",
    filter: "Leila settings",
  },
  saves: {
    title: "Saves",
    about: "Your game progress in one file, to keep a copy or move it to another PC. Every import checks the file and backs up the saves you have first.",
    name: "leila-saves.zip",
    ext: "zip",
    filter: "Leila saves",
  },
};

function Block({ kind }: { kind: Kind }) {
  const k = KINDS[kind];
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const [working, setWorking] = useState(false);

  const run = async (isImport: boolean) => {
    let path: string | string[] | null;
    try {
      path = isImport
        ? await open({ multiple: false, directory: false, title: `Import ${k.title.toLowerCase()}`, filters: [{ name: k.filter, extensions: [k.ext] }] })
        : await save({ title: `Export ${k.title.toLowerCase()}`, defaultPath: k.name, filters: [{ name: k.filter, extensions: [k.ext] }] });
    } catch (e) {
      setNote({ ok: false, text: `The file window could not open: ${String(e)}` });
      return;
    }
    if (!path || Array.isArray(path)) return;
    setWorking(true);
    setNote(null);
    try {
      const r = await api.share(kind, isImport, path);
      const what = kind === "settings" ? "settings" : "save files";
      if (!isImport) {
        setNote({ ok: true, text: `Exported ${r.count} ${what}.` });
      } else if (kind === "settings") {
        setNote({ ok: true, text: `${r.count} settings ready: they apply the next time you start the game.${r.backup ? " Your current settings are backed up." : ""}` });
      } else {
        setNote({ ok: true, text: `Imported ${r.count} save files.${r.backup ? " Your previous saves are backed up." : ""}` });
      }
    } catch (e) {
      setNote({ ok: false, text: String(e) });
    } finally {
      setWorking(false);
    }
  };

  return (
    <section className="settings-card glass-card share-block">
      <h3>{k.title}</h3>
      <p className="card-description">{k.about}</p>
      <div className="share-actions">
        <button className="settings-link" disabled={working} onClick={() => run(false)}>
          Export <Upload size={15} />
        </button>
        <button className="settings-link" disabled={working} onClick={() => run(true)}>
          Import <Download size={15} />
        </button>
      </div>
      {note && <p className={note.ok ? "share-note" : "share-note share-error"}>{note.text}</p>}
    </section>
  );
}

export function SharePanel() {
  return (
    <>
      <Block kind="settings" />
      <Block kind="saves" />
      <section className="settings-card glass-card share-block">
        <h3>Backups</h3>
        <p className="card-description">Each import keeps the last ten copies of what it replaced, in the backups folder of your game data.</p>
        <div className="share-actions">
          <button className="settings-link" onClick={() => api.openFolder("backups")}>
            Open backups <FolderOpen size={15} />
          </button>
        </div>
      </section>
    </>
  );
}
