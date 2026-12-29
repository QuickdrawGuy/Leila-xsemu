import { Check as Tick, CircleAlert, CircleCheck, Info, Loader2 } from "lucide-react";
import { ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { important as t } from "../i18n/home";
import { api, CardState, Check, EnhancementPanel, Options, Progress, Report, View } from "../lib/api";
import { barText } from "../lib/bar";
import type { Target } from "../lib/issues";
import { BestForPc } from "./BestForPc";
import { CardFitLine } from "./CardFit";
import { FastChoices } from "./FastChoices";

type Act = { label: string; go?: Target; fix?: string };
type Item = { id: string; title: string; text: string; act: Act };

const BAR_KEPT = "resizable-bar";
const BAR_ROW: Target = { to: "settings", tab: "performance", row: "Resizable BAR / direct card memory" };
const MOST = 4;

function findings(checks: Check[], panel: EnhancementPanel | undefined, card: CardState | null, view: View): Item[] {
  const bad = (id: string) => checks.find((c) => c.id === id && !c.ok);
  const out: Item[] = [];
  const add = (id: string, title: string, text: string, act: Act) => out.push({ id, title, text, act });
  if (card?.oldDriver) add("driver", t.driver[0], t.driver[1], { label: t.driver[2], go: { to: "driver" } });
  const runtime = bad("vcredist");
  if (runtime) add("runtime", t.runtime[0], `${runtime.name}: ${runtime.detail}`, { label: t.runtime[1], fix: "vcredist" });
  const { upscaler, frameGen } = view.config.options;
  if (bad("dlss") && view.mode.pending && upscaler !== "off" && (["auto", "dlss"].includes(upscaler) || frameGen === "dlss")) {
    add("dlss", t.dlss[0], t.dlss[1], { label: t.dlss[2], fix: "dlss" });
  }
  if (panel?.enabled.includes("frameWarp") && panel.blocked.frameWarp === "warpDll") {
    add("warp", t.warp[0], t.warp[1], { label: t.warp[2], go: { to: "settings", tab: "performance", row: "NVIDIA Reflex 2 (Frame Warp)" } });
  }
  const space = bad("space");
  if (space) add("space", t.space[0], `${space.detail}. ${t.space[1]}`, { label: t.space[2], go: { to: "settings", tab: "engine", row: "Install folder" } });
  const page = bad("pagefile"), commit = bad("commit"), ram = bad("ram");
  if (page) add("page", t.page[0], page.detail, { label: t.page[1], fix: "pagefile" });
  else if (commit) add("commit", t.commit[0], commit.detail, { label: t.commit[1], go: { to: "check" } });
  if (ram) add("ram", t.ram[0], ram.detail, { label: t.ram[1], go: { to: "settings", tab: "preset" } });
  return out;
}

type Shared = { view: View; report: Report | null; locked: boolean; flush: () => Promise<void>; onGo: (target: Target) => void; onChange: (o: Options) => void };

export function Important({ onPresetApplied, onRated, progress, children, ...shared }: Shared & { onPresetApplied: (o: Options) => void; onRated: (view: View) => void; progress: Progress | null; children?: ReactNode }) {
  const { view, locked, flush, onGo } = shared;
  return (
    <section className="important panel" aria-labelledby="important-title" data-row={t.title} tabIndex={-1}>
      <h2 id="important-title">{t.title}</h2>
      <BestForPc view={view} locked={locked} flush={flush} onApplied={onPresetApplied} onRated={onRated} onGo={onGo} />
      <CardFitLine view={view} locked={locked} flush={flush} onApplied={onPresetApplied} />
      <FastChoices {...shared} />
      {!locked && <Checks view={view} vendor={shared.report?.specs.gpu?.vendor} progress={progress} flush={flush} onGo={onGo}>{children}</Checks>}
    </section>
  );
}

function Checks({ view, vendor, progress, flush, onGo, children }: {
  view: View; vendor?: string; progress: Progress | null; flush: () => Promise<void>; onGo: (target: Target) => void; children?: ReactNode;
}) {
  const [checks, setChecks] = useState<Check[]>();
  const [card, setCard] = useState<CardState | null>();
  const [panel, setPanel] = useState<EnhancementPanel>();
  const [how, setHow] = useState(false);
  const [kept, setKept] = useState(view.config.dismissed.includes(BAR_KEPT));
  const [busy, setBusy] = useState("");
  const [error, setError] = useState({ id: "", text: "" });
  const turn = useRef(0);

  const look = useCallback(() => {
    const now = ++turn.current;
    return flush().catch(() => {}).then(() => Promise.all([
      api.prerequisites().catch(() => undefined),
      api.enhancementPanel().catch(() => undefined),
    ])).then(([c, p]) => {
      if (now === turn.current) { setChecks(c ?? []); setPanel(p); }
    });
  }, [flush]);
  useEffect(() => {
    const later = window.setTimeout(() => void look(), 300);
    return () => window.clearTimeout(later);
  }, [look, view]);
  useEffect(() => { api.cardState().then(setCard, () => setCard(null)); }, []);
  useEffect(() => {
    const back = () => void look();
    window.addEventListener("focus", back);
    return () => window.removeEventListener("focus", back);
  }, [look]);

  const act = async ({ id, act: { go, fix } }: Item) => {
    setError({ id: "", text: "" });
    if (go) return onGo(go);
    if (!fix) return;
    setBusy(id);
    try { await api.fix(fix); await look(); } catch (e) { setError({ id, text: String(e) }); } finally { setBusy(""); }
  };
  const keep = () => {
    setHow(false);
    setKept(true);
    void api.dismiss(BAR_KEPT).catch(() => {});
  };

  if (!checks || card === undefined) return null;
  const all = findings(checks, panel, card, view);
  const bar = card?.bar;
  const asks = bar === "off" && !kept;
  const shown = all.slice(0, MOST);
  const quiet: { id: string; text: readonly [string, string]; go?: Target }[] = [];
  const barLine = !asks && barText(card, vendor, view.config.options, true);
  if (barLine) quiet.push({ id: "bar", text: barLine, go: BAR_ROW });
  const judged = ["space", "pagefile", "commit", "ram"];
  if (judged.every((id) => checks.some((c) => c.id === id && c.ok))) quiet.push({ id: "fine", text: t.fine });

  return (
    <>
      <ul>
        {shown.map((item) => (
          <li key={item.id} className="needs">
            <CircleAlert size={18} aria-hidden="true" />
            <div>
              <strong>{item.title}</strong>
              <small role={error.id === item.id ? "alert" : undefined}>{error.id === item.id ? error.text : busy === item.id && progress?.stage === "fix" ? `${progress.label} ${progress.detail}` : item.text}</small>
            </div>
            <button className="secondary-button" aria-label={`${item.act.label}: ${item.title}`} disabled={!!busy} onClick={() => void act(item)}>
              {busy === item.id && <Loader2 size={14} className="animate-spin" />}{busy === item.id ? t.busy : item.act.label}
            </button>
          </li>
        ))}
        {asks && (
          <li className="offers">
            <Info size={18} aria-hidden="true" />
            <div>
              <strong>{t.bar.off[0]}</strong>
              <small>{t.bar.off[1]}</small>
            </div>
            <button className="secondary-button" aria-expanded={how} aria-controls="important-how" onClick={() => setHow(!how)}>{how ? t.how.close : t.how.open}</button>
            {how && (
              <div id="important-how" className="important-how">
                <ol>{t.how.steps.map((step) => <li key={step}>{step}</li>)}</ol>
                <small>{t.how.note}</small>
                <button className="text-button" onClick={keep}><Tick size={13} aria-hidden="true" />{t.how.keep}</button>
              </div>
            )}
          </li>
        )}
      </ul>
      {children}
      {quiet.map(({ id, text, go }) => (
        <p key={id} className="important-quiet">
          <CircleCheck size={15} aria-hidden="true" />
          <span><b>{text[0]}.</b> {text[1]}</span>
          {go && <button className="text-button" aria-label={`${t.setting}: ${text[0]}`} onClick={() => onGo(go)}>{t.setting}</button>}
        </p>
      ))}
      <p className="important-links">
        <span>{t.fresh}</span>
        {t.links.filter((link) => !("row" in link) || vendor === "NVIDIA").map((link) => <button key={link.label} className="text-button" onClick={() => onGo({ to: "settings", tab: link.tab, row: "row" in link ? link.row : undefined })}>{link.label}</button>)}
        {all.length > MOST && <button className="text-button" onClick={() => onGo({ to: "check" })}>{t.commit[1]}</button>}
      </p>
    </>
  );
}
