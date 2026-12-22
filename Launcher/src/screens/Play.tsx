import { art } from "../lib/art";
import { modeLabel } from "../components/LaunchMode";
import { ArrowUpRight, Check, CheckCircle2, CircleAlert, Cpu, Gauge, Gamepad2, ListChecks, Loader2, Square, Wrench } from "lucide-react";
import { motion } from "motion/react";
import { useEffect, useRef, useState } from "react";
import { CommonIssues } from "../components/CommonIssues";
import { GlowCard } from "../components/GlowCard";
import { LaunchCard } from "../components/LaunchCard";
import { QuickSettings } from "../components/QuickSettings";
import { usePresets } from "../components/PresetPicker";
import { api, Check as PcCheck, Heap, Options, Progress, Report, Status, View, Warning } from "../lib/api";
import { nextStep, Target } from "../lib/issues";
import { reveal } from "../lib/reveal";

const heroArt = art.hero;

const rise = (delay: number) => ({ initial: { opacity: 0, y: 20 }, animate: { opacity: 1, y: 0 }, transition: { duration: 0.6, delay, type: "spring" as const } });

export function Play({
  view,
  report,
  status,
  progress,
  tips,
  onLibrary,
  onSettings,
  onCustom,
  onPrerequisites,
  onFixes,
  onGo,
  onLaunch,
  onStop,
  onClose,
  onLogs,
  onCopy,
  onOptions,
  onPresetApplied,
  flush,
}: {
  view: View;
  report: Report | null;
  status: Status;
  progress: Progress | null;
  tips: number;
  onLibrary: () => void;
  onSettings: () => void;
  onCustom: () => void;
  onPrerequisites: () => void;
  onFixes: () => void;
  onGo: (target: Target) => void;
  onLaunch: () => void;
  onStop: () => void;
  onClose: () => void;
  onLogs: () => void;
  onCopy: () => void;
  onOptions: (o: Options) => void;
  onPresetApplied: (o: Options) => void;
  flush: () => Promise<void>;
}) {
  const o = view.config.options;
  const hasBuild = Boolean(view.config.gameDir);
  const running = status.state === "running";
  const preparing = status.state === "preparing";
  const pct = progress && progress.total > 0 ? Math.min(100, (progress.current / progress.total) * 100) : null;
  const { status: presetStatus, find } = usePresets(o, view.presets);
  const preset = presetStatus?.current === "custom" ? "Custom" : find(presetStatus?.current)?.name ?? "Preset";

  const error = status.state === "error";
  const step = error ? nextStep(status, o) : null;
  const failure = useRef<HTMLElement>(null);
  useEffect(() => {
    if (error) reveal(failure.current);
  }, [error, status.message]);
  const resolution = ({
    auto: "My screen", "720": "1280×720", "1080": "1920×1080",
    "1440": "2560×1440", "4k": "3840×2160",
  } as Record<string, string>)[o.resolution] ?? o.resolution.replace("x", "×");
  let heading = "Ready to play";
  let hint = `${resolution} · ${o.console === "series-x" ? "Series X" : "Series S"} · ${o.fpsCap ? o.fpsCap + " FPS cap" : "Unlocked"}`;
  if (running) {
    heading = "Playing";
    hint = "If the game does not respond, press Stop.";
  } else if (preparing) {
    heading = progress?.label ?? "Getting ready";
    hint = progress?.detail || status.message;
  } else if (error) {
    heading = status.playing ? "The game closed" : "Unable to start";
    hint = "The reason is at the top of this page.";
  } else if (!hasBuild) {
    heading = "Add your build";
    hint = "Choose your game folder in the Library to get started.";
  } else if (!view.engineBundled) {
    heading = "Engine missing";
    hint = "This copy of Leila was built without the engine.";
  }

  const label = running ? "Running" : preparing ? (pct != null ? `${pct.toFixed(0)}%` : "Working") : hasBuild ? "Launch" : "Add build";

  return (
    <div className="page home-page">
      {error && <section ref={failure} tabIndex={-1} className="launch-error panel" role="alert">
        <p>{status.message}</p>
        {step && <p className="launch-step"><b>Try this first:</b> {step.text}</p>}
        <div className="check-actions">
          {status.code === "running" && <button className="primary-button" onClick={onClose}>Close the game</button>}
          {step && <button className="primary-button" onClick={() => onGo(step.target)}>{step.action}</button>}
          {step?.target.to !== "check" && <button className="secondary-button" onClick={onPrerequisites}>Check this PC</button>}
          {step?.target.to !== "fix" && <button className="secondary-button" onClick={onFixes}>See fixes</button>}
          <button className="secondary-button" onClick={onLogs}>Open logs</button>
          <button className="secondary-button" onClick={onCopy}>Copy diagnostics</button>
        </div>
      </section>}

      <motion.div className="home-banner-wrap" {...rise(0.1)}>
        <div className="home-banner-glow" />
        <GlowCard className="home-banner" beam>
          <div className="home-flare" aria-hidden="true" />
          <div className="home-banner-wrapper">
            <div className="home-brand-line">
              <span>
                Welcome to <b>Leila</b>
              </span>
            </div>
            <h1 className="home-banner-title">{heading}</h1>
            {(running || (preparing && progress?.stage !== "check")) && (
              <div className="home-banner-actions">
                <button className="home-stop" onClick={onStop}>
                  <Square size={12} fill="currentColor" /> {preparing ? "Cancel" : "Stop"}
                </button>
              </div>
            )}
            <span className="home-banner-hint" role="status">{hint}</span>
            {view.mode.pending && !preparing && !error && !running && <small className="home-note">* FSR until the NVIDIA files are ready</small>}
            {view.firstStart && hasBuild && !running && !error && <small className="home-note">The first start takes a while to get smooth. This happens once.</small>}
            {preparing && <progress aria-label={progress?.label ?? "Preparing"} max={100} value={pct ?? undefined} />}
          </div>
        </GlowCard>
        {heroArt && <img className="home-banner-art" src={heroArt} alt="" />}
        <QuickSettings mode={view.mode} options={o} presets={view.presets} report={report} locked={running || preparing} flush={flush} onChange={onOptions} onPresetApplied={onPresetApplied} onMore={onSettings} onCustom={onCustom} />
        <div className="home-launch-card">
          <LaunchCard
            mode={running ? "running" : preparing ? "busy" : hasBuild ? "launch" : "add"}
            percent={pct}
            label={label.toUpperCase()}
            disabled={(hasBuild && !view.engineBundled) || running || preparing}
            onClick={hasBuild ? onLaunch : onLibrary}
          />
        </div>
      </motion.div>

      {!running && !preparing && view.presets.movedTo && <MovedSettings name={view.presets.movedTo} flush={flush} onDone={onPresetApplied} options={o} />}
      {!running && !preparing && <BeforePlay warnings={view.warnings} dismissed={view.config.dismissed} vendor={report?.specs.gpu?.vendor} />}
      <CommonIssues view={view} gpu={report?.specs.gpu} onGo={onGo} onAll={onFixes} />
      <motion.div className="home-strip" {...rise(0.2)}>
        <Stat icon={<Gamepad2 size={16} />} value={hasBuild ? "Added" : "Not added"} label="Your build" sub={hasBuild ? "Change it in the Library" : "Add it in the Library"} tone={hasBuild ? "good" : "warn"} onClick={onLibrary} />
        <Stat icon={<Gauge size={16} />} value={preset} label="Preset · Starts with" sub={modeLabel(view.mode)} onClick={onSettings} />
        <Stat icon={<ListChecks size={16} />} value={tips ? `${tips} ${tips === 1 ? "tip" : "tips"}` : "Check"} label="Check this PC" sub={tips ? "See what could run better" : "Memory, storage and more"} tone={tips ? "warn" : undefined} onClick={onPrerequisites} />
      </motion.div>
    </div>
  );
}

