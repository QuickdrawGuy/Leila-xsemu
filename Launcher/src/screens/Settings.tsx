import { AnimatePresence, motion } from "motion/react";
import { ArrowLeftRight, ArrowRight, Cpu, Gauge, Info, MemoryStick, Monitor, Mountain, RefreshCw, Sparkles, Gamepad2, Volume2, Layers, SlidersHorizontal, Wrench } from "lucide-react";
import { useEffect, useId, useState } from "react";
import logo from "../assets/logo.png";
import { SharePanel } from "../components/SharePanel";
import { PresetPicker, usePresetActions, usePresets } from "../components/PresetPicker";
import { FrameRows, MakerTable } from "../components/FrameRows";
import { FrameWarpRow } from "../components/FrameWarpRow";
import { ModeLine } from "../components/LaunchMode";
import { Card, Choice, Range, Row, Toggle } from "../components/SettingRow";
import { Enhancements } from "./Enhancements";
import type { EnhancementChange } from "../lib/api";
import { FocusChoice } from "../components/PcPicker";
import { api, CardState, Focus, Graphics, Options, Report, View } from "../lib/api";
import { barText, cardWay, pickCardWay } from "../lib/bar";
import { CLEAR_PARTICLES, MEMORY_EASE, MENU_EDGES, PICTURE_GROUPS, PictureRow, SINGLE_BARS, SMALL_TEXT, WHOLE_WORLD, pictureValue, setPicture } from "../lib/graphics";
import { isOn, pickUpscaler, shownUpscaler, UPSCALERS, whyNotDlss, whyNotDlss5, whyNotUpscaler } from "../lib/upscale";
import { HeavyRows, useCardFit } from "../lib/fit";
import { frameCard } from "../lib/frames";
import { MENU_ROWS } from "../lib/menu-rows";
import { EASIER_ROWS, NEW_ROWS, NewRow } from "../lib/new-rows";
import { SETTING_TABS } from "../lib/pages";
import { aspectOf, ASPECTS, myScreen, outputOf, RESOLUTIONS, sizeFor, sizesOf, veryWide } from "../lib/sizes";
import { onOff, pick, useRecommended } from "../lib/options";
import type { Jump } from "../lib/reveal";
import { versionName } from "../lib/version";
import { LanguageRow } from "../components/LanguageChoice";

const ICONS = {
  new: Sparkles, preset: Cpu, enhancements: Mountain, display: Monitor, upscale: Layers, graphics: SlidersHorizontal,
  performance: Gauge, input: Gamepad2, audio: Volume2, engine: Wrench, share: ArrowLeftRight, about: Info,
};

const QUALITY = [
  { value: "console", label: "Default", scale: 0.72 },
  { value: "dlaa", label: "Native", scale: 1 },
  { value: "ultraquality", label: "Ultra Quality", scale: 0.77 },
  { value: "quality", label: "Quality", scale: 0.667 },
  { value: "balanced", label: "Balanced", scale: 0.58 },
  { value: "performance", label: "Performance", scale: 0.5 },
  { value: "ultraperformance", label: "Ultra Performance", scale: 0.333 },
];

function drawnAt(resolution: string, quality: string): string {
  const [w, h] = outputOf(resolution);
  const s = QUALITY.find((q) => q.value === quality)?.scale ?? 0.72;
  return s >= 1 ? `${w}x${h}` : `${Math.round(w * s)}x${Math.round(h * s)}`;
}

const CONSOLES = [{ value: "series-s", label: "Series S" }, { value: "series-x", label: "Series X" }];
const DLSS_MODELS = [{ value: "newest", label: "Auto" }, ...["J", "K", "L", "M"].map((value) => ({ value, label: value })), { value: "classic", label: "Classic" }];
const OVERLAYS = [{ value: "off", label: "Off" }, { value: "mini", label: "Normal" }, { value: "medium", label: "Detailed" }];
const CAPS = [0, 20, 30, 40, 45, 60, 72, 90, 100, 120, 144, 165, 180, 240, 300].map((value) => ({ value, label: value ? String(value) : "No limit" }));
const PROMPTS = [{ value: "auto", label: "Auto" }, { value: "keys", label: "Keys" }, { value: "xbox", label: "Xbox" }, { value: "playstation", label: "PlayStation" }];
const AUTOMATIC = [{ value: "auto", label: "Auto" }, { value: "1", label: "On" }, { value: "0", label: "Off" }];
const TOUCHPAD = [{ value: "auto", label: "Auto" }, { value: "map", label: "Map only" }, { value: "split", label: "Split" }, { value: "off", label: "Off" }];
const SHARPNESS = [{ value: 1, label: "Soft" }, { value: 0, label: "Normal" }, { value: -0.5, label: "Sharp" }, { value: -1, label: "Sharper" }, { value: -1.5, label: "Max" }];
const TEXTURES = [{ value: 0, label: "Full" }, { value: 4, label: "Full up close" }, { value: 1, label: "One step lower" }, { value: 2, label: "Two steps lower" }, { value: 3, label: "Auto" }];
const BUDGETS = [0, 2000, 2500, 3000, 4000, 5000, 6000];
const KEPT = [0, 128, 256, 512].map((value) => ({ value, label: value ? `${value} MB` : "Auto" }));
const THREADS = [{ value: 0, label: "Auto" }, ...[6, 8, 10, 12].map((n) => ({ value: n, label: String(n) }))];
const PLACEMENT = [{ value: "fast", label: "Fast" }, { value: "together", label: "Together" }];
const AIM = ["0.25", "0.5", "0.75", "1", "1.25", "1.5", "2"];
const LANGUAGES = [
  ["default", "Auto"],
  ["en-us", "English"],
  ["de-de", "Deutsch"],
  ["fr-fr", "Français"],
  ["es-es", "Español (España)"],
  ["es-mx", "Español (Latinoamérica)"],
  ["it-it", "Italiano"],
  ["pt-br", "Português (Brasil)"],
  ["pl-pl", "Polski"],
  ["ru-ru", "Русский"],
  ["ja-jp", "日本語"],
  ["ko-kr", "한국어"],
  ["zh-cn", "简体中文"],
  ["zh-tw", "繁體中文"],
].map(([value, label]) => ({ value, label }));
const REFLEX = [{ value: "off", label: "Off" }, { value: "on", label: "On" }, { value: "boost", label: "Boost" }];

