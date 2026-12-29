import { useEffect, useState } from "react";
import { api, EnhancementPanel, Report, View } from "../lib/api";
import { frameCard, timedBy } from "../lib/frames";
import type { Target } from "../lib/issues";

export function OnNow({ view, report, flush, onGo }: { view: View; report: Report | null; flush: () => Promise<void>; onGo: (target: Target) => void }) {
  const [panel, setPanel] = useState<EnhancementPanel>();
  const [game, setGame] = useState<Record<string, string | null>>({});
  useEffect(() => {
    let live = true;
    flush().then(() => Promise.all([api.enhancementPanel(), api.gameOptions()])).then(([p, g]) => {
      if (live) { setPanel(p); setGame(Object.fromEntries(g)); }
    }, () => {});
    return () => { live = false; };
  }, [view, flush]);
  const { mode, config: { options: o } } = view;
  const has = (key: EnhancementPanel["enabled"][number]) => panel?.enabled.includes(key) && !panel.blocked[key];
  const vendor = report?.specs.gpu?.vendor;
  const timed = timedBy(o, frameCard(report, view.dittoReady));
  const latency = has("frameWarp") || (game.frame_warp === "native" && !timed) ? ["Reflex 2", "NVIDIA Reflex 2 (Frame Warp)"]
    : mode.kind === "xess" && mode.times ? ["Xe Low Latency", "Frame generation"]
    : vendor === "AMD" ? [game.antilag2 === "on" && !mode.times ? "Anti-Lag 2" : "Anti-Lag 2 off", "AMD Anti-Lag 2"]
    : vendor && vendor !== "NVIDIA" ? ["Reflex 2 off", "NVIDIA Reflex 2 (Frame Warp)"]
    : vendor === "NVIDIA" && o.reflex !== "off" ? [o.reflex === "boost" ? "Reflex Boost" : "Reflex", "NVIDIA Reflex"]
    : ["Reflex off", "NVIDIA Reflex"];
  const chips: { label: string; tab: string; row: string }[] = [
    { label: latency[0], tab: latency[1] === "Frame generation" ? "upscale" : "performance", row: latency[1] },
    ...(has("rayReconstruction") ? [{ label: "Ray Reconstruction", tab: "enhancements", row: "DLSS Ray Reconstruction" }] : []),
    ...(has("rawReflections") ? [{ label: "Full-detail reflections", tab: "enhancements", row: "Full-detail reflections (max ray tracing)" }] : []),
    ...(has("rtQuality") ? [{ label: "Higher ray tracing", tab: "enhancements", row: "Higher ray tracing quality" }] : []),
    ...(has("rayRegen") ? [{ label: "Ray Regeneration", tab: "enhancements", row: "AMD FSR Ray Regeneration" }] : []),
    ...(has("smoothReflections") ? [{ label: "Smoother reflections", tab: "enhancements", row: "Smoother reflections" }] : []),
  ];
  if (panel && !["rayReconstruction", "rawReflections", "rtQuality", "rayRegen"].some((k) => has(k as never))) {
    chips.push({ label: "Ray tracing extras off", tab: "enhancements", row: vendor === "AMD" ? "AMD FSR Ray Regeneration" : "DLSS Ray Reconstruction" });
  }
  return (
    <div className="on-now" data-row="On now" tabIndex={-1} role="group" aria-label="On now">
      <span>On now</span>
      {chips.map((c) => <button key={c.label} title={`Show ${c.row}`} onClick={() => onGo({ to: "settings", tab: c.tab, row: c.row })}>{c.label}</button>)}
    </div>
  );
}
