import { ModeLine } from "../components/LaunchMode";
import { AnimatePresence, motion } from "motion/react";
import { ArrowLeftRight, Cpu, Gauge, Info, MemoryStick, Monitor, Mountain, RefreshCw, Sparkles, Gamepad2, Volume2, Layers, Wrench } from "lucide-react";
import { createContext, useContext, useEffect, useId, useState } from "react";
import logo from "../assets/logo.png";
import { SharePanel } from "../components/SharePanel";
import { PresetPicker } from "../components/PresetPicker";
import { Enhancements } from "./Enhancements";
import { enhancements } from "../i18n/en";
import type { EnhancementChange } from "../lib/api";
import { FocusChoice } from "../components/PcPicker";
import { api, Focus, Graphics, Options, Report, View } from "../lib/api";
import { nearest, onOff, pick, recommended } from "../lib/options";
import { versionName } from "../lib/version";

const TABS = [
  { id: "preset", name: "Preset & your PC", icon: Cpu },
  { id: "enhancements", name: enhancements.title, icon: Sparkles },
  { id: "display", name: "Display", icon: Monitor },
  { id: "upscale", name: "Upscaling & frame generation", icon: Layers },
  { id: "graphics", name: "Graphics", icon: Mountain },
  { id: "performance", name: "Performance", icon: Gauge },
  { id: "input", name: "Input & controller", icon: Gamepad2 },
  { id: "audio", name: "Audio", icon: Volume2 },
  { id: "engine", name: "Advanced", icon: Wrench },
  { id: "share", name: "Share and back up", icon: ArrowLeftRight },
  { id: "about", name: "About Leila", icon: Info },
];

const QUALITY = [
  { value: "console", label: "As tested", scale: 0.72 },
  { value: "dlaa", label: "Native", scale: 1 },
  { value: "ultraquality", label: "Ultra Quality", scale: 0.77 },
  { value: "quality", label: "Quality", scale: 0.667 },
  { value: "balanced", label: "Balanced", scale: 0.58 },
  { value: "performance", label: "Performance", scale: 0.5 },
  { value: "ultraperformance", label: "Ultra Performance", scale: 0.333 },
];

const OUTPUT: Record<string, [number, number]> = { "720": [1280, 720], "3440x1440": [3440, 1440], "5120x1440": [5120, 1440], "1080": [1920, 1080], "1440": [2560, 1440], "4k": [3840, 2160] };

function myScreen(): string {
  const w = Math.round(window.screen.width * window.devicePixelRatio);
  const h = Math.round(window.screen.height * window.devicePixelRatio);
  if (w > h * 2) return w >= 5120 && h >= 1440 ? "5120x1440" : w >= 3440 && h >= 1440 ? "3440x1440" : "1080";
  return w >= 3840 && h >= 2160 ? "4k" : w >= 2560 && h >= 1440 ? "1440" : w >= 1920 && h >= 1080 ? "1080" : "720";
}

function drawnAt(resolution: string, quality: string): string {
  const [w, h] = OUTPUT[resolution === "auto" ? myScreen() : resolution] ?? OUTPUT["1080"];
  const s = QUALITY.find((q) => q.value === quality)?.scale ?? 0.72;
  return s >= 1 ? `${w}x${h}` : `${Math.round(w * s)}x${Math.round(h * s)}`;
}

