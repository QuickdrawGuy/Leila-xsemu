import { openUrl } from "@tauri-apps/plugin-opener";
import { ExternalLink, FilePlus2, Heart, HardDriveDownload, Info, PackageOpen, RefreshCw, Search, SearchX, Store, WifiOff, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { DiscordMark } from "../components/Brands";
import { Dialog } from "../components/Dialog";
import { Toggle } from "../components/SettingRow";
import { AskView } from "../components/WorkshopAsk";
import { Card } from "../components/WorkshopCard";
import { ItemView } from "../components/WorkshopItem";
import { SavePicker } from "../components/WorkshopSaves";
import { api, onWorkshop } from "../lib/api";
import { DISCORD } from "../lib/links";
import type { Jump } from "../lib/reveal";
import { choosing, count, createShop, FIRST_LOOK, kindOf, KINDS, Look, NEWEST, OWN_FILE, pick, Section } from "../lib/workshop";
import { open } from "../text/dialog";
import { say, useLanguage } from "../text/say";

const shop = createShop({
  state: api.workshopState, install: api.workshopInstall, stop: api.workshopStop, turn: api.workshopTurn,
  remove: api.workshopRemove, like: api.workshopLike, addFile: api.workshopAddFile,
});
void onWorkshop(shop.progress).catch(() => {});

const TOLD = "workshop-own-file";
const LONG = 6;
let kept: Look = FIRST_LOOK;

export default function Workshop({ jump, locked, told, onTold, onNotice, onProblem, flush, onChanged }: { jump: Jump; locked: boolean; told: boolean; onTold: () => void; onNotice: (text: string) => void; onProblem: (text: string) => void; flush: () => Promise<unknown>; onChanged: () => void }) {
  const { view, loading, error, work, asks } = useSyncExternalStore(shop.watch, shop.now);
  const [look, setLook] = useState(kept);
  const [openId, setOpenId] = useState("");
  const [warn, setWarn] = useState(false);
  const [away, setAway] = useState(false);
  const top = useRef<HTMLDivElement>(null);
  const spoken = useLanguage();
  const change = (next: Partial<Look>) => setLook((now) => (kept = { ...now, ...next }));

  useEffect(() => { shop.tell({ notice: onNotice, problem: onProblem, before: flush, changed: onChanged }); }, [onNotice, onProblem, flush, onChanged]);
  useEffect(() => { void shop.load(false); }, []);
  useEffect(() => {
    const watch = new IntersectionObserver(([e]) => setAway(!e.isIntersecting));
    watch.observe(top.current!);
    return () => watch.disconnect();
  }, []);
  useEffect(() => {
    if (!jump.row) return;
    if (jump.row === "liked" || jump.row === "installed") change({ ...FIRST_LOOK, [jump.row]: true });
    else if (jump.row === "all" || KINDS.some((k) => k.id === jump.row)) change({ ...FIRST_LOOK, section: jump.row as Section });
  }, [jump]);

  const items = view?.items ?? [];
  const shown = useMemo(() => pick(items, look, say), [items, look, spoken]);
  const counts = useMemo(() => count(items, look, say), [items, look, spoken]);
  const opened = items.find((item) => item.id === openId);
  const narrowed = Boolean(look.query.trim() || look.installed || look.liked);
  const adding = Boolean(work[OWN_FILE]);

  const allMods = (on: boolean) => void api.workshopAll(on).then(() => shop.load(false), (e) => onProblem(String(e)));

  const chooseFile = async () => {
    setWarn(false);
    const path = await open({ multiple: false, directory: false, title: "Choose a mod or a save", filters: [{ name: "Mods and saves", extensions: ["zip", "asi", "dll"] }] }).catch(() => null);
    if (typeof path === "string") await shop.addFile(path);
  };
  const addFile = () => (told ? void chooseFile() : setWarn(true));

  const again = <button className="primary-button" disabled={loading} onClick={() => void shop.load(true)}><RefreshCw size={15} /> Try again</button>;

  const blank = () => {
    if (!view) {
      if (error && !loading) return <Blank icon={PackageOpen} title="The Workshop did not open" text={error} raw>{again}</Blank>;
      return null;
    }
    if (shown.length) return null;
    if (narrowed) {
      const only = look.liked && !look.query.trim() && !look.installed;
      return only && !items.some((i) => i.liked)
        ? <Blank icon={Heart} title="Nothing liked yet" text="Click the heart on something to find it again here."><button className="secondary-button" onClick={() => change(FIRST_LOOK)}>Show everything</button></Blank>
        : <Blank icon={SearchX} title="Nothing found" text="Try other words, or show everything."><button className="secondary-button" onClick={() => change(FIRST_LOOK)}>Show everything</button></Blank>;
    }
    if (items.length) return <Blank icon={PackageOpen} title={kindOf(look.section as "mod").none} text="Made one? Post it in the #leila-workshop forum on our Discord." />;
    if (loading) return null;
    if (view.offline) return <Blank icon={WifiOff} title="No connection" text="The Workshop could not be reached. Check your internet and try again.">{again}</Blank>;
    return <Blank icon={PackageOpen} title="Nothing here yet" text="Mods, menus, saves and settings from players will show up here." />;
  };
  const waiting = !shown.length && loading && !narrowed && !items.length;

  return (
    <div className="page shop-page">
      <header className="panel shop-header">
        <div>
          <h1><Store size={22} /> Workshop</h1>
          <p>Mods, menus, saves and settings from players. One click adds them, and nothing of yours is replaced without asking.</p>
        </div>
        <div className="shop-own" ref={top}>
          <Own data-row="own-file" adding={adding} locked={locked} onAdd={addFile} />
          <small id="shop-own-text">A mod (.zip, .asi, .dll) or a save (.zip) you already have. It stays on this PC only.</small>
        </div>
      </header>
      <Yours data-row="get-yours" />

      <div className={`shop-bar ${away ? "is-away" : ""}`}>
        <label className="shop-search">
          <Search size={15} aria-hidden="true" />
          <input type="text" aria-label="Search the Workshop" placeholder="Search the Workshop" spellCheck={false} autoComplete="off" value={look.query}
            onChange={(e) => change({ query: e.target.value })} onKeyDown={(e) => { if (e.key === "Escape") change({ query: "" }); }} />
          {look.query && <button aria-label="Clear the search" onClick={() => change({ query: "" })}><X size={14} /></button>}
        </label>
        <button className="shop-filter" data-row="installed" aria-pressed={look.installed} onClick={() => change({ installed: !look.installed })}><HardDriveDownload size={14} /> Installed</button>
        <button className="shop-filter" data-row="liked" aria-pressed={look.liked} onClick={() => change({ liked: !look.liked })}><Heart size={14} /> Liked</button>
        <select className="pc-select" aria-label="Sort" value={look.sort} onChange={(e) => change({ sort: e.target.value as Look["sort"] })}>
          <option value="new">Newest first</option>
          <option value="name">By name</option>
        </select>
        <button className={`icon-button ${loading ? "is-loading" : ""}`} aria-label="Look for new things" title="Look for new things" disabled={loading} onClick={() => void shop.load(true)}><RefreshCw size={15} /></button>
        {away && <Own adding={adding} locked={locked} onAdd={addFile} />}
      </div>
      <div className="segment-control shop-sections" role="group" aria-label="Sections">
        {[{ id: "all" as Section, many: "All" }, ...KINDS].map(({ id, many }) => (
          <button key={id} data-row={id} aria-pressed={look.section === id} onClick={() => change({ section: id })}>{many}<i translate="no">{counts[id]}</i></button>
        ))}
      </div>

      {locked && <p className="inline-notice">Close the game before you add, change or delete anything here.</p>}
      {view?.offline && items.length > 0 && <p className="shop-note"><WifiOff size={14} /> No connection. This is the last list Leila saw.</p>}
      {look.section === "save" && counts.save > 0 && <p className="shop-note"><Info size={14} aria-hidden="true" /> {NEWEST}</p>}
      {view && (view.allOff || Boolean(view.mods)) && (
        <section className="panel" data-row="All mods" tabIndex={-1}>
          <Toggle title="All mods" hint="Off starts the game without any mod. Your files and choices stay as they are. Good for finding out if a mod causes a problem. It counts from the next start." checked={!view.allOff} onChange={allMods} />
        </section>
      )}
      {!view?.allOff && view?.failed?.map((f) => <p key={f.name} className="inline-notice"><b translate="no">{f.name}</b>: <span>{f.text}</span></p>)}
      {view?.note && <p className="inline-notice">{view.note}</p>}

      {waiting ? (
        <div className="shop-grid" role="status" aria-label="Loading the Workshop">
          {Array.from({ length: 6 }, (_, i) => <div key={i} className="shop-ghost" aria-hidden="true"><span /><i /><i /><i /></div>)}
        </div>
      ) : blank() ?? (
        <>
          <div className="shop-grid">
            {shown.map((item) => <Card key={item.id} item={item} items={items} work={work[item.id]} locked={locked} shop={shop} onOpen={() => setOpenId(item.id)} />)}
          </div>
          {shown.length > LONG && <Yours />}
        </>
      )}

      {opened && <ItemView key={opened.id} item={opened} items={items} work={work[opened.id]} locked={locked} shop={shop} onClose={() => setOpenId("")} />}
      {warn && (
        <Dialog title="Only add files you trust" onClose={() => setWarn(false)}>
          <div className="dialog-body">
            <p>Mods are programs, and they can do anything on your PC that other programs can. Leila cannot tell if a file is safe. Add only files from people you trust.</p>
            <div className="shop-buttons">
              <button className="secondary-button" onClick={() => setWarn(false)}>Cancel</button>
              <button className="primary-button" onClick={() => { void api.dismiss(TOLD).catch(() => {}); onTold(); void chooseFile(); }}>I understand, choose a file</button>
            </div>
          </div>
        </Dialog>
      )}
      {asks[0] && choosing(asks[0]) && <SavePicker key={`${asks[0].id} ${asks[0].check.accept} saves`} ask={asks[0]} onPick={(picks) => void (picks ? shop.choose(asks[0], picks) : shop.answer(asks[0], null))} />}
      {asks[0] && !choosing(asks[0]) && <AskView key={`${asks[0].id} ${asks[0].check.accept}`} ask={asks[0]} onAnswer={(choice) => void shop.answer(asks[0], choice)} />}
    </div>
  );
}

type Marked = { "data-row"?: string };

function Own({ adding, locked, onAdd, ...mark }: Marked & { adding: boolean; locked: boolean; onAdd: () => void }) {
  return (
    <button {...mark} className="primary-button" aria-describedby="shop-own-text" disabled={locked || adding} onClick={onAdd}>
      <FilePlus2 size={15} /> {adding ? "Adding…" : "Add your own"}
    </button>
  );
}

function Yours(mark: Marked) {
  return (
    <section className="panel shop-yours" aria-label="Get yours in the launcher">
      <DiscordMark size={20} />
      <div>
        <h2>Get yours in the launcher</h2>
        <p>Made a mod, a save or a preset? Post it in the #leila-workshop forum on our Discord. The ones we pick are added here for everyone.</p>
      </div>
      <button {...mark} className="secondary-button" onClick={() => void openUrl(DISCORD).catch(() => {})}>Open Discord <ExternalLink size={14} aria-hidden="true" /></button>
    </section>
  );
}

function Blank({ icon: Icon, title, text, raw, children }: { icon: typeof Heart; title: string; text: string; raw?: boolean; children?: React.ReactNode }) {
  return (
    <section className="panel shop-blank" role={raw ? "alert" : "status"}>
      <span><Icon size={26} /></span>
      <h2>{title}</h2>
      <p>{text}</p>
      {children && <div className="shop-buttons">{children}</div>}
    </section>
  );
}
