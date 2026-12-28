import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open, save } from "../text/dialog";
import { askedLanguage, language } from "../text/say";
import { Download, FolderOpen, Upload, Archive, Search, RotateCcw } from "lucide-react";
import { useEffect, useState } from "react";
import { api, Options, SaveBackup, SaveInstall, SavePreview, SaveSlot } from "../lib/api";

type Note = { ok: boolean; text: string } | null;

const SETTINGS = {
  title: "In-game settings",
  about: "Save the options you set inside the game to a file, or load them from one. Brightness, HDR, motion blur and the options shared with the launcher, such as game language and aiming speed, are kept. For the rest, the launcher wins when the game starts.",
  name: "leila-settings.ini",
  filter: "Leila settings",
};

const when = (secs: number) =>
  secs ? new Date(secs * 1000).toLocaleString(askedLanguage() === "auto" ? undefined : language(), { dateStyle: "medium", timeStyle: "short" }) : "unknown date";

function compare(s: SaveSlot) {
  if (s.mine === null) return "Not in Leila yet";
  if (s.date > s.mine + 2) return `Newer than yours (${when(s.mine)})`;
  if (s.date + 2 < s.mine) return `Older than yours (${when(s.mine)})`;
  return "Same as yours";
}

function SettingsBlock() {
  const [note, setNote] = useState<Note>(null);
  const [working, setWorking] = useState(false);

  const run = async (isImport: boolean) => {
    let path: string | string[] | null;
    const filters = [{ name: SETTINGS.filter, extensions: ["ini"] }];
    try {
      path = isImport
        ? await open({ multiple: false, directory: false, title: "Import in-game settings", filters })
        : await save({ title: "Export in-game settings", defaultPath: SETTINGS.name, filters });
    } catch (e) {
      setNote({ ok: false, text: `The file window could not open: ${String(e)}` });
      return;
    }
    if (!path || Array.isArray(path)) return;
    setWorking(true);
    setNote(null);
    try {
      const r = await api.share("settings", isImport, path);
      const skipped = r.skipped ? ` Skipped ${r.skipped} unsupported or machine-specific entries.` : "";
      setNote({
        ok: true,
        text: isImport
          ? `${r.count} settings will apply the next time you start the game.${skipped}${r.backup ? " Your current settings are backed up." : ""}`
          : `Exported ${r.count} settings.${skipped}`,
      });
    } catch (e) {
      setNote({ ok: false, text: String(e) });
    } finally {
      setWorking(false);
    }
  };

  return (
    <section className="settings-card glass-card share-block" data-row="In-game settings" tabIndex={-1}>
      <h3>{SETTINGS.title}</h3>
      <p className="card-description">{SETTINGS.about}</p>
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

function SavesBlock({ savesDir, onOpen, onChanged }: { savesDir: string; onOpen: (which: string) => void; onChanged: () => void }) {
  const [note, setNote] = useState<Note>(null);
  const [working, setWorking] = useState(false);
  const [installs, setInstalls] = useState<SaveInstall[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [source, setSource] = useState<{ path: string; preview: SavePreview } | null>(null);
  const [setIndex, setSetIndex] = useState(0);
  const [picks, setPicks] = useState<string[]>([]);
  const [confirmAll, setConfirmAll] = useState(false);
  const [dropping, setDropping] = useState(false);

  const fail = (e: unknown) => setNote({ ok: false, text: String(e) });

  const pickSet = (preview: SavePreview, i: number) => {
    setSetIndex(i);
    setPicks(preview.sets[i].slots.filter((s) => s.pick).map((s) => s.id));
    setConfirmAll(false);
  };

  const choose = async (path: string) => {
    setNote(null);
    try {
      const preview = await api.previewSaves(path);
      setSource({ path, preview });
      pickSet(preview, preview.chosen);
    } catch (e) {
      setSource(null);
      fail(e);
    }
  };

  useEffect(() => {
    let stop: (() => void) | undefined;
    let gone = false;
    void getCurrentWebview()
      .onDragDropEvent((e) => {
        const p = e.payload;
        if (p.type === "drop") {
          setDropping(false);
          if (p.paths[0]) void choose(p.paths[0]);
        } else {
          setDropping(p.type !== "leave");
        }
      })
      .then((f) => (gone ? f() : (stop = f)));
    return () => {
      gone = true;
      stop?.();
    };
  }, []);

  const browse = async (directory: boolean) => {
    try {
      const path = await open({
        multiple: false,
        directory,
        title: directory ? "Pick a folder with saves" : "Pick a saves ZIP",
        filters: directory ? undefined : [{ name: "ZIP", extensions: ["zip"] }],
      });
      if (typeof path === "string") await choose(path);
    } catch (e) {
      fail(e);
    }
  };

  const search = async () => {
    setSearching(true);
    try {
      setInstalls(await api.findSaves());
    } catch (e) {
      fail(e);
    } finally {
      setSearching(false);
    }
  };

  const bring = async (replaceAll: boolean) => {
    if (!source) return;
    if (replaceAll && !confirmAll) {
      setConfirmAll(true);
      return;
    }
    setWorking(true);
    setNote(null);
    try {
      const r = await api.importSaves(source.path, source.preview.sets[setIndex].id, picks, replaceAll);
      setNote({ ok: true, text: `Imported ${r.count} ${r.count === 1 ? "save" : "saves"}.${r.backup ? " Your previous saves are backed up." : ""}` });
      setSource(null);
      onChanged();
    } catch (e) {
      fail(e);
    } finally {
      setWorking(false);
      setConfirmAll(false);
    }
  };

  const exportTo = async (folder: boolean) => {
    try {
      const path = folder
        ? await open({ directory: true, title: "Pick where to put the saves folder" })
        : await save({ title: "Export saves", defaultPath: "leila-saves.zip", filters: [{ name: "Leila saves", extensions: ["zip"] }] });
      if (typeof path !== "string") return;
      setWorking(true);
      setNote(null);
      const r = await api.share(folder ? "folder" : "saves", false, path);
      setNote({
        ok: true,
        text: folder
          ? `Exported ${r.count} saves to ${r.file}. Copy its data folder into the other install.`
          : `Exported ${r.count} save files.`,
      });
    } catch (e) {
      fail(e);
    } finally {
      setWorking(false);
    }
  };

  const backup = async () => {
    setWorking(true);
    try {
      const r = await api.backup();
      setNote({ ok: true, text: `Saved ${r.count} files to ${r.file}` });
      onChanged();
    } catch (e) {
      fail(e);
    } finally {
      setWorking(false);
    }
  };

  const set = source?.preview.sets[setIndex];
  return (
    <section className="settings-card glass-card share-block" data-row="Saves" tabIndex={-1}>
      <h3>Saves</h3>
      <p className="card-description">Bring saves from another install, or take yours elsewhere. Leila backs up your saves before each change.</p>
      <p className="save-location" translate="no">{savesDir}</p>
      <div className="share-actions">
        <button className="settings-link" onClick={() => onOpen("saves")}>Open saves <FolderOpen size={15} /></button>
        <button className="settings-link" disabled={working} onClick={() => void backup()}>Back up now <Archive size={15} /></button>
        <button className="settings-link" disabled={working} onClick={() => void exportTo(false)}>Export as ZIP <Upload size={15} /></button>
        <button className="settings-link" disabled={working} onClick={() => void exportTo(true)}>Export as folder <Upload size={15} /></button>
      </div>

      <h4 className="save-head">Bring saves in</h4>
      <div className="share-actions">
        <button className="settings-link" disabled={searching} onClick={() => void search()}>
          {searching ? "Looking…" : "Find saves on this PC"} <Search size={15} />
        </button>
        <button className="settings-link" onClick={() => void browse(false)}>Pick a ZIP <Download size={15} /></button>
        <button className="settings-link" onClick={() => void browse(true)}>Pick a folder <FolderOpen size={15} /></button>
      </div>
      {installs && (installs.length ? (
        <ul className="save-list" aria-label="Other installs">
          {installs.map((i) => (
            <li key={i.path}>
              <span className="save-what" translate="no">{i.name}<small translate="no">{i.path}</small></span>
              <small>{i.slots} {i.slots === 1 ? "slot" : "slots"}, {when(i.newest)}</small>
              <button onClick={() => void choose(i.path)}>Choose</button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="share-note share-error">No other installs found. Pick a ZIP or folder instead.</p>
      ))}
      <p className={dropping ? "save-drop active" : "save-drop"}>Or drop a ZIP or folder on this window.</p>

      {source && set && (
        <div className="save-preview">
          <p className="save-location" translate="no">{source.path}</p>
          {source.preview.sets.length > 1 && (
            <label className="save-set">
              These saves are from {source.preview.sets.length} profiles. Pick one:
              <select className="pc-select" value={setIndex} onChange={(e) => pickSet(source.preview, Number(e.target.value))}>
                {source.preview.sets.map((s, i) => (
                  <option key={s.id} value={i}>{s.slots.length} saves, newest {when(s.newest)}</option>
                ))}
              </select>
            </label>
          )}
          <ul className="save-list" aria-label="Saves to import">
            {set.slots.map((s) => (
              <li key={s.id}>
                <label>
                  <input
                    type="checkbox"
                    checked={picks.includes(s.id)}
                    onChange={(e) => setPicks(e.target.checked ? [...picks, s.id] : picks.filter((p) => p !== s.id))}
                  />
                  <span className="save-what">{s.name}<small>{when(s.date)}</small></span>
                  <small className={s.mine !== null && s.date + 2 < s.mine ? "save-older" : undefined}>{compare(s)}</small>
                </label>
              </li>
            ))}
          </ul>
          <div className="share-actions">
            <button className="settings-link" disabled={working || !picks.length} onClick={() => void bring(false)}>
              Import {picks.length} selected <Download size={15} />
            </button>
            <button className="settings-link" disabled={working} onClick={() => void bring(true)}>
              {confirmAll ? "Yes, replace all my saves" : "Replace all my saves"} <RotateCcw size={15} />
            </button>
            <button className="settings-link" disabled={working} onClick={() => setSource(null)}>Cancel</button>
          </div>
        </div>
      )}
      {note && <p className={note.ok ? "share-note" : "share-note share-error"} role="status">{note.text}</p>}
    </section>
  );
}

function BackupsBlock({ backups, onOpen, onChanged }: { backups: SaveBackup[]; onOpen: (which: string) => void; onChanged: () => void }) {
  const [ask, setAsk] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const [working, setWorking] = useState(false);
  const [note, setNote] = useState<Note>(null);

  const restore = async (file: string) => {
    if (ask !== file) {
      setAsk(file);
      return;
    }
    setWorking(true);
    setNote(null);
    try {
      const r = await api.share("saves", true, file);
      setNote({ ok: true, text: `Restored ${r.count} save files.${r.backup ? " The saves you had are backed up too." : ""}` });
      onChanged();
    } catch (e) {
      setNote({ ok: false, text: String(e) });
    } finally {
      setWorking(false);
      setAsk(null);
    }
  };

  const shown = all ? backups : backups.slice(0, 5);
  return (
    <section className="settings-card glass-card share-block" data-row="Backups" tabIndex={-1}>
      <h3>Backups</h3>
      <p className="card-description">
        Leila backs up your saves each time you start the game, if they changed, and keeps the 30 newest. Restore puts your saves back as they were then. In-game settings backups are in the same folder.
      </p>
      {backups.length ? (
        <ul className="save-list" aria-label="Save backups">
          {shown.map((b) => (
            <li key={b.file}>
              <span className="save-what">{when(b.date)}<small>{b.slots} {b.slots === 1 ? "save" : "saves"}</small></span>
              <button disabled={working} onClick={() => void restore(b.file)}>{ask === b.file ? "Yes, restore" : "Restore"}</button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="share-note share-error">No backups yet.</p>
      )}
      <div className="share-actions">
        {backups.length > 5 && (
          <button className="settings-link" onClick={() => setAll(!all)}>{all ? "Show fewer" : `Show all ${backups.length}`}</button>
        )}
        <button className="settings-link" onClick={() => onOpen("backups")}>
          Open backups <FolderOpen size={15} />
        </button>
      </div>
      {note && <p className={note.ok ? "share-note" : "share-note share-error"} role="status">{note.text}</p>}
    </section>
  );
}

export function SharePanel({ onChange, flush, savesDir, onOpen }: {
  onChange: (o: Options) => void;
  flush: () => Promise<void>;
  savesDir: string;
  onOpen: (which: string) => void;
}) {
  const [backups, setBackups] = useState<SaveBackup[]>([]);
  const refresh = () => void api.saveBackups().then(setBackups, () => setBackups([]));
  useEffect(refresh, []);
  const [message, setMessage] = useState("");
  const profile = async (isImport: boolean) => {
    try {
      const filters = [{ name: "Leila launcher profile", extensions: ["json"] }];
      const path = isImport ? await open({ filters }) : await save({ defaultPath: "leila-profile.json", filters });
      if (typeof path !== "string") return;
      await flush();
      const options = await api.profile(path, isImport);
      if (isImport) {
        onChange(options);
        await flush();
      }
      setMessage(isImport ? "Launcher profile applied." : "Launcher profile exported.");
    } catch (e) {
      setMessage(String(e));
    }
  };
  return (
    <>
      <section className="settings-card glass-card share-block" data-row="Launcher profile" tabIndex={-1}>
        <h3>Launcher profile</h3>
        <p className="card-description">Save all your launcher options to a file, or load them from one. Loading replaces your current options, but keeps your theme and folders.</p>
        <div className="share-actions">
          <button className="settings-link" onClick={() => void profile(false)}>Export profile <Upload size={15} /></button>
          <button className="settings-link" onClick={() => void profile(true)}>Import profile <Download size={15} /></button>
        </div>
        {message && <p className="share-note" role="status">{message}</p>}
      </section>
      <SavesBlock savesDir={savesDir} onOpen={onOpen} onChanged={refresh} />
      <SettingsBlock />
      <BackupsBlock backups={backups} onOpen={onOpen} onChanged={refresh} />
    </>
  );
}