const CONSOLES = [{ value: "series-s", label: "Series S" }, { value: "series-x", label: "Series X" }];
const RESOLUTIONS = [
  { value: "auto", label: "My screen" },
  { value: "720", label: "720p" },
  { value: "1080", label: "1080p" },
  { value: "1440", label: "1440p" },
  { value: "3440x1440", label: "3440×1440" },
  { value: "5120x1440", label: "5120×1440" },
  { value: "4k", label: "4K" },
];
const UPSCALERS = (rtx: boolean) => [
  { value: "auto", label: "Auto" },
  { value: "dlss", label: "DLSS", disabled: !rtx },
  { value: "fsr", label: "FSR" },
  { value: "off", label: "Game's own" },
];
const DLSS_MODELS = [{ value: "newest", label: "Auto" }, ...["J", "K", "L", "M"].map((value) => ({ value, label: value })), { value: "classic", label: "Classic" }];
const OVERLAYS = [{ value: "off", label: "Off" }, { value: "mini", label: "Small" }, { value: "medium", label: "Detailed" }];
const CAPS = [0, 20, 30, 45, 60, 90, 120].map((value) => ({ value, label: value ? String(value) : "No limit" }));
const PROMPTS = [{ value: "auto", label: "Auto" }, { value: "keys", label: "Keys" }, { value: "xbox", label: "Xbox" }, { value: "playstation", label: "PlayStation" }];
const AUTOMATIC = [{ value: "auto", label: "Auto" }, { value: "1", label: "On" }, { value: "0", label: "Off" }];
const TOUCHPAD = [{ value: "auto", label: "Auto" }, { value: "map", label: "Map only" }, { value: "split", label: "Split" }, { value: "off", label: "Off" }];
const DECORATIONS = [{ value: 0, label: "Full" }, { value: 1, label: "Half" }, { value: 2, label: "Quarter" }, { value: 3, label: "Eighth" }];
const SHARPNESS = [{ value: 1, label: "Soft" }, { value: 0, label: "Normal" }, { value: -0.5, label: "Sharp" }, { value: -1, label: "Sharper" }, { value: -1.5, label: "Max" }];
const TEXTURES = [{ value: 0, label: "Full" }, { value: 1, label: "One step lower" }, { value: 2, label: "Two steps lower" }];
const DISTANCE = [{ value: 0.3, label: "Quarter" }, { value: 0.5, label: "Half" }, { value: 0.75, label: "Three quarters" }, { value: 1, label: "Full" }];
const GRASS = [{ value: 0.25, label: "Little" }, { value: 0.5, label: "Console" }, { value: 0.75, label: "More" }, { value: 1, label: "Most" }];
const SMALL = [{ value: 0.5, label: "Show more" }, { value: 1, label: "Console" }, { value: 2, label: "Show fewer" }];
const WATER = [{ value: "low", label: "Low" }, { value: "medium", label: "Medium" }, { value: "high", label: "High" }];
const SAMPLES = [1, 2, 4].map((n) => ({ value: n, label: String(n) }));
const BUDGETS = [0, 2000, 2500, 3000, 4000, 5000, 6000];
const KEPT = [0, 128, 256, 512].map((value) => ({ value, label: value ? `${value} MB` : "Auto" }));
const PLACEMENT = [{ value: "fast", label: "Fast" }, { value: "together", label: "Together" }];
const REFLEX = [{ value: "off", label: "Off" }, { value: "on", label: "On" }, { value: "boost", label: "Boost" }];

function Card({ title, description, children }: { title: string; description?: string; children: React.ReactNode }) {
  return (
    <section className="settings-card glass-card">
      <h3>{title}</h3>
      {description && <p className="card-description">{description}</p>}
      {children}
    </section>
  );
}

const SettingName = createContext("");

function Row({ title, hint, rec, children }: { title: string; hint?: string; rec?: string; children: React.ReactNode }) {
  return (
    <div className="setting-row" role="group" aria-label={title}>
      <div>
        <strong>
          {title}
          {rec && <span className="option-tag">Recommended: {rec}</span>}
        </strong>
        {hint && <p>{hint}</p>}
      </div>
      <SettingName.Provider value={title}>{children}</SettingName.Provider>
    </div>
  );
}

function GameOptions() {
  const [error, setError] = useState("");
  const [values, setValues] = useState<Record<string, string>>({});
  useEffect(() => {
    api.gameOptions().then((list) => setValues(Object.fromEntries(list.map(([k, v]) => [k, v ?? ""]))), (e) => setError(String(e)));
  }, []);
  const put = (key: string, value: string) => {
    setValues((v) => ({ ...v, [key]: value }));
    setError("");
    api.setGameOption(key, value).catch((e) => { setError(String(e)); setValues(values); });
  };
  return (
    <>
      {error && <p className="inline-notice error">{error}</p>}
      <Toggle
        title="First-person view"
        hint="Play from the character's eyes on foot and in cars, and F7 switches it in the game (game version 1.0.2.1 only)."
        rec={false}
        checked={values.first_person === "on"}
        onChange={(v) => put("first_person", v ? "on" : "off")}
      />
    </>
  );
}