const CACHE_TIP: Record<string, [string, string]> = {
  NVIDIA: ["Set Shader Cache Size to 10 GB or Unlimited", "NVIDIA Control Panel > Manage 3D settings. The default is too small, so loads run long and the game stutters."],
  AMD: ["Keep Shader Cache on", "Check it in AMD Software. Without it, loads run long and the game stutters."],
};

function BeforePlay({ warnings, dismissed, vendor }: { warnings: Warning[]; dismissed: string[]; vendor?: string }) {
  const [page, setPage] = useState<PcCheck | null>(null);
  const [heap, setHeap] = useState<Heap | null>(null);
  const [applied, setApplied] = useState(false);
  const [cacheApplied, setCacheApplied] = useState(false);
  const [hidden, setHidden] = useState(dismissed);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState({ id: "", text: "" });
  useEffect(() => {
    api.pagefile().then(setPage).catch(() => {});
    api.shaderHeap().then(setHeap).catch(() => {});
  }, []);

  const act = async (id: string, run: () => Promise<void>) => {
    setBusy(id);
    setError({ id: "", text: "" });
    try { await run(); } catch (e) { setError({ id, text: String(e) }); } finally { setBusy(""); }
  };
  const done = (id: string) => {
    setHidden([...hidden, id]);
    void api.dismiss(id).catch(() => {});
  };
  const nvidia = vendor === "NVIDIA" && heap;
  const cache = vendor && !(nvidia && heap.cache) && !hidden.includes("shader-cache") ? CACHE_TIP[vendor] : undefined;
  const rows = [
    ...warnings.map(w => <Note key={w.id} title={w.title} text={w.text} tip={w.text} />),
    page && !page.ok && <Note key="page" title="Page file needs a look" text={error.id === "page" ? error.text : page.detail} tip={page.detail}>
      <button className="secondary-button" disabled={!!busy} onClick={() => void act("page", () => api.fix("pagefile"))}>
        {busy === "page" ? <Loader2 size={14} className="animate-spin" /> : <Wrench size={14} />} Open settings
      </button>
    </Note>,
    cache && <Note key="cache" title={cache[0]} text={cache[1]}>
      <button className="secondary-button" title="Don't show this again" onClick={() => done("shader-cache")}><Check size={14} /> Done</button>
    </Note>,
    nvidia && heap.cache && !heap.cacheOk && <Note key="nv-cache" title={`Shader cache too small — ${heap.cache}`} text={error.id === "nv-cache" ? error.text : `Unlimited lets the NVIDIA driver keep its shaders between starts.${heap.set ? "" : " This also gives shaders more room."} Windows will ask for permission.`}>
      <button className="secondary-button" disabled={!!busy} onClick={() => void act("nv-cache", async () => { const next = await api.raiseShaderCache(); if (!heap.set && next.set) setApplied(true); setCacheApplied(true); setHeap(next); })}>
        {busy === "nv-cache" ? <Loader2 size={14} className="animate-spin" /> : <Cpu size={14} />} Set to Unlimited
      </button>
    </Note>,
    nvidia && heap.cacheOk && cacheApplied && <Note key="nv-cache-set" ok title={`Shader cache: ${heap.cache}`} text="Applies the next time the game starts." />,
    nvidia && !heap.set && <Note key="heap" title="Give shaders more room" text={error.id === "heap" ? error.text : "More room for shaders helps avoid crashes on NVIDIA cards. Windows will ask for permission."}>
      <button className="secondary-button" disabled={!!busy} onClick={() => void act("heap", async () => { setHeap(await api.raiseShaderHeap()); setApplied(true); })}>
        {busy === "heap" ? <Loader2 size={14} className="animate-spin" /> : <Cpu size={14} />} Allow
      </button>
    </Note>,
    nvidia && heap.set && applied && <Note key="heap-set" ok title={heap.mb ? `Room for shaders: ${heap.mb} MB` : "Room for shaders set"} text="Applies the next time the game starts." />,
  ].filter(Boolean);
  if (!rows.length) return null;
  return (
    <section className="check-list before-play" aria-label="Before you play">
      <span className="kicker">BEFORE YOU PLAY</span>
      {rows}
    </section>
  );
}

