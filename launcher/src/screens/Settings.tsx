import { AnimatePresence, motion } from "motion/react";
import { Cpu, FolderOpen, Gauge, Info, MemoryStick, Monitor, Mountain, RefreshCw, Sparkles, SunMedium, Wand2, Wrench } from "lucide-react";
import { useState } from "react";
import logo from "../assets/logo.png";
import { Graphics, Options, Report, View } from "../lib/api";

const TABS = [
  { id: "pc", name: "Your PC", icon: Cpu },
  { id: "display", name: "Display", icon: Monitor },
  { id: "world", name: "World", icon: Mountain },
  { id: "light", name: "Light and shadows", icon: SunMedium },
  { id: "effects", name: "Effects", icon: Wand2 },
  { id: "engine", name: "Engine", icon: Wrench },
  { id: "about", name: "About Leila", icon: Info },
];

const PRESETS = [
  { id: "max", title: "Leila max performance", detail: "Everything at its lowest, DLSS Ultra Performance. The most frames. Experimental, may be buggy." },
  { id: "low", title: "Low", detail: "Shorter draw distance, fewer effects. For older CPUs." },
  { id: "medium", title: "Medium", detail: "The balance most PCs should start with." },
  { id: "high", title: "High", detail: "Full detail distance, sharper textures and shadows." },
];

function Card({ title, description, children }: { title: string; description?: string; children: React.ReactNode }) {
  return (
    <section className="settings-card glass-card">
      <h3>{title}</h3>
      {description && <p className="card-description">{description}</p>}
      {children}
    </section>
  );
}

function Row({ title, hint, children }: { title: string; hint?: string; children: React.ReactNode }) {
  return (
    <div className="setting-row">
      <div>
        <strong>{title}</strong>
        {hint && <p>{hint}</p>}
      </div>
      {children}
    </div>
  );
}

function Toggle({ title, hint, checked, onChange, disabled }: { title: string; hint?: string; checked: boolean; onChange: (v: boolean) => void; disabled?: boolean }) {
  return (
    <Row title={title} hint={hint}>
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
      <input type="range" min={min} max={max} step={step} value={value} onChange={(e) => onChange(Number(e.target.value))} />
      <span>{format ? format(value) : value}</span>
    </label>
  );
}