function Toggle({ title, hint, rec, checked, onChange, disabled }: { title: string; hint?: string; rec?: boolean; checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <Row title={title} hint={hint} rec={rec === undefined ? undefined : onOff(rec)}>
      <button className="toggle" role="switch" aria-label={title} aria-checked={checked} onClick={() => onChange(!checked)} disabled={disabled}>
        <span />
      </button>
    </Row>
  );
}

function Choice<T extends string | number>({ value, options, onChange, disabled }: { value: T; options: { value: T; label: string; disabled?: boolean }[]; onChange: (v: T) => void; disabled?: boolean }) {
  return (
    <div className="segment-control">
      {options.map((o) => (
        <button key={String(o.value)} aria-pressed={o.value === value} disabled={disabled || o.disabled} onClick={() => onChange(o.value)}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

function Range({ value, min, max, step, onChange, format }: { value: number; min: number; max: number; step: number; onChange: (v: number) => void; format?: (v: number) => string }) {
  return (
    <label className="range">
      <input aria-label={useContext(SettingName)} type="range" min={min} max={max} step={step} value={value} onChange={(e) => onChange(Number(e.target.value))} />
      <span>{format ? format(value) : value}</span>
    </label>
  );
}

export function Settings({
  view,
  onEnhance,
  report,
  onChange,
  onPresetApplied,
  onPickPc,
  onResetPc,
  onRecommended,
  flush,
  locked,
  onCopy,
  onOpen,
  onCredits,
  onDirectory,
  onLogsDir,
  startTab,
}: {
  view: View;
  onEnhance: (action: EnhancementChange) => void;
  report: Report | null;
  onChange: (o: Options) => void;
  onPresetApplied: (o: Options) => void;
  onPickPc: () => void;
  onResetPc: (focus?: Focus) => void;
  onRecommended: (tier?: string) => void;
  flush: () => Promise<void>;
  locked: boolean;
  onCopy: () => void;
  onOpen: (which: string) => void;
  onCredits: () => void;
  onDirectory: () => void;
  onLogsDir: (pick: boolean) => void;
  startTab: string;
}) {
  const [tab, setTab] = useState(startTab);
  const sectionId = useId();
  const [confirmReset, setConfirmReset] = useState(false);
  useEffect(() => {
    document.getElementById(sectionId)?.closest(".screen-stage")?.scrollTo(0, 0);
    setConfirmReset(false);
  }, [tab, sectionId]);
  const o = view.config.options;
  const g = o.graphics;
  const r = recommended(o);
  const rg = r.graphics;
  const gpu = report?.specs.gpu;
  const nvidia = gpu?.vendor === "NVIDIA";
  const rtx = Boolean(gpu && gpu.vendor === "NVIDIA" && gpu.name.toUpperCase().includes("RTX"));
  const rtx40 = Boolean(gpu && /RTX\s*(40|50)\d\d/i.test(gpu.name));
  const rtx30 = Boolean(gpu && /RTX\s*30\d\d/i.test(gpu.name));
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const up = ["auto", "dlss", "fsr", "off"].includes(o.upscaler) ? (o.upscaler === "dlss" && !rtx ? "fsr" : o.upscaler) : "auto";
  const usesDlss = rtx && (up === "auto" || up === "dlss");
  const quality = QUALITY.some((q) => q.value === o.dlss) ? o.dlss : "console";
  const setG = (patch: Partial<Graphics>) => onChange({ ...o, preset: "custom", graphics: { ...g, ...patch } });
  const qualities = QUALITY.map((q) => ({ value: q.value, label: q.label }));

  return (
    <div className="page settings-page">
      <div className="settings-layout">
        <nav className="settings-nav" aria-label="Settings sections">
          {TABS.map((t) => (
            <button key={t.id} aria-current={tab === t.id ? "page" : undefined} onClick={() => setTab(t.id)}>
              <t.icon size={16} />
              {t.name}
              {tab === t.id && <motion.i layoutId="setting-marker" />}
            </button>
          ))}
        </nav>
        <section id={sectionId} className="settings-content">
          {locked && <p className="inline-notice">Settings are locked while the game is starting or running.</p>}
          <fieldset disabled={locked}>
          <AnimatePresence mode="wait">
            <motion.div key={tab} initial={{ opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -5 }} transition={{ duration: 0.18 }}>

              {!view.settingsFound && tab === "graphics" && (
                <p className="inline-notice">Some graphics options appear after the game has started once.</p>
              )}

              {tab === "enhancements" && (
                <Enhancements view={view} onChange={onEnhance} flush={flush} />
              )}

              {tab === "preset" && (
                <>
                  <PresetPicker options={o} saved={view.presets} locked={locked} flush={flush} onApplied={onPresetApplied} onCustom={() => setTab("display")} />
                  <div className="panel pc-entry">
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
                    <Spec icon={<Monitor size={17} />} label="GRAPHICS" value={gpu ? gpu.name : report ? "Not found" : "Reading..."} sub={gpu ? (gpu.sharedMb ? `${Math.round(gpu.sharedMb / 1024)} GB shared memory` : `${Math.round(gpu.vramMb / 1024)} GB video memory`) : ""} />
                    <Spec icon={<MemoryStick size={17} />} label="MEMORY" value={report ? `${Math.round(report.specs.ramMb / 1024)} GB` : "Reading..."} sub="System memory" />
                    <Spec icon={<Gauge size={17} />} label="SYSTEM" value={report ? report.specs.os : "Reading..."} sub="Windows" />
                  </div>
                </>
              )}

              {tab === "display" && (
                <>
                  <Card title="Display">
                    <Row title="Console profile" hint="Which console the game runs as: Series S is lighter and Series X is sharper." rec={pick(CONSOLES, r.console)}>
                      <Choice value={o.console} onChange={(v) => set({ console: v })} options={CONSOLES} />
                    </Row>
                    <Row title="Output resolution" hint="The size of the picture. My screen picks the best fit for your monitor, ultrawide included. A bigger size makes the game slower." rec={pick(RESOLUTIONS, r.resolution)}>
                      <Choice value={o.resolution === "1080to1440" ? "1440" : o.resolution} onChange={(v) => set({ resolution: v })} options={RESOLUTIONS} />
                    </Row>
                  </Card>
                  <Card title="Picture">
                    <Row title="Brightness" hint="How bright the game looks, where 15 is the normal level." rec={String(rg.gamma)}>
                      <Range value={g.gamma} min={0} max={30} step={1} onChange={(v) => setG({ gamma: v })} />
                    </Row>
                  </Card>
                  <Card title="Window">
                    <Toggle title="Fullscreen" hint="Fills the whole screen without a window border." rec={r.fullscreen} checked={o.fullscreen} onChange={(v) => set({ fullscreen: v })} />
                    <Toggle
                      title="HDR"
                      hint="Brighter highlights on HDR screens, after you turn on HDR in Windows with Win + Alt + B."
                      rec={r.hdr}
                      checked={o.hdr}
                      onChange={(v) => set({ hdr: v })}
                    />
                    {o.hdr && <Row title="HDR menu brightness" hint="How bright menus and the on-screen display are in HDR." rec={String(r.paperWhite)}>
                      <Range value={o.paperWhite} min={80} max={500} step={10} onChange={(v) => set({ paperWhite: v })} />
                    </Row>}
                    <Toggle title="Stretch to fill" hint="Stretches the picture to remove black bars, which changes its shape." rec={r.stretch} checked={o.stretch} onChange={(stretch) => set({ stretch })} />
                  </Card>
                </>
              )}

              {tab === "upscale" && (
                <>
                  <Card title="Upscaling & frame generation">
                    <ModeLine view={view} />
                    <Row title="Upscaler" hint={rtx ? "Draws a smaller picture and sharpens it to your screen, and Auto uses DLSS on this card." : "Draws a smaller picture and sharpens it to your screen, and Auto uses FSR on this card."} rec={pick(UPSCALERS(rtx), r.upscaler)}>
                      <Choice
                        value={up}
                        onChange={(v) => set({ upscaler: v, frameGen: v === "off" ? "off" : v === "fsr" && o.frameGen === "dlss" ? "fsr" : o.frameGen })}
                        options={UPSCALERS(rtx)}
                      />
                    </Row>
                    {up !== "off" && (
                      <Row title="Upscaling quality" hint={`Lower is faster and softer, and the game is now drawn at ${drawnAt(o.resolution, quality)}.`} rec={pick(qualities, r.dlss)}>
                        <Choice value={quality} onChange={(v) => set({ dlss: v })} options={qualities} />
                      </Row>
                    )}
                    {usesDlss && (
                      <Row title="DLSS version" hint="Which DLSS look to use, and Auto picks the best one for the quality you chose." rec={pick(DLSS_MODELS, r.dlssModel)}>
                        <Choice value={o.dlssModel} onChange={(v) => set({ dlssModel: v })} options={DLSS_MODELS} />
                      </Row>
                    )}
                    {up !== "off" && (
                      <Row title="Upscaler sharpness" hint="How much the upscaled picture is sharpened, where too much adds bright edges." rec={r.sharpening.toFixed(1)}>
                        <Range value={o.sharpening} min={0} max={1} step={0.1} onChange={(sharpening) => set({ sharpening })} format={(v) => (v < 0.05 ? "Off" : v.toFixed(1))} />
                      </Row>
                    )}
                  </Card>
                  <Card title="Frames">
                    <Row
                      title="Frame generation"
                      hint={`Adds in-between frames for smoother motion while controls react at the normal speed${rtx40 ? "." : rtx30 ? ". DLSS on this card uses a community mod Leila sets up for you, and it is experimental." : ", and this card uses FSR."}`}
                      rec={pick([{ value: "off", label: "Off" }, { value: "dlss", label: "DLSS" }, { value: "fsr", label: "FSR" }], r.frameGen)}
                    >
                      <Choice
                        value={o.frameGen}
                        disabled={up === "off"}
                        onChange={(v) => set({ frameGen: v })}
                        options={[
                          { value: "off", label: "Off" },
                          { value: "dlss", label: "DLSS", disabled: !usesDlss || !(rtx40 || rtx30) },
                          { value: "fsr", label: "FSR" },
                        ]}
                      />
                    </Row>
                    {o.frameGen === "dlss" && usesDlss && (
                      <Row title="Added frames" hint="How many frames you see for each real one. 3x and 4x on RTX 30 and 40 cards use a community mod Leila sets up for you, and they are experimental." rec={`${r.frameGenX}x`}>
                        <Choice value={o.frameGenX} onChange={(v) => set({ frameGenX: v })} options={[{ value: 2, label: "2x" }, { value: 3, label: "3x", disabled: !(rtx40 || rtx30) }, { value: 4, label: "4x", disabled: !(rtx40 || rtx30) }]} />
                      </Row>
                    )}
                    {o.frameGen === "dlss" && usesDlss && rtx40 && (
                      <Row title="Frame timing" hint="Who spaces out the added frames, NVIDIA's own tool or Leila." rec={r.framePacing === "leila" ? "Leila's own" : "NVIDIA"}>
                        <Choice
                          value={o.framePacing === "leila" ? "leila" : "streamline"}
                          onChange={(v) => set({ framePacing: v })}
                          options={[
                            { value: "streamline", label: "NVIDIA" },
                            { value: "leila", label: "Leila's own" },
                          ]}
                        />
                      </Row>
                    )}
                    <Toggle title="Keep menus out of added frames" hint="Keeps menus and the on-screen display sharp when frames are added." rec={r.hudless} checked={o.hudless} onChange={(hudless) => set({ hudless })} />
                  </Card>
                </>
              )}

              {tab === "performance" && (
                <Card title="Performance">
                  <Row title="FPS counter" hint="Shows your frame rate on screen while you play." rec={pick(OVERLAYS, r.overlay)}>
                    <Choice value={o.overlay} onChange={(overlay) => set({ overlay })} options={OVERLAYS} />
                  </Row>
                  <Row title="Frame rate limit" hint="Caps the frame rate, which can make uneven motion steadier." rec={pick(CAPS, r.fpsCap)}>
                    <Choice value={o.fpsCap} onChange={(fpsCap) => set({ fpsCap })} options={CAPS} />
                  </Row>
                  <Row title="Effect wait" hint="The longest a frame waits for a new effect, which can cut hitches but may show effects a moment late." rec={r.pipelineWait ? `${r.pipelineWait} ms` : "Off"}>
                    <Range value={o.pipelineWait} min={0} max={16} step={1} format={(v) => (v ? `${v} ms` : "Off")} onChange={(pipelineWait) => set({ pipelineWait })} />
                  </Row>
                  <Row title="Processor use" hint="How the game spreads its work over your processor, and Fast suits most PCs." rec={r.fixes.LEILA_CORES ? "Together" : "Fast"}>
                    <Choice value={o.fixes.LEILA_CORES ? "together" : "fast"} options={PLACEMENT} onChange={(v) => set({ fixes: { ...o.fixes, LEILA_CORES: v === "together" } })} />
                  </Row>
                  <Row title="Texture memory" hint="How much memory the game may use for the world around you, so lower it only if your graphics card runs out." rec={r.streamBudgetMb ? `${r.streamBudgetMb} MB` : "Auto"}>
                    <select className="pc-select" aria-label="Texture memory" value={o.streamBudgetMb ?? ""} onChange={(e) => set({ streamBudgetMb: Number(e.target.value) })}>
                      {o.streamBudgetMb == null && <option value="" disabled>Game's own</option>}
                      {BUDGETS.map((n) => <option value={n} key={n}>{n ? n + " MB" : "Auto"}</option>)}
                    </select>
                  </Row>
                  <Row title="Recent texture memory" hint="The most graphics memory used to keep textures you just passed, and Auto fits your card." rec={pick(KEPT, r.keptMipsMb ?? 0)}>
                    <Choice value={o.keptMipsMb ?? 0} onChange={(v) => set({ keptMipsMb: v || null })} options={KEPT} />
                  </Row>
                  <Row title="NVIDIA Reflex" hint={nvidia ? "Makes controls react sooner, and Boost also keeps the graphics card at full speed." : "Makes controls react sooner, but only on NVIDIA cards."} rec={pick(REFLEX, r.reflex)}>
                    <Choice value={o.reflex} disabled={!nvidia} onChange={(reflex) => set({ reflex })} options={REFLEX} />
                  </Row>
                  <GameOptions />
                </Card>
              )}

              {tab === "input" && (
                <>
                  <Card title="Input & controller" description="Changes take effect the next time the game starts.">
                    <Toggle
                      title="Mouse and keyboard"
                      hint="Play with keyboard and mouse and switch to a controller when you pick one up, or turn it off for controller only."
                      rec={r.mouseKeyboard}
                      checked={o.mouseKeyboard}
                      onChange={(v) => set({ mouseKeyboard: v })}
                    />
                    <Row title="Button pictures" hint="Which button pictures the game shows, and Auto follows what is connected." rec={pick(PROMPTS, r.prompts)}>
                      <Choice value={o.prompts} onChange={(prompts) => set({ prompts })} options={PROMPTS} />
                    </Row>
                    {o.mouseKeyboard && <>
                      <Row title="Mouse sensitivity" hint="How fast the camera turns with the mouse, unless you changed it inside the game." rec={`${r.mouseSensitivity.toFixed(2)}×`}>
                        <Range min={0.25} max={3} step={0.05} value={o.mouseSensitivity} format={(v) => v.toFixed(2) + "×"} onChange={(mouseSensitivity) => set({ mouseSensitivity })} />
                      </Row>
                      <Toggle title="Invert vertical look" hint="Moving the mouse up makes the camera look down, unless you changed it inside the game." rec={r.invertMouse} checked={o.invertMouse} onChange={(invertMouse) => set({ invertMouse })} />
                    </>}
                  </Card>
                  <Card title="PlayStation controller">
                    <Row title="Adaptive triggers" hint="Trigger resistance and light bar effects on a DualSense controller." rec={pick(AUTOMATIC, r.triggers)}>
                      <Choice value={o.triggers} onChange={(triggers) => set({ triggers })} options={AUTOMATIC} />
                    </Row>
                    <Row title="USB rumble" hint="Fine rumble on a DualSense controller plugged in with a USB cable." rec={pick(AUTOMATIC, r.haptics)}>
                      <Choice value={o.haptics} onChange={(haptics) => set({ haptics })} options={AUTOMATIC} />
                    </Row>
                    <Row title="Touchpad" hint="Use the touchpad for the map and swipes, and Split also makes its right side open the menu." rec={pick(TOUCHPAD, r.touchpad)}>
                      <Choice value={o.touchpad} onChange={(touchpad) => set({ touchpad })} options={TOUCHPAD} />
                    </Row>
                  </Card>
                </>
              )}

              {tab === "audio" && (
                <Card title="Audio" description="Changes take effect the next time the game starts.">
                  <Toggle title="Room echo" hint="Adds the echo of rooms and streets, so turn it off only if sound stutters." rec={r.reverb} checked={o.reverb} onChange={(reverb) => set({ reverb })} />
                </Card>
              )}

              {tab === "graphics" && (
                <>
                <Card title="World detail">
                  <Row title="Detail distance" hint="How far away buildings, cars and props keep full detail." rec={pick(DISTANCE, rg.detailDistance)}>
                    <Choice value={nearest(DISTANCE, g.detailDistance)} onChange={(v) => setG({ detailDistance: v })} options={DISTANCE} />
                  </Row>
                  <Row title="Grass" hint="How much grass and ground plants are drawn, mostly outside the city." rec={pick(GRASS, rg.grass)}>
                    <Choice value={nearest(GRASS, g.grass)} onChange={(v) => setG({ grass: v })} options={GRASS} />
                  </Row>
                  <Row title="Small things far away" hint="How many small things are drawn in the distance, where fewer is faster." rec={pick(SMALL, rg.smallObjects)}>
                    <Choice value={nearest(SMALL, g.smallObjects)} onChange={(v) => setG({ smallObjects: v })} options={SMALL} />
                  </Row>
                  <Row title="Decorations" hint="How sharp painted details like road markings and posters are." rec={pick(DECORATIONS, rg.decorations)}>
                    <Choice value={g.decorations} onChange={(v) => setG({ decorations: v })} options={DECORATIONS} />
                  </Row>
                  <Row title="Texture sharpness" hint="How crisp surfaces stay when seen at an angle or far away." rec={pick(SHARPNESS, rg.textureSharpness)}>
                    <Choice value={g.textureSharpness} onChange={(v) => setG({ textureSharpness: v })} options={SHARPNESS} />
                  </Row>
                  <Row title="Texture detail" hint="How detailed surfaces are, so lower it only if your graphics card runs out of memory." rec={pick(TEXTURES, r.textureDetail)}>
                    <Choice value={o.textureDetail} onChange={(v) => set({ textureDetail: v })} options={TEXTURES} />
                  </Row>
                  <Toggle title="Rounder trees" hint="Makes trees rounder and more detailed up close." rec={rg.treeTessellation} checked={g.treeTessellation} onChange={(v) => setG({ treeTessellation: v })} />
                  <Toggle title="Damage" hint="Shows dents, broken glass and torn parts on cars and objects." rec={rg.damageModels} checked={g.damageModels} onChange={(v) => setG({ damageModels: v })} />
                </Card>

                  <Card title="Light">
                    <Toggle
                      title="Ray-traced moving shadows"
                      hint="Exact shadows from moving things, while off is faster."
                      rec={r.rtShadows}
                      checked={o.rtShadows}
                      onChange={(v) => set({ rtShadows: v })}
                    />
                    <Toggle title="Sharp fog and light rays" hint="Draws fog and light rays at full sharpness, which costs a lot of speed." rec={rg.fullVolumetrics} checked={g.fullVolumetrics} onChange={(fullVolumetrics) => setG({ fullVolumetrics })} />
                    <Row title="Contact shadows" hint="Soft shadows in corners and under objects, where more is smoother and slower." rec={String(rg.ambientOcclusion)}>
                      <Choice value={nearest(SAMPLES, g.ambientOcclusion)} onChange={(v) => setG({ ambientOcclusion: v })} options={SAMPLES} />
                    </Row>
                  </Card>
                  <Card title="Shadows">
                    <Toggle title="Long shadows" hint="Shadows reach farther, most of all at sunrise and sunset." rec={rg.longShadows} checked={g.longShadows} onChange={(v) => setG({ longShadows: v })} />
                    <Toggle title="Smoke and fire shadows" hint="Smoke, dust and fire cast shadows." rec={rg.particleShadows} checked={g.particleShadows} onChange={(v) => setG({ particleShadows: v })} />
                    <Toggle title="Coloured shadows" hint="Shadows through coloured glass take on its colour." rec={rg.tintedShadows} checked={g.tintedShadows} onChange={(v) => setG({ tintedShadows: v })} />
                  </Card>
                  <Card title="Reflections">
                    <Row title="Water reflections" hint="How much of the world shows in water, where higher is clearer and slower." rec={pick(WATER, rg.waterReflections)}>
                      <Choice value={g.waterReflections === "lowest" ? "low" : g.waterReflections} onChange={(v) => setG({ waterReflections: v })} options={WATER} />
                    </Row>
                    <Toggle title="Water reflects the screen" hint="Water also reflects the cars, people and lights you can see." rec={rg.screenReflections} checked={g.screenReflections} onChange={(v) => setG({ screenReflections: v })} />
                  </Card>

                <Card title="Finishing">
                  <Toggle title="Motion blur" hint="Blurs fast movement, while off gives a crisper picture." rec={rg.motionBlur} checked={g.motionBlur} onChange={(v) => setG({ motionBlur: v })} />
                  {g.motionBlur && (
                    <Row title="Motion blur strength" hint="How strong the blur is." rec={rg.motionBlurStrength.toFixed(1)}>
                      <Range value={g.motionBlurStrength} min={0.2} max={1.5} step={0.1} onChange={(v) => setG({ motionBlurStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  )}
                  <Toggle title="Sharpening" hint={up === "off" ? "Sharpens the final picture a little." : "Works only when Upscaler is set to Game's own, so use Upscaler sharpness instead."} rec={rg.sharpen} checked={g.sharpen} disabled={up !== "off"} onChange={(v) => setG({ sharpen: v })} />
                  {g.sharpen && up === "off" && (
                    <Row title="Sharpening strength" hint="How strong the sharpening is." rec={rg.sharpenStrength.toFixed(1)}>
                      <Range value={g.sharpenStrength} min={0.1} max={2} step={0.1} onChange={(v) => setG({ sharpenStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  )}
                </Card>
                </>
              )}

              {tab === "engine" && (
                <>
                  <Card title="Advanced">
                    <Toggle title="Skip intro movie" hint="Goes straight to the menu without the opening movie." rec={r.skipIntro} checked={o.skipIntro} onChange={(skipIntro) => set({ skipIntro })} />
                    <Toggle title="Extra DLSS details in the log" hint="Writes more DLSS details to the log to help find problems." rec={r.dlssLog} checked={o.dlssLog} onChange={(dlssLog) => set({ dlssLog })} />
                    <Toggle title="Stay open on very slow loads" hint="Keeps the game open when a load takes very long instead of closing it." rec={r.watchdogOff} checked={o.watchdogOff} onChange={(v) => set({ watchdogOff: v })} />
                  </Card>
                  <Card title="Mod menu and Discord">
                    <Toggle title="Leila mod menu" hint="Press F4 in the game to open Leila's menu, or turn it off to leave it out completely." rec={r.modMenu} checked={o.modMenu} onChange={(v) => set({ modMenu: v })} />
                    <Toggle title="Discord status" hint="Shows on your Discord profile that you are playing Leila and what you are doing, like driving or flying." rec={r.discord} checked={o.discord} onChange={(discord) => set({ discord })} />
                  </Card>
                  <Card title="Diagnostics">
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
                  <Card title="Reset launcher options" description="Puts every option back to the default for this PC, but keeps your theme, folders, saves and in-game settings.">
                    <button className="secondary-button" onClick={() => {
                      if (confirmReset) { onRecommended("reset"); setConfirmReset(false); }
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

              {tab === "share" && <SharePanel savesDir={view.savesDir} onOpen={onOpen} onChange={onChange} flush={flush} />}

              {tab === "about" && (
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