function useGameOptions(locked: boolean, tab: string, again: unknown) {
  const [error, setError] = useState("");
  const [values, setValues] = useState<Record<string, string>>({});
  useEffect(() => {
    api.gameOptions().then((list) => setValues(Object.fromEntries(list.map(([k, v]) => [k, v ?? ""]))), (e) => setError(String(e)));
  }, [locked, tab, again]);
  const put = (key: string, value: string) => {
    setValues((v) => ({ ...v, [key]: value }));
    setError("");
    return api.setGameOption(key, value).catch((e) => { setError(String(e)); setValues(values); });
  };
  const toggle = (key: string) => ({ rec: false, checked: values[key] === "on", onChange: (v: boolean) => put(key, v ? "on" : "off") });
  return { error, values, put, toggle };
}

export function Settings({
  view,
  onEnhance,
  report,
  onChange,
  onPresetApplied,
  onPickPc,
  onResetPc,
  onReset,
  flush,
  locked,
  onCopy,
  onReport,
  onOpen,
  onCredits,
  onDirectory,
  onLogsDir,
  jump,
  onShow,
}: {
  view: View;
  onEnhance: (action: EnhancementChange) => void;
  report: Report | null;
  onChange: (o: Options) => void;
  onPresetApplied: (o: Options) => void;
  onPickPc: () => void;
  onResetPc: (focus?: Focus) => void;
  onReset: () => void;
  flush: () => Promise<void>;
  locked: boolean;
  onCopy: () => void;
  onReport: () => void;
  onOpen: (which: string) => void;
  onCredits: () => void;
  onDirectory: () => void;
  onLogsDir: (pick: boolean) => void;
  jump: Jump;
  onShow: (tab: string, row: string) => void;
}) {
  const [tab, setTab] = useState(jump.tab);
  useEffect(() => setTab(jump.tab), [jump]);
  const [noDlss, setNoDlss] = useState(false);
  const [packed, setPacked] = useState("");
  const [compared, setCompared] = useState("");
  const [packing, setPacking] = useState(false);
  const [dlss5, setDlss5] = useState(view.dlss5Found);
  useEffect(() => {
    const look = () => void api.state().then((v) => setDlss5(v.dlss5Found), () => {});
    setDlss5(view.dlss5Found);
    window.addEventListener("focus", look);
    return () => window.removeEventListener("focus", look);
  }, [view.dlss5Found]);
  const at = (id: string) => tab === id;
  const sectionId = useId();
  const [confirmReset, setConfirmReset] = useState(false);
  useEffect(() => {
    document.getElementById(sectionId)?.closest(".screen-stage")?.scrollTo(0, 0);
    setConfirmReset(false);
  }, [tab, sectionId]);
  const o = view.config.options;
  const g = o.graphics;
  const game = useGameOptions(locked, tab, view);
  const [hdrScreen, setHdrScreen] = useState<boolean | null>(null);
  useEffect(() => {
    if (tab === "display") api.hdrScreen().then(setHdrScreen, () => setHdrScreen(null));
  }, [tab]);
  const aim = String(Number(game.values.ads_sensitivity) || 1);
  const r = useRecommended(o);
  const { status: presetStatus, find } = usePresets(o, view.presets);
  const chosen = find(presetStatus?.chosen)?.levels;
  const fit = useCardFit(o, view);
  const { apply: applySet } = usePresetActions(flush, o, onPresetApplied);
  const heavy = { rows: fit?.changes.map(([row]) => row) ?? [], over: fit?.light === "over", act: locked ? undefined : () => applySet(() => api.fitApply(o)) };
  const rg = r.graphics;
  const gpu = report?.specs.gpu;
  const nvidia = gpu?.vendor === "NVIDIA";
  const radeon = gpu?.vendor === "AMD";
  const rtx = (report?.rtx ?? 0) >= 2;
  const rtx40 = (report?.rtx ?? 0) >= 4;
  const [cardState, setCardState] = useState<CardState | null>();
  useEffect(() => { api.cardState().then(setCardState, () => setCardState(null)); }, []);
  const [barWhy, setBarWhy] = useState(false);
  const bar = cardState?.bar;
  const barOn = cardState === undefined ? Boolean(report?.specs.platform?.uploadHeaps) : bar === "on";
  const way = cardWay(o);
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const up = shownUpscaler(o, rtx);
  const card = frameCard(report, view.dittoReady);
  const nowUp = { ...o, upscaler: up };
  const quality = QUALITY.some((q) => q.value === o.dlss) ? o.dlss : "console";
  const setG = (patch: Partial<Graphics>) => onChange({ ...o, preset: "custom", graphics: { ...g, ...patch } });
  const rows = (name: string) =>
    PICTURE_GROUPS.filter((group) => group.name === name).flatMap((group) =>
      [...group.rows].sort((a, b) => Number(Boolean(a.more)) - Number(Boolean(b.more))).map((row) => {
        const value = pictureValue(row, o);
        const change = (v: string) => setG(setPicture(row, o, v, chosen));
        const choices = row.choices.filter((c) => !c.rare || c.value === value);
        return (
          <Row key={row.title} title={row.title} hint={row.hint} rec={pick(row.choices, pictureValue(row, r))}>
            <Choice value={value} onChange={change} options={choices} />
          </Row>
        );
      }),
    );
  const extra = (row: PictureRow, blocked?: string | false) => {
    const on = pictureValue(row, o) !== "";
    return (
      <Toggle
        key={row.title}
        title={row.title}
        hint={row.hint}
        blocked={!on && blocked}
        rec={pictureValue(row, r) !== ""}
        checked={on}
        onChange={(v) => set({ graphics: { ...g, ...setPicture(row, o, v ? row.choices[1].value : "") } })}
      />
    );
  };
  const noUpscaler = up === "off" && "Pick an upscaler first.";
  const dlssOnly = whyNotDlss(up, rtx);
  const noDlssHere = noDlss ? whyNotUpscaler("dlss", rtx) : undefined;
  const noMouse = !o.mouseKeyboard && "Turn on Keyboard and mouse first.";
  const needs = (what?: string): string | false => {
    const on = (key: string) => isOn(game.values[key]);
    switch (what) {
      case "wide": return !veryWide(o.resolution) && "Only for very wide screens. Pick a wide Aspect ratio under Display first.";
      case "nativeUp": return up !== "off" && "Pick Game's own under Upscaler first.";
      case "dlss": return whyNotDlss5(up, rtx, dlss5);
      case "dlss5": return !rtx ? "Needs an NVIDIA RTX card." : !on("dlss_nr") && "Turn on DLSS 5 first.";
      case "rr": return !rtx ? "Needs an NVIDIA RTX card." : !on("ray_reconstruction") && "Turn on DLSS Ray Reconstruction first.";
      case "fov": return !on("foveation") && "Turn on Foveated rendering first.";
      case "fast": return Boolean(o.fixes.LEILA_CORES) && "Set Processor use to Fast first.";
      case "warp": return !on("frame_warp") && "Turn on NVIDIA Reflex 2 (Frame Warp) first.";
      case "frames": return o.frameGen === "off" && "Turn on Frame generation first.";
      case "small": return !nvidia ? "Needs an NVIDIA card. Other cards do not need it."
        : cardState !== undefined && bar !== "on-needs-windows" && bar !== "on-needs-driver" && "Helps only where Resizable BAR is on but Leila cannot use it directly, with an older Windows version or driver.";
      case "direct": {
        const waits = bar === "on-needs-windows" || bar === "on-needs-driver";
        return Boolean(report) && !barOn && !(nvidia && waits) && (waits ? "The new way needs Resizable BAR on a PC where games can use it." : "Needs Resizable BAR.");
      }
      case "notdirect": return way !== "off" && (nvidia || barOn) && "Not needed on your card. Leila already writes straight into its memory.";
      case "six": return Boolean(report?.specs.cores) && report!.specs.cores < 6 && "Needs a processor with 6 or more cores.";
      case "radeon": return Boolean(report) && !radeon && "Only for AMD Radeon cards.";
      case "blur": return !g.motionBlur && "Turn on Motion blur first.";
      case "mouse": return noMouse;
      case "speaker": return game.values.ds_speaker !== "1" && "Turn on Controller speaker first.";
      default: return false;
    }
  };
  const noAntiLag = !gpu ? false : !radeon ? (nvidia ? "Needs a Radeon card. On your card use NVIDIA Reflex above." : "Needs a Radeon card.")
    : /RX\s*[45]\d\d\b|VEGA|RADEON VII/i.test(gpu.name) ? "Needs a newer Radeon card with a current driver."
    : up !== "off" && o.frameGen !== "off" && "Waits while Frame generation is on. Turn that off to use it.";
  const lines = (list: NewRow[]) => list.map((n) => (
    <button key={n.name ?? n.row} className="settings-link new-link" onClick={() => onShow(n.tab, n.row)}>
      <span><strong>{n.name ?? n.row}</strong><small>{n.text}</small></span><ArrowRight size={15} />
    </button>
  ));
  const barLine = barText(cardState, gpu?.vendor, o);
  const wayNote = barWhy ? "The new way needs Resizable BAR on a PC where games can use it."
    : barLine ? `${barLine[0]}. ${barLine[1]}`
    : way === "off" ? "On this PC: the usual way is used, because this is off."
    : nvidia ? "On this PC: NVIDIA's direct window is used where the driver allows it."
    : "On this PC: the usual way is used.";
  const cards = report?.cards ?? [];
  const outputs = report?.outputs ?? [];
  const menuRows = (card: string) => MENU_ROWS.filter((row) => row.card === card).map((row) => {
    const old = row.key === "nvapi_cvv" && Boolean(o.fixes.LEILA_CVV);
    const value = old ? "on" : game.values[row.key] ?? row.usual.value;
    const options = row.choices.some((c) => c.value === value) ? row.choices : [...row.choices, { value, label: value }];
    const why = needs(row.needs);
    const file = row.key === "dlss_nr" && rtx ? (dlss5 ? { text: "NVIDIA's file was found." } : { text: "Put nvngx_dlssnr.dll into Leila's NVIDIA folder, then come back here.", label: "Open the folder", act: () => onOpen("nvidia") }) : null;
    return (
      <Row key={row.key} title={row.title} hint={row.hint} rec={row.usual.label} blocked={value === row.usual.value ? why : false} note={file ?? (value !== row.usual.value && why ? { text: why } : null)}>
        <Choice value={value} onChange={(v) => { if (old) set({ fixes: { ...o.fixes, LEILA_CVV: false } }); void game.put(row.key, v); }} options={options} />
      </Row>
    );
  });
  const pack = () => {
    setPacking(true);
    setPacked("");
    api.packLogs().then((file) => setPacked(`Packed: ${file}`), (e) => setPacked(String(e))).finally(() => setPacking(false));
  };
  const copyCompared = () => {
    api.compared().then((line) => line ? navigator.clipboard.writeText(line).then(() => `Copied: ${line}`, () => line) : "There is no result yet. Pick a part above, then play.").then(setCompared, (e) => setCompared(String(e)));
  };
  const qualities = QUALITY.map((q) => ({ value: q.value, label: q.label }));

  return (
    <HeavyRows.Provider value={heavy}>
    <div className="page settings-page">
      <div className="settings-layout">
        <nav className="settings-nav" aria-label="Settings sections">
          {SETTING_TABS.map((t) => {
            const Icon = ICONS[t.id];
            return (
              <button key={t.id} aria-current={tab === t.id ? "page" : undefined} onClick={() => setTab(t.id)}>
                <Icon size={16} />
                {t.name}
                {tab === t.id && <motion.i layoutId="setting-marker" />}
              </button>
            );
          })}
        </nav>
        <section id={sectionId} className="settings-content">
          {locked && <p className="inline-notice">Settings are locked while the game is starting or running.</p>}
          {game.error && <p className="inline-notice error">{game.error}</p>}
          {tab === "new" && (
            <div>
              <Card title="New in this update" description="Click a line to go straight to its setting.">{lines(NEW_ROWS)}</Card>
              <Card title="Now easier to find" description="These were there before. Each one has its own row now.">{lines(EASIER_ROWS)}</Card>
            </div>
          )}
          <fieldset disabled={locked}>
          <AnimatePresence mode="wait">
            <motion.div key={tab} initial={{ opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -5 }} transition={{ duration: 0.18 }}>

              {!view.settingsFound && tab === "graphics" && (
                <p className="inline-notice">Some of these options only work after the game has started once.</p>
              )}

              {at("enhancements") && (
                <>
                  <Enhancements view={view} onChange={onEnhance} flush={flush} />
                  <Card title="Ray tracing in detail">{menuRows("rays")}</Card>
                  <Card title="Foveated rendering in detail">{menuRows("edges")}</Card>
                </>
              )}

              {at("preset") && (
                <>
                  <PresetPicker options={o} saved={view.presets} locked={locked} flush={flush} onApplied={onPresetApplied} onCustom={() => setTab("display")} />
                  <div className="panel pc-entry" data-row="Pick your PC" tabIndex={-1}>
                    <div>
                      <h3>{view.config.myPc ? "My PC" : "Tell Leila about your PC"}</h3>
                      <p>{view.config.myPc
                        ? `${view.config.myPc.gpu} ${view.config.myPc.laptop ? "Laptop" : "Desktop"} · ${view.config.myPc.vram} GB ${view.config.myPc.shared ? "shared" : "video memory"} · ${view.config.myPc.ram} GB memory`
                        : "Pick your laptop or desktop to get settings made for it."}</p>
                    </div>
                    {view.config.myPc && <button className="secondary-button" onClick={() => onResetPc()}><RefreshCw size={14} /> Back to my PC's settings</button>}
                    <button className="primary-button" onClick={onPickPc}><Sparkles size={15} /> Pick your PC</button>
                    {view.config.myPc && <FocusChoice value={view.config.myPc.focus} onChange={onResetPc} />}
                  </div>
                  <div className="spec-grid" style={{ marginBottom: 15 }}>
                    <Spec icon={<Cpu size={17} />} label="PROCESSOR" value={report ? `${report.specs.cpu}` : "Reading..."} sub={report ? `${report.specs.cores ? report.specs.cores + " cores / " : ""}${report.specs.threads} threads` : ""} />
                    <Spec icon={<Monitor size={17} />} label="GRAPHICS" value={gpu ? gpu.name : report ? "Not found" : "Reading..."} sub={gpu ? (gpu.integrated && gpu.sharedMb ? `${Math.round(gpu.sharedMb / 1024)} GB shared memory` : `${Math.round(gpu.vramMb / 1024)} GB video memory`) : ""} />
                    <Spec icon={<MemoryStick size={17} />} label="MEMORY" value={report ? `${Math.round(report.specs.ramMb / 1024)} GB` : "Reading..."} sub="System memory" />
                    <Spec icon={<Gauge size={17} />} label="SYSTEM" value={report ? report.specs.os : "Reading..."} sub="Windows" />
                  </div>
                </>
              )}

              {at("display") && (
                <>
                  <Card title="Display">
                    <Row title="Console profile" hint="Which console the game runs as: Series S is lighter, and Series X shows more detail and needs a stronger PC." rec={pick(CONSOLES, r.console)}>
                      <Choice value={o.console} onChange={(v) => set({ console: v })} options={CONSOLES} />
                    </Row>
                    <Row title="Aspect ratio" hint="The shape of the picture. 21:9 and 32:9 are for very wide screens. My screen follows your monitor." rec={pick(ASPECTS, aspectOf(r.resolution))}>
                      <Choice value={aspectOf(o.resolution)} onChange={(v) => set({ resolution: sizeFor(v) })} options={ASPECTS} />
                    </Row>
                    <Row title="Resolution" hint={`The size of the picture.${aspectOf(o.resolution) === "auto" ? " My screen picks the best fit for your monitor, ultrawide included." : " For My screen, set Aspect ratio to My screen."} A bigger size makes the game slower.`} rec={pick(RESOLUTIONS, r.resolution)}>
                      <Choice value={o.resolution === "1080to1440" ? "1440" : o.resolution} onChange={(v) => set({ resolution: v })} options={sizesOf(aspectOf(o.resolution))} />
                    </Row>
                  </Card>
                  <Card title="Picture">
                    <Row title="Brightness" hint="How bright the game looks, where 15 is the normal level." rec={String(rg.gamma)}>
                      <Range value={g.gamma} min={0} max={30} step={1} onChange={(v) => setG({ gamma: v })} />
                    </Row>
                    <Toggle title="Cleaner fast camera turns" hint="Can reduce smearing when you turn the camera very fast (game version 1.0.2.1 only)." {...game.toggle("turn_fix")} />
                    {menuRows("picture")}
                  </Card>
                  <Card title="Look of the picture">{menuRows("looks")}</Card>
                  <Card title="Map">{menuRows("hud")}</Card>
                  <Card title="Photo Mode">{menuRows("photos")}</Card>
                  <Card title="Window">
                    <Toggle title="Fullscreen" hint="Fills the whole screen without a window border." rec={r.fullscreen} checked={o.fullscreen} onChange={(v) => set({ fullscreen: v })} />
                    <Toggle
                      title="HDR"
                      hint={"Brighter highlights on HDR screens. Leila turns HDR on in Windows for the game and off again when you quit. If it was already on, it stays on."}
                      blocked={hdrScreen === false && !o.hdr && "None of your screens has HDR. Turn HDR on in the screen's own menu if it can do it."}
                      rec={r.hdr}
                      checked={o.hdr}
                      onChange={(v) => set({ hdr: v })}
                    />
                    <Row title="HDR menu brightness" blocked={!o.hdr && "Turn on HDR first."} hint="How bright menus and the on-screen display are in HDR." rec={String(r.paperWhite)}>
                      <Range value={o.paperWhite} min={80} max={500} step={10} onChange={(v) => set({ paperWhite: v })} />
                    </Row>
                    {extra(MENU_EDGES, !o.hdr && "Turn on HDR first.")}
                    {extra(SMALL_TEXT, ["1080", "4k"].includes(o.resolution === "auto" ? myScreen() : o.resolution) && "Changes nothing at 1080p or 4K.")}
                    {extra(SINGLE_BARS, needs("wide"))}
                    <Toggle title="Stretch to the window" hint="Stretches the picture to remove black bars, which changes its shape." rec={r.stretch} checked={o.stretch} onChange={(stretch) => set({ stretch })} />
                    <Toggle title="No black bars in cutscenes" hint="Shows the whole picture in cutscenes instead of black bars at the top and bottom (game version 1.0.2.1 only)." {...game.toggle("no_letterbox")} />
                  </Card>
                  <Card title="Language">
                    <LanguageRow />
                    <Row title="Game language" hint="Asks the game for this language in menus and subtitles. Auto uses the language of Windows. Not every copy of the game has every language." rec="Auto">
                      <Choice value={game.values.game_language || "default"} onChange={(v) => game.put("game_language", v)} options={LANGUAGES} />
                    </Row>
                    {menuRows("language")}
                  </Card>
                </>
              )}

              {at("upscale") && (
                <>
                  <Card title="Upscaling & frame generation">
                    <ModeLine view={view} />
                    <MakerTable card={card} />
                    <Row title="Upscaler" hint={rtx ? "Draws a smaller picture and sharpens it to your screen, and Auto uses DLSS on this card." : "Draws a smaller picture and sharpens it to your screen, and Auto uses FSR on this card."} rec={pick(UPSCALERS(rtx), r.upscaler)}
                      note={noDlssHere ? { text: noDlssHere.text, label: noDlssHere.label, act: () => { setNoDlss(false); set(noDlssHere.patch!); } } : null}>
                      <Choice
                        value={up}
                        onBarred={() => setNoDlss(true)}
                        onChange={(v) => set(pickUpscaler(v, o, rtx40))}
                        options={UPSCALERS(rtx)}
                      />
                    </Row>
                      <Row title="Upscaler mode" blocked={noUpscaler} hint={`Lower is faster and softer, and the game is now drawn at ${drawnAt(o.resolution, quality)}.`} rec={pick(qualities, r.dlss)}>
                        <Choice value={quality} onChange={(v) => set({ dlss: v })} options={qualities} />
                      </Row>
                      <Row title="DLSS version" blocked={dlssOnly} hint="Which DLSS look to use, and Auto picks the best one for the quality you chose. L and M can cost more speed, most of all on RTX 20 and 30 cards. Does nothing while DLSS Ray Reconstruction is on." rec={pick(DLSS_MODELS, r.dlssModel)}>
                        <Choice value={o.dlssModel} onChange={(v) => set({ dlssModel: v })} options={DLSS_MODELS} />
                      </Row>
                    {extra(CLEAR_PARTICLES, dlssOnly)}
                      <Row title="Upscaler sharpening" blocked={noUpscaler} hint="How much the upscaled picture is sharpened, where too much adds bright edges." rec={r.sharpening.toFixed(1)}>
                        <Range value={o.sharpening} min={0} max={1} step={0.1} onChange={(sharpening) => set({ sharpening })} format={(v) => (v < 0.05 ? "Off" : v.toFixed(1))} />
                      </Row>
                    {menuRows("upscale")}
                  </Card>
                  <Card title="Frames">
                    <FrameRows o={nowUp} r={r} card={card} report={report} set={set} />
                      <Row title="Frame timing" blocked={!rtx40 ? "Needs an RTX 40 or 50 card. Other cards time the frames by themselves." : o.frameGen !== "dlss" && "Pick DLSS under Frame generation first."} hint="Who spaces out the added frames, NVIDIA's own tool or Leila." rec={r.framePacing === "leila" ? "Leila's own" : "NVIDIA Streamline"}>
                        <Choice
                          value={o.framePacing === "leila" ? "leila" : "streamline"}
                          onChange={(v) => set({ framePacing: v })}
                          options={[
                            { value: "streamline", label: "NVIDIA Streamline" },
                            { value: "leila", label: "Leila's own" },
                          ]}
                        />
                      </Row>
                    <Toggle title="Keep menus out of added frames" hint="Keeps menus and the on-screen display sharp when frames are added." rec={r.hudless} checked={o.hudless} blocked={(o.frameGen === "xess" || o.frameGen === "mvfg") && `Does not work with ${o.frameGen === "xess" ? "XeSS" : "MVFG"} frames. Pick DLSS or FSR to use it.`} onChange={(hudless) => set({ hudless })} />
                  </Card>
                  <Card title="DLSS 5">{menuRows("dlss5")}</Card>
                </>
              )}

              {at("performance") && (
                <>
                <Card title="Latency" description="How soon the game reacts to your controls.">
                  <Row title="NVIDIA Reflex" hint="Makes controls react sooner, and Boost also keeps the graphics card at full speed." blocked={!nvidia && (radeon ? "Needs an NVIDIA card. On your card use AMD Anti-Lag 2 below." : "Needs an NVIDIA card. On your card XeSS frames bring Intel's own delay reduction.")} rec={pick(REFLEX, r.reflex)}>
                    <Choice value={o.reflex} onChange={(reflex) => set({ reflex })} options={REFLEX} />
                  </Row>
                  <FrameWarpRow view={view} o={nowUp} card={card} nvidia={nvidia} set={set} value={game.values.frame_warp ?? ""} put={game.put} onEnhance={onEnhance} flush={flush} />
                  {menuRows("latency")}
                  <Toggle title="AMD Anti-Lag 2" hint="Makes controls react sooner on newer Radeon cards with a current driver. It does nothing while Frame generation is on." {...game.toggle("antilag2")} blocked={noAntiLag} />
                </Card>
                <Card title="Performance">
                  <Row title="FPS counter at launch" hint="Shows your frame rate on screen when the game starts. F9 hides or shows it." rec={pick(OVERLAYS, r.overlay)}>
                    <Choice value={o.overlay} onChange={(overlay) => set({ overlay })} options={OVERLAYS} />
                  </Row>
                  <Row title="Frame rate limit" hint="Caps the frame rate, which can make uneven motion steadier. The presets Older Processor and Cinematic set it to 30, and other presets give your own choice back. On a 60 Hz screen pick 30 or 60. 40 suits 120 Hz screens and 45 suits 90 Hz screens. Frame generation adds its frames on top." rec={pick(CAPS, r.fpsCap)}>
                    <Choice value={o.fpsCap} onChange={(fpsCap) => set({ fpsCap })} options={CAPS.some((c) => c.value === o.fpsCap) ? CAPS : [...CAPS, { value: o.fpsCap, label: String(o.fpsCap) }]} />
                  </Row>
                  <Row title="Effect wait" hint="How long the game may wait for an effect that is seen for the first time. Off never waits, so the effect can appear a moment late. A few ms can make it appear on time, but the frame then takes longer." rec={r.pipelineWait ? `${r.pipelineWait} ms` : "Off"}>
                    <Range value={o.pipelineWait} min={0} max={16} step={1} format={(v) => (v ? `${v} ms` : "Off")} onChange={(pipelineWait) => set({ pipelineWait })} />
                  </Row>
                  <Row title="Processor use" hint="How the game spreads its work over your processor. Fast suits most PCs. Together keeps the main work on one group of cores, which can help some Ryzen X3D processors." rec={r.fixes.LEILA_CORES ? "Together" : "Fast"}>
                    <Choice value={o.fixes.LEILA_CORES ? "together" : "fast"} options={PLACEMENT} onChange={(v) => set({ fixes: { ...o.fixes, LEILA_CORES: v === "together" } })} />
                  </Row>
                  <Row title="Processor threads" hint="How many processor threads prepare work for the graphics card. Auto uses more of them on processors with 20 or more threads. More can raise the frame rate when a strong graphics card waits for the processor." rec="Auto">
                    <Choice value={o.cpuThreads} options={THREADS} onChange={(cpuThreads) => set({ cpuThreads })} />
                  </Row>
                  {menuRows("cores")}
                  <Row title="Graphics card" hint="Which graphics card the game runs on, for PCs with more than one. Auto takes the fastest one. If the chosen card is missing, another one is used." rec="Auto" blocked={Boolean(report) && cards.length < 2 && "This PC has one graphics card."}>
                    <select className="pc-select" aria-label="Graphics card" value={game.values.graphics_card ?? ""} onChange={(e) => void game.put("graphics_card", e.target.value)}>
                      <option value="">Auto</option>
                      {cards.map(([id, name]) => <option key={id} value={id}>{name}</option>)}
                      {game.values.graphics_card && !cards.some(([id]) => id === game.values.graphics_card) && <option value={game.values.graphics_card}>Not in this PC</option>}
                    </select>
                  </Row>
                  <Row title="Texture memory" hint="How much memory the game may use for the world around you, so lower it only if your graphics card runs out." rec={r.streamBudgetMb ? `${r.streamBudgetMb} MB` : r.streamBudgetMb == null ? "Game's own" : "Auto"}>
                    <select className="pc-select" aria-label="Texture memory" value={o.streamBudgetMb ?? ""} onChange={(e) => set({ streamBudgetMb: e.target.value === "" ? null : Number(e.target.value) })}>
                      {(o.streamBudgetMb == null || r.streamBudgetMb == null) && <option value="">Game's own</option>}
                      {BUDGETS.map((n) => <option value={n} key={n}>{n ? n + " MB" : "Auto"}</option>)}
                    </select>
                  </Row>
                  <Row title="Recent texture memory" hint="The most video memory used to keep textures you just passed, and Auto fits your card." rec={pick(KEPT, r.keptMipsMb ?? 0)}>
                    <Choice value={o.keptMipsMb ?? 0} onChange={(v) => set({ keptMipsMb: v || null })} options={KEPT} />
                  </Row>
                  <Toggle title="Give back unused video memory" hint="When your graphics card is nearly full, memory the game is done with is given back. The picture stays the same. It can cause a short hitch, and does nothing while there is room." rec={!r.fixes.LEILA_CARD_ROOM} checked={!o.fixes.LEILA_CARD_ROOM} onChange={(v) => set({ fixes: { ...o.fixes, LEILA_CARD_ROOM: !v } })} />
                  {extra(MEMORY_EASE)}
                  {extra(WHOLE_WORLD, gpu != null && gpu.vramMb < 14336 && "Needs a graphics card with 16 GB or more.")}
                  <Toggle
                    title="First-person view"
                    hint="Play from the character's eyes on foot and in cars, and F7 switches it in the game (game version 1.0.2.1 only)."
                    {...game.toggle("first_person")}
                  />
                  <Toggle title="Lighter drawing of the world" hint="Prepares only the shapes you can see. Turn it off if shapes flicker or go missing." rec={!r.fixes.LEILA_MESH_LEAN} checked={!o.fixes.LEILA_MESH_LEAN} onChange={(v) => set({ fixes: { ...o.fixes, LEILA_MESH_LEAN: !v } })} />
                  <Row title="Resizable BAR / direct card memory" hint="The processor writes straight into the graphics card's memory where your PC is fast enough for it. Auto picks the way that fits. The picture stays the same. Pick Off if the game stutters or things flicker." rec="Auto" note={report ? { text: wayNote } : null}>
                    <Choice value={way} onBarred={() => setBarWhy(true)} onChange={(v) => { setBarWhy(false); set(pickCardWay(v, o)); }}
                      options={[{ value: "auto", label: "Auto" }, { value: "new", label: "New way (experimental)", barred: !barOn }, { value: "off", label: "Off" }]} />
                  </Row>
                  {menuRows("memory")}
                  {menuRows("pace")}
                </Card>
                <Card title="Speed parts to try" description="They do not help every PC. Change one at a time. Compare a speed part under Advanced shows what some of them do on yours.">{menuRows("try")}</Card>
                <Card title="FPS counter">{menuRows("counter")}</Card>
                </>
              )}

              {at("input") && (
                <>
                  <Card title="Input & controller" description="Changes take effect the next time the game starts.">
                    <Toggle
                      title="Keyboard and mouse"
                      hint="Play with keyboard and mouse and switch to a controller when you pick one up, or turn it off for controller only."
                      rec={r.mouseKeyboard}
                      checked={o.mouseKeyboard}
                      onChange={(v) => set({ mouseKeyboard: v })}
                    />
                    <Row title="Button icons" hint="Which button pictures the game shows, and Auto follows what is connected." rec={pick(PROMPTS, r.prompts)}>
                      <Choice value={o.prompts} onChange={(prompts) => set({ prompts })} options={PROMPTS} />
                    </Row>
                      <Row title="Mouse sensitivity" blocked={noMouse} hint="How fast the camera turns with the mouse, unless you changed it inside the game." rec={`${r.mouseSensitivity.toFixed(2)}×`}>
                        <Range min={0.25} max={3} step={0.05} value={o.mouseSensitivity} format={(v) => v.toFixed(2) + "×"} onChange={(mouseSensitivity) => set({ mouseSensitivity })} />
                      </Row>
                      <Row title="Mouse speed while aiming" blocked={noMouse} hint="How fast the camera turns while you aim a weapon on foot. Lower is calmer and leaves the normal camera as it is (game version 1.0.2.1 only)." rec="1.00×">
                        <Choice
                          value={aim}
                          onChange={(v) => game.put("ads_sensitivity", v)}
                          options={(AIM.includes(aim) ? AIM : [...AIM, aim]).map((value) => ({ value, label: Number(value).toFixed(2) + "×" }))}
                        />
                      </Row>
                      <Toggle title="Invert mouse Y axis" blocked={noMouse} hint="Moving the mouse up makes the camera look down, unless you changed it inside the game." rec={r.invertMouse} checked={o.invertMouse} onChange={(invertMouse) => set({ invertMouse })} />
                    {menuRows("mouse")}
                  </Card>
                  <Card title="PlayStation controller">
                    <Row title="DualSense adaptive triggers" hint="Trigger resistance and light bar effects on a DualSense controller." rec={pick(AUTOMATIC, r.triggers)}>
                      <Choice value={o.triggers} onChange={(triggers) => set({ triggers })} options={AUTOMATIC} />
                    </Row>
                    <Row title="DualSense haptic feedback (USB)" hint="Fine rumble on a DualSense controller plugged in with a USB cable." rec={pick(AUTOMATIC, r.haptics)}>
                      <Choice value={o.haptics} onChange={(haptics) => set({ haptics })} options={AUTOMATIC} />
                    </Row>
                    <Row title="PlayStation touchpad" hint="Use the touchpad for the map and swipes, and Split also makes its right side open the menu." rec={pick(TOUCHPAD, r.touchpad)}>
                      <Choice value={o.touchpad} onChange={(touchpad) => set({ touchpad })} options={TOUCHPAD} />
                    </Row>
                    {menuRows("playstation")}
                  </Card>
                  <Card title="Other controllers">{menuRows("lights")}</Card>
                </>
              )}

              {at("audio") && (
                <Card title="Audio" description="Changes take effect the next time the game starts.">
                  <Toggle title="Room echo" hint="Adds the echo of rooms and streets, so turn it off only if sound stutters." rec={r.reverb} checked={o.reverb} onChange={(reverb) => set({ reverb })} />
                  {menuRows("sound")}
                  <Row title="Sound output" hint="Where the game's sound plays. If it is unplugged, Windows' own output is used." rec="Windows' own">
                    <select className="pc-select" aria-label="Sound output" value={game.values.sound_device ?? ""} onChange={(e) => void game.put("sound_device", e.target.value)}>
                      <option value="">Windows' own</option>
                      {outputs.map((name) => <option key={name} value={name} translate="no">{name}</option>)}
                      {game.values.sound_device && !outputs.includes(game.values.sound_device) && <option value={game.values.sound_device}>Not connected now</option>}
                    </select>
                  </Row>
                </Card>
              )}

              {at("graphics") && (
                <>
                <Card title="World detail" description="Changes take effect the next time the game starts.">{rows("World detail")}</Card>
                <Card title="Textures">
                  <Row title="Texture detail" hint="How detailed surfaces are. Lower uses less video memory. Full up close keeps what is right in front of you as sharp as on the console and lowers the rest one step. Auto starts with full detail, goes one or two steps lower when your graphics card's memory is almost full, and goes back up when there is enough room again. With 8 GB or less, One step lower is usually the calmer choice." rec={pick(TEXTURES, r.textureDetail)}>
                    <Choice value={o.textureAuto ? 3 : o.textureNear ? 4 : o.textureDetail} onChange={(v) => set({ textureAuto: v === 3, textureNear: v === 4, ...(v === 3 ? {} : { textureDetail: v === 4 ? 1 : v }) })} options={TEXTURES} />
                  </Row>
                  <Row title="Texture sharpness" hint="How crisp surfaces look farther away. For roads and walls seen at an angle, use 16x texture filtering below." rec={pick(SHARPNESS, rg.textureSharpness)}>
                    <Choice value={g.textureSharpness} onChange={(v) => setG({ textureSharpness: v })} options={SHARPNESS} />
                  </Row>
                  {rows("Textures")}
                  {menuRows("textures")}
                </Card>
                {PICTURE_GROUPS.filter((group) => !["World detail", "Textures", "Finishing"].includes(group.name)).map((group) => (
                  <Card key={group.name} title={group.name}>{rows(group.name)}{group.name === "Shadows" && menuRows("shadows")}</Card>
                ))}
                <Card title="Texture and car distance" description="Fine tuning that few players need. Higher numbers use more video memory.">{menuRows("distance")}</Card>
                <Card title="Finishing">
                  <Toggle title="Depth of field" hint="Blurs what is out of focus. Off keeps the whole picture sharp, also in cutscenes, but small dark spots can show at edges against the sky. The next start takes a little longer after a change." rec={!r.fixes.LEILA_DOF} checked={!o.fixes.LEILA_DOF} onChange={(v) => set({ fixes: { ...o.fixes, LEILA_DOF: !v } })} />
                  <Toggle title="Motion blur" hint="Blurs fast movement, while off gives a crisper picture." rec={rg.motionBlur} checked={g.motionBlur} onChange={(v) => setG({ motionBlur: v })} />
                  <Row title="Motion blur strength" blocked={needs("blur")} hint="How strong the blur is." rec={rg.motionBlurStrength.toFixed(1)}>
                      <Range value={g.motionBlurStrength} min={0.2} max={1.5} step={0.1} onChange={(v) => setG({ motionBlurStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  <Toggle title="Sharpening" hint="Sharpens the final picture a little." blocked={up !== "off" && "Works only when Upscaler is set to Game's own. Use Upscaler sharpening instead."} rec={rg.sharpen} checked={g.sharpen} onChange={(v) => setG({ sharpen: v })} />
                  <Row title="Sharpening strength" blocked={up !== "off" ? "Pick Game's own under Upscaler first." : !g.sharpen && "Turn on Sharpening first."} hint="How strong the sharpening is." rec={rg.sharpenStrength.toFixed(1)}>
                      <Range value={g.sharpenStrength} min={0.1} max={2} step={0.1} onChange={(v) => setG({ sharpenStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  {rows("Finishing")}
                  {menuRows("finishing")}
                </Card>
                </>
              )}

              {at("engine") && (
                <>
                  <Card title="Advanced">
                    <Toggle title="Skip intro movie" hint="Goes straight to the menu without the opening movie." rec={r.skipIntro} checked={o.skipIntro} onChange={(skipIntro) => set({ skipIntro })} />
                    <Toggle title="Extra DLSS details in the log" hint="Writes more DLSS details to the log to help find problems." rec={r.dlssLog} checked={o.dlssLog} onChange={(dlssLog) => set({ dlssLog })} />
                    <Toggle title="Stay open on very slow loads" hint="Keeps the game open when a load takes very long instead of closing it." rec={r.watchdogOff} checked={o.watchdogOff} onChange={(v) => set({ watchdogOff: v })} />
                    {menuRows("start")}
                  </Card>
                  <Card title="Mod menu and Discord">
                    <Toggle title="Leila mod menu (F4)" hint="Press F4 in the game to open Leila's menu, or turn it off to leave it out completely." rec={r.modMenu} checked={o.modMenu} onChange={(v) => set({ modMenu: v })} />
                    <Toggle title="Discord status" hint="Shows on your Discord profile that you are playing Leila and what you are doing, like driving or flying." rec={r.discord} checked={o.discord} onChange={(discord) => set({ discord })} />
                  </Card>
                  <Card title="Speed comparison">
                    {menuRows("compare")}
                    <Row title="Copy the last result" hint="Copies one line with the result, your graphics card and the number of processor threads, to send to someone who helps you. Nothing is sent by itself." note={compared ? { text: compared } : null}>
                      <button className="secondary-button" onClick={copyCompared}>Copy</button>
                    </Row>
                  </Card>
                  <Card title="Game values for tests" description="Leave these as they are unless someone who helps you asks for a change.">{menuRows("tests")}</Card>
                  <Card title="Diagnostics">
                    <Row title="Report a problem" hint="Makes one file with your settings, the last logs and a check of this PC, and copies it so you can paste it in our Discord. It holds no names, saves or pictures. Nothing is sent by itself.">
                      <button className="secondary-button" onClick={onReport}>Report a problem</button>
                    </Row>
                    <Row title="Pack logs for support" hint="Packs the logs into one file for support. Leila takes out the names, folders and keys it knows. Look through the file yourself before you share it." note={packed ? { text: packed } : null}>
                      <button className="secondary-button" disabled={packing} onClick={pack}>{packing ? "Packing…" : "Pack logs"}</button>
                    </Row>
                    <button className="settings-link" onClick={onCopy}>Copy diagnostics <Info size={15} /></button>
                  </Card>
                  <Card title="Folders" description="This version keeps its own files and logs. Changing the install folder offers to move them, and nothing is deleted.">
                    <Row title="Install folder" hint={view.config.installDir}>
                      <div className="segment-control">
                        <button onClick={onDirectory}>Change...</button>
                        <button onClick={() => onOpen("install")}>Open folder</button>
                      </div>
                    </Row>
                    <Row title="Logs folder" hint={view.config.logsFolder ? view.logsDir : `${view.logsDir} (default)`}>
                      <div className="segment-control">
                        <button onClick={() => onLogsDir(true)}>Change...</button>
                        {view.config.logsFolder && <button onClick={() => onLogsDir(false)}>Use default</button>}
                        <button onClick={() => onOpen("logs")}>Open folder</button>
                      </div>
                    </Row>
                  </Card>
                  <Card title="Reset launcher options" description={`Puts every option and fix back to the default for this PC and picks the suggested preset. Frame generation goes back to ${onOff(r.frameGen !== "off").toLowerCase()}, the default here. Your theme, folders, saves and the language of the F1 menu stay. Undo under Preset brings back your preset and most graphics options, but not the rows that go straight into the F1 menu, like controller, map and FPS counter.`}>
                    <button className="secondary-button" onClick={() => {
                      if (confirmReset) { onReset(); setConfirmReset(false); }
                      else setConfirmReset(true);
                    }}>{confirmReset ? "Confirm reset" : "Reset to defaults"}</button>
                  </Card>
                  <Card title="Version">
                    <Row title="Leila">
                      <strong>{versionName(view.appVersion)}</strong>
                    </Row>
                    <Row title="Engine">
                      <strong>{view.engineBuild || view.engineVersion || "none"}</strong>
                    </Row>
                  </Card>
                </>
              )}

              {at("share") && <SharePanel savesDir={view.savesDir} onOpen={onOpen} onChange={onChange} flush={flush} />}

              {at("about") && (
                <>
                  <div className="about-brand panel">
                    <img src={logo} alt="Leila" className="brand-icon" />
                    <h3>
                      Your game.
                      <br />
                      <span className="sunset">Your PC.</span>
                    </h3>
                    <p>Founder: tshado. Developers: miz, ysaak, ribbon. Built on Base L.</p>
                    <span className="pill">{versionName(view.appVersion)}</span>
                  </div>
                  <Card title="Credits">
                    <button className="settings-link" onClick={onCredits}>
                      See the credits <Info size={15} />
                    </button>
                  </Card>
                  <p className="muted about-fineprint">
                    Leila does not provide the game or any of its files. All trademarks belong to their owners. Leila is not affiliated with, endorsed by or connected to the makers of the game.
                  </p>
                </>
              )}
            </motion.div>
          </AnimatePresence>
          </fieldset>
        </section>
      </div>
    </div>
    </HeavyRows.Provider>
  );
}

function Spec({ icon, label, value, sub }: { icon: React.ReactNode; label: string; value: string; sub: string }) {
  return (
    <div className="spec panel">
      <span className="spec-icon">{icon}</span>
      <div>
        <strong>{value}</strong>
        <small>
          {label}
          {sub ? ` / ${sub}` : ""}
        </small>
      </div>
    </div>
  );
}