export function Settings({
  view,
  report,
  onChange,
  onPreset,
  onRecommended,
  onPreloadAgain,
  onOpen,
  onCredits,
}: {
  view: View;
  report: Report | null;
  onChange: (o: Options) => void;
  onPreset: (name: string) => void;
  onRecommended: () => void;
  onPreloadAgain: () => void;
  onOpen: (which: string) => void;
  onCredits: () => void;
}) {
  const [tab, setTab] = useState("pc");
  const o = view.config.options;
  const g = o.graphics;
  const gpu = report?.specs.gpu;
  const rtx = Boolean(gpu && gpu.vendor === "NVIDIA" && gpu.name.toUpperCase().includes("RTX"));
  const rtx40 = Boolean(gpu && /RTX\s*(40|50)\d\d/i.test(gpu.name));
  const rtx30 = Boolean(gpu && /RTX\s*30\d\d/i.test(gpu.name));
  const rtx50 = Boolean(gpu && /RTX\s*50\d\d/i.test(gpu.name));
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const setG = (patch: Partial<Graphics>) => onChange({ ...o, preset: "custom", graphics: { ...g, ...patch } });
  const e = report?.estimate;
  const pct = (v: number) => `${Math.round(v * 100)}%`;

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
        <section className="settings-content">
          <AnimatePresence mode="wait">
            <motion.div key={tab} initial={{ opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -5 }} transition={{ duration: 0.18 }}>

              {!view.settingsFound && tab !== "pc" && tab !== "about" && (
                <p className="inline-notice">Your settings are applied after the game's first start.</p>
              )}

              {tab === "pc" && (
                <>
                  <div className="spec-grid" style={{ marginBottom: 15 }}>
                    <Spec icon={<Cpu size={17} />} label="PROCESSOR" value={report ? `${report.specs.cpu}` : "Reading..."} sub={report ? `${report.specs.threads} threads` : ""} />
                    <Spec icon={<Monitor size={17} />} label="GRAPHICS" value={gpu ? gpu.name : report ? "Not found" : "Reading..."} sub={gpu ? `${Math.round(gpu.vramMb / 1024)} GB video memory` : ""} />
                    <Spec icon={<MemoryStick size={17} />} label="MEMORY" value={report ? `${Math.round(report.specs.ramMb / 1024)} GB` : "Reading..."} sub="System RAM" />
                    <Spec icon={<Gauge size={17} />} label="SYSTEM" value={report ? report.specs.os : "Reading..."} sub="Windows" />
                  </div>
                  {e && (
                    <>
                      <Card title="Performance" description={e.basis}>
                        <div className="perf">
                          <div className="perf-head">
                            <strong>{e.fps}</strong>
                            <span className={`perf-label s${e.score}`}>{e.label}</span>
                          </div>
                          <div className="perf-meter">
                            {e.measured && (
                              <>
                                <span className="perf-span" style={{ left: `${(Math.min(e.measured.low, 30) / 30) * 100}%`, width: `${((Math.min(e.measured.high, 30) - Math.min(e.measured.low, 30)) / 30) * 100}%` }} />
                                <span className="perf-mark" style={{ left: `${(Math.min(e.measured.median, 30) / 30) * 100}%` }} />
                              </>
                            )}
                            {[0, 10, 20, 30].map((n) => (
                              <i key={n} style={{ left: `${(n / 30) * 100}%` }}>
                                {n}
                              </i>
                            ))}
                          </div>
                          {e.measured ? (
                            <p className="perf-sub">
                              Last run: usually {e.measured.low.toFixed(0)} to {e.measured.high.toFixed(0)} fps.
                            </p>
                          ) : (
                            <p className="perf-sub">Play once to see your real frame rate here.</p>
                          )}
                        </div>
                        <button className="primary-button" onClick={onRecommended}>
                          <Sparkles size={15} /> Use suggested settings
                        </button>
                        <span className="perf-suggest">
                          {e.preset} graphics, {e.console === "series-x" ? "Series X" : "Series S"} profile, {e.dlss === "off" ? "game upscaling" : `DLSS ${e.dlss}`}
                        </span>
                      </Card>
                      <div className="settings-two">
                        <Card title="Notes">
                          <ul className="perf-notes">
                            {e.notes.map((n) => (
                              <li key={n}>{n}</li>
                            ))}
                          </ul>
                        </Card>
                        <Card title="Measured PCs">
                          <div className="perf-refs">
                            {e.references.map((r) => (
                              <div key={r.pc}>
                                <span>{r.pc}</span>
                                <b>{r.fps}</b>
                              </div>
                            ))}
                          </div>
                        </Card>
                      </div>
                    </>
                  )}
                </>
              )}

              {tab === "display" && (
                <>
                  <Card title="Graphics preset">
                    <div className="quality-grid">
                      {PRESETS.map((p) => (
                        <button key={p.id} aria-pressed={o.preset === p.id} onClick={() => onPreset(p.id)}>
                          <Gauge size={18} />
                          <strong>{p.title}</strong>
                          <small>{p.detail}</small>
                        </button>
                      ))}
                    </div>
                  </Card>
                  <Card title="Resolution and upscaling">
                    <Row title="Console profile" hint="Series S is faster. Series X is sharper.">
                      <Choice value={o.console} onChange={(v) => set({ console: v })} options={[{ value: "series-s", label: "Series S" }, { value: "series-x", label: "Series X" }]} />
                    </Row>
                    {o.console === "series-x" && (
                      <Row title="Output resolution">
                        <Choice
                          value={o.resolution}
                          onChange={(v) => set({ resolution: v })}
                          options={[
                            { value: "1080to1440", label: "1080p to 1440p" },
                            { value: "1440", label: "1440p" },
                            { value: "4k", label: "4K" },
                          ]}
                        />
                      </Row>
                    )}
                    <Row title="DLSS" hint={rtx ? "Quality is the best balance." : "Needs an NVIDIA RTX card. This card uses AMD FSR upscaling instead."}>
                      <Choice
                        value={rtx ? o.dlss : "off"}
                        disabled={!rtx}
                        onChange={(v) => set({ dlss: v, frameGen: v === "off" ? "off" : o.frameGen })}
                        options={[
                          { value: "off", label: "Off" },
                          { value: "dlaa", label: "DLAA" },
                          { value: "quality", label: "Quality" },
                          { value: "balanced", label: "Balanced" },
                          { value: "performance", label: "Performance" },
                          { value: "ultraperformance", label: "Ultra Performance (experimental, may be buggy)" },
                        ]}
                      />
                    </Row>
                    {(!rtx || o.dlss === "off") && (
                      <Row title="FSR sharpness" hint="Only used with DLSS off.">
                        <Range value={g.fsrSharpness} min={0} max={1} step={0.05} onChange={(v) => setG({ fsrSharpness: v })} format={(v) => v.toFixed(2)} />
                      </Row>
                    )}
                  </Card>
                  <Card title="Frames">
                    <Row
                      title="Frame generation"
                      hint={
                        !rtx
                          ? "AMD FSR frame generation, 2x."
                          : rtx30
                          ? "On an RTX 30, DLSS uses a community mod Leila sets up for you (experimental). FSR 3 needs DLSS on."
                          : "DLSS needs an RTX 30 or newer. FSR 3 needs DLSS on."
                      }
                    >
                      <Choice
                        value={o.frameGen}
                        disabled={rtx && o.dlss === "off"}
                        onChange={(v) => set({ frameGen: v })}
                        options={[
                          { value: "off", label: "Off" },
                          { value: "dlss", label: "DLSS", disabled: !rtx || !(rtx40 || rtx30) },
                          { value: "fsr", label: "FSR" },
                        ]}
                      />
                    </Row>
                    {o.frameGen === "dlss" && (
                      <Row title="Generated frames" hint="3x and 4x need an RTX 50.">
                        <Choice value={o.frameGenX} onChange={(v) => set({ frameGenX: v })} options={[{ value: 2, label: "2x" }, { value: 3, label: "3x", disabled: !rtx50 }, { value: 4, label: "4x", disabled: !rtx50 }]} />
                      </Row>
                    )}
                    <Row title="Frame pacing" hint="The game runs at 30 fps at most.">
                      <Choice value={o.fpsCap === 30 ? 30 : 0} onChange={(v) => set({ fpsCap: v })} options={[{ value: 30, label: "Steady 30" }, { value: 0, label: "Unlocked" }]} />
                    </Row>
                  </Card>
                  <Card title="Picture">
                    <Row title="Brightness">
                      <Range value={g.gamma} min={0} max={30} step={1} onChange={(v) => setG({ gamma: v })} />
                    </Row>
                  </Card>
                  <Card title="Window and controls">
                    <Toggle title="Fullscreen" hint="Borderless, over the whole screen." checked={o.fullscreen} onChange={(v) => set({ fullscreen: v })} />
                    <Toggle
                      title="Mouse and keyboard"
                      hint="Play without a controller. The mouse stays in the window. Change keys in the game with F1, Key bindings."
                      checked={o.mouseKeyboard}
                      onChange={(v) => set({ mouseKeyboard: v })}
                    />
                    <Toggle
                      title="English keyboard"
                      hint="Switches to the US English layout while the game is open, if Windows has it."
                      checked={o.englishKeyboard}
                      onChange={(v) => set({ englishKeyboard: v })}
                    />
                  </Card>
                </>
              )}

              {tab === "world" && (
                <Card title="World detail">
                  <Row title="Detail distance" hint="Biggest effect on performance.">
                    <Range value={g.detailDistance} min={0.3} max={1.2} step={0.05} onChange={(v) => setG({ detailDistance: v })} format={pct} />
                  </Row>
                  <Row title="Grass">
                    <Range value={g.grass} min={0} max={1} step={0.05} onChange={(v) => setG({ grass: v })} format={pct} />
                  </Row>
                  <Row title="Small object culling" hint="Higher hides more far away objects.">
                    <Range value={g.smallObjects} min={0.5} max={3} step={0.1} onChange={(v) => setG({ smallObjects: v })} format={(v) => v.toFixed(1)} />
                  </Row>
                  <Row title="Decorations">
                    <Choice value={g.decorations} onChange={(v) => setG({ decorations: v })} options={[{ value: 0, label: "Full" }, { value: 1, label: "Half" }, { value: 2, label: "Quarter" }, { value: 3, label: "Eighth" }]} />
                  </Row>
                  <Row title="Texture sharpness" hint="Sharper uses more video memory.">
                    <Choice
                      value={g.textureSharpness}
                      onChange={(v) => setG({ textureSharpness: v })}
                      options={[
                        { value: 0, label: "Normal" },
                        { value: -0.5, label: "Sharp" },
                        { value: -1, label: "Sharper" },
                        { value: -1.5, label: "Max" },
                      ]}
                    />
                  </Row>
                  <Toggle title="Tree tessellation" checked={g.treeTessellation} onChange={(v) => setG({ treeTessellation: v })} />
                  <Toggle title="Damage models" checked={g.damageModels} onChange={(v) => setG({ damageModels: v })} />
                </Card>
              )}

              {tab === "light" && (
                <>
                  <Card title="Fog and light">
                    <Row title="Fog and volumetrics">
                      <Choice value={g.fog} onChange={(v) => setG({ fog: v })} options={[{ value: "standard", label: "Standard" }, { value: "high", label: "High" }]} />
                    </Row>
                    <Toggle title="Water lighting" hint="Off is a little faster." checked={o.waterLight} onChange={(v) => set({ waterLight: v })} />
                    <Toggle
                      title="Ray-traced lighting"
                      hint="The game's own ray tracing: real light in rooms and shadows. Much slower and needs about 3 GB more memory; for fast PCs with 32 GB of RAM. The ambient light setting has no effect while it is on."
                      checked={o.rayTracing}
                      onChange={(v) => set({ rayTracing: v })}
                    />
                    <Row title="Ambient light">
                      <Range value={o.ambient} min={0.4} max={1.4} step={0.05} onChange={(v) => set({ ambient: v })} format={(v) => v.toFixed(2)} />
                    </Row>
                    <Row title="Ambient occlusion samples">
                      <Choice value={g.ambientOcclusion} onChange={(v) => setG({ ambientOcclusion: v })} options={[1, 2, 3, 4].map((n) => ({ value: n, label: String(n) }))} />
                    </Row>
                  </Card>
                  <Card title="Shadows">
                    <Toggle title="Long shadows" checked={g.longShadows} onChange={(v) => setG({ longShadows: v })} />
                    <Toggle title="Particle shadows" checked={g.particleShadows} onChange={(v) => setG({ particleShadows: v })} />
                    <Toggle title="Tinted shadows"  checked={g.tintedShadows} onChange={(v) => setG({ tintedShadows: v })} />
                  </Card>
                  <Card title="Reflections">
                    <Row title="Water reflections">
                      <Choice value={g.waterReflections} onChange={(v) => setG({ waterReflections: v })} options={[{ value: "lowest", label: "Lowest" }, { value: "low", label: "Low" }, { value: "medium", label: "Medium" }, { value: "high", label: "High" }]} />
                    </Row>
                    <Toggle title="Screen space reflections" checked={g.screenReflections} onChange={(v) => setG({ screenReflections: v })} />
                  </Card>
                </>
              )}

              {tab === "effects" && (
                <Card title="Post processing">
                  <Toggle title="Motion blur" checked={g.motionBlur} onChange={(v) => setG({ motionBlur: v })} />
                  {g.motionBlur && (
                    <Row title="Motion blur strength">
                      <Range value={g.motionBlurStrength} min={0.2} max={1.5} step={0.1} onChange={(v) => setG({ motionBlurStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  )}
                  <Toggle title="Sharpening" checked={g.sharpen} onChange={(v) => setG({ sharpen: v })} />
                  {g.sharpen && (
                    <Row title="Sharpening strength">
                      <Range value={g.sharpenStrength} min={0.1} max={2} step={0.1} onChange={(v) => setG({ sharpenStrength: v })} format={(v) => v.toFixed(1)} />
                    </Row>
                  )}
                </Card>
              )}

              {tab === "engine" && (
                <>
                  <Card title="Stability">
                    <Toggle title="Don't close on slow loads" hint="Recommended on slower PCs." checked={o.watchdogOff} onChange={(v) => set({ watchdogOff: v })} />
                  </Card>
                  <Card title="Starter pipelines">
                    <Toggle
                      title="Build pipelines ahead"
                      hint="Leila's list of the pipelines the game uses while loading and playing, built before your first session so it plays smoothly. Names and settings only; the shaders come from your own game files."
                      checked={o.starterPipelines === true}
                      onChange={(v) => set({ starterPipelines: v })}
                    />
                  </Card>
                  <Card title="Mod menu">
                    <Toggle title="Leila mod menu" hint="F4 in the game opens it. Off: nothing of it is in the game." checked={o.modMenu} onChange={(v) => set({ modMenu: v })} />
                  </Card>
                  <Card title="Shaders and files">
                    <button className="settings-link" onClick={onPreloadAgain}>
                      Rebuild shaders <RefreshCw size={15} />
                    </button>
                    <button className="settings-link" onClick={() => onOpen("install")}>
                      Open install folder <FolderOpen size={15} />
                    </button>
                    <button className="settings-link" onClick={() => onOpen("logs")}>
                      Open logs <FolderOpen size={15} />
                    </button>
                  </Card>
                  <Card title="Version">
                    <Row title="Engine">
                      <strong>{view.engineVersion ?? "none"}</strong>
                    </Row>
                  </Card>
                </>
              )}

              {tab === "about" && (
                <>
                  <div className="about-brand panel">
                    <img src={logo} alt="Leila" className="brand-icon" />
                    <h3>
                      Your build.
                      <br />
                      <span className="sunset">Your PC.</span>
                    </h3>
                    <p>Made by tshado.</p>
                    <span className="pill">LEILA 0.1</span>
                  </div>
                  <Card title="Credits">
                    <button className="settings-link" onClick={onCredits}>
                      See the credits <Info size={15} />
                    </button>
                  </Card>
                  <p className="muted about-fineprint">
                    Leila does not provide the game or any of its files. Rockstar Games and Take-Two Interactive are the registered owners of Grand Theft Auto and all related marks. Leila is not affiliated with, endorsed by or connected to them.
                  </p>
                </>
              )}
            </motion.div>
          </AnimatePresence>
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