function MovedSettings({ name, options, flush, onDone }: { name: string; options: Options; flush: () => Promise<void>; onDone: (o: Options) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const act = async (run: () => Promise<Options>) => {
    setBusy(true);
    setError("");
    try {
      await flush();
      onDone(await run());
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };
  return (
    <section className="check-list before-play" role="status">
      <Note ok title={`Your settings moved to ${name}`} text={error || "This version of Leila suggests it for your PC. Undo brings back what you had."}>
        <button className="secondary-button" disabled={busy} onClick={() => void act(api.presetsUndo)}>Undo</button>
        <button className="secondary-button" disabled={busy} onClick={() => void act(async () => { await api.presetsKeep(); return options; })}><Check size={14} /> Keep</button>
      </Note>
    </section>
  );
}

function Note({ title, text, tip, ok, children }: { title: string; text: string; tip?: string; ok?: boolean; children?: React.ReactNode }) {
  return (
    <div className="build-row">
      {ok ? <CheckCircle2 size={18} className="ok" /> : <CircleAlert size={18} className="warn" />}
      <div>
        <strong>{title}</strong>
        <small title={tip}>{text}</small>
      </div>
      {children}
    </div>
  );
}

function Stat({ icon, value, label, sub, tone, onClick }: { icon: React.ReactNode; value: string; label: string; sub: string; tone?: string; onClick: () => void }) {
  return (
    <button className={`home-stat ${tone ? `tone-${tone}` : ""}`} onClick={onClick}>
      <span className="home-stat-icon">{icon}</span>
      <div>
        <strong>{value}</strong>
        <span>{label}</span>
        <small>{sub}</small>
      </div>
      <ArrowUpRight size={14} className="home-stat-go" />
    </button>
  );
}
