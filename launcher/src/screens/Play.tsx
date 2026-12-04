import { ArrowUpRight, Check, Cpu, Gauge, Gamepad2, ListChecks, Square } from "lucide-react";
import { motion } from "motion/react";
import { GlowCard } from "../components/GlowCard";
import logo from "../assets/logo.png";
import { LaunchCard } from "../components/LaunchCard";
import { QuickSettings } from "../components/QuickSettings";
import { Options, Progress, Report, Status, View } from "../lib/api";

const heroArt = Object.values(import.meta.glob<string>("../assets/local/hero.*", { eager: true, query: "?url", import: "default" }))[0];

const UPSCALER: Record<string, string> = { off: "Native", dlaa: "DLAA", quality: "DLSS Quality", balanced: "DLSS Balanced", performance: "DLSS Performance" };

const rise = (delay: number) => ({ initial: { opacity: 0, y: 20 }, animate: { opacity: 1, y: 0 }, transition: { duration: 0.6, delay, type: "spring" as const } });

export function Play({
  view,
  report,
  status,
  progress,
  onLibrary,
  onSettings,
  onPrerequisites,
  onLaunch,
  onBuildShaders,
  onStop,
  onOptions,
  onPreset,
}: {
  view: View;
  report: Report | null;
  status: Status;
  progress: Progress | null;
  onLibrary: () => void;
  onSettings: () => void;
  onPrerequisites: () => void;
  onLaunch: () => void;
  onBuildShaders: () => void;
  onStop: () => void;
  onOptions: (o: Options) => void;
  onPreset: (name: string) => void;
}) {
  const o = view.config.options;
  const hasBuild = Boolean(view.config.gameDir);
  const running = status.state === "running";
  const preparing = status.state === "preparing";
  const pct = progress && progress.total > 0 ? Math.min(100, (progress.current / progress.total) * 100) : null;
  const preset = o.preset === "custom" ? "Custom" : o.preset.charAt(0).toUpperCase() + o.preset.slice(1);

  const hint = !view.engineBundled
    ? "This copy of Leila was built without the engine."
    : running
      ? status.message
      : preparing
        ? progress?.detail || progress?.label || status.message
        : status.state === "error"
          ? status.message
          : !hasBuild
            ? "Add your build in the Library first."
            : !view.shadersReady
              ? "Build shaders first, or press Launch and they build before the game starts."
              : "Ready";

  const label = running ? "Running" : preparing ? (pct != null ? `${pct.toFixed(0)}%` : progress?.label ?? "Getting ready") : hasBuild ? "Launch" : "Add build";

  return (
    <div className="page home-page">

      <motion.div className="home-banner-wrap" {...rise(0.1)}>
        <div className="home-banner-glow" />
        <GlowCard className="home-banner" beam>
          <div className="home-banner-wrapper">
            <div className="home-brand-line">
              <img src={logo} alt="" />
              <span>
                Welcome to <b>Leila</b>
              </span>
            </div>
            <h1 className="home-banner-title">{running ? "Playing" : preparing ? progress?.label ?? "Getting ready" : hasBuild ? "Ready to play" : "Add your build"}</h1>
            {(running || preparing) && (
              <div className="home-banner-actions">
                <button className="home-stop" onClick={onStop}>
                  <Square size={12} fill="currentColor" /> {preparing ? "Cancel" : "Stop"}
                </button>
              </div>
            )}
            {!running && !preparing && hasBuild && view.engineBundled && (
              <div className="home-banner-actions">
                <button className={`home-stop home-build ${view.shadersReady ? "" : "needed"}`} onClick={onBuildShaders} disabled={view.shadersReady}>
                  {view.shadersReady ? <Check size={14} /> : <Cpu size={14} />} {view.shadersReady ? "Shaders ready" : "Build shaders"}
                </button>
              </div>
            )}
            <span className={`home-banner-hint ${status.state === "error" ? "error" : ""}`}>{hint}</span>
          </div>
        </GlowCard>
        {heroArt && <img className="home-banner-art" src={heroArt} alt="" />}
        <QuickSettings options={o} report={report} locked={running || preparing} onChange={onOptions} onPreset={onPreset} onMore={onSettings} />
        <div className="home-launch-card">
          <LaunchCard
            mode={running ? "running" : preparing ? "busy" : hasBuild ? "launch" : "add"}
            percent={pct}
            label={label.toUpperCase()}
            disabled={!view.engineBundled || running || preparing}
            onClick={hasBuild ? onLaunch : onLibrary}
          />
        </div>
      </motion.div>

      <motion.div className="home-strip" {...rise(0.2)}>
        <Stat icon={<Gamepad2 size={16} />} value={hasBuild ? "Added" : "Not added"} label="Your build" sub={hasBuild ? "Change it in the Library" : "Add it in the Library"} tone={hasBuild ? "good" : "warn"} onClick={onLibrary} />
        <Stat icon={<Gauge size={16} />} value={preset} label="Graphics" sub={`${o.console === "series-x" ? "Series X" : "Series S"} / ${UPSCALER[o.dlss] ?? o.dlss}`} onClick={onSettings} />
        <Stat icon={<ListChecks size={16} />} value="Check" label="Prerequisites" sub="Drivers, runtime, memory and space" onClick={onPrerequisites} />
      </motion.div>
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
