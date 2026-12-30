import { useEffect, useState } from "react";
import { RefreshCw } from "lucide-react";
import { HeavyNote } from "../components/CardFit";
import { enhancements as t } from "../i18n/en";
import { api, EnhancementChange, EnhancementPanel, EnhancementPreset, Feature, View } from "../lib/api";

const picture: Feature[] = ["rtQuality", "rayReconstruction", "rawReflections", "rayRegen", "smoothReflections", "foveation"];
const tags: Partial<Record<Feature, string>> = {
  rtQuality: t.nvidia, rayReconstruction: t.nvidia, rawReflections: t.nvidia, rayRegen: t.amd, foveation: t.wide,
};

export function Enhancements({ view, flush, onChange }: {
  view: View;
  flush: () => Promise<void>;
  onChange: (action: EnhancementChange) => void;
}) {
  const [panel, setPanel] = useState<EnhancementPanel>();
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [checking, setChecking] = useState(true);

  useEffect(() => {
    let active = true;
    setChecking(true);
    setError("");
    flush().then(api.enhancementPanel).then(
      result => { if (active) setPanel(result); },
      e => { if (active) setError(String(e)); },
    ).finally(() => { if (active) setChecking(false); });
    return () => { active = false; };
  }, [view, refresh, flush]);

  const row = (key: Feature) => {
    const [title, hint] = t.features[key];
    const reason = panel?.blocked[key];
    const recommended = panel?.presets.default ? panel.presets.default.includes(key) : undefined;
    const checked = !!panel?.enabled.includes(key);
    const description = "enhancement-" + key;
    return (
      <div key={key} className={`setting-row ${reason ? "row-blocked" : ""}`} data-row={title} tabIndex={-1}>
        <div id={description}>
          <div className="enhancement-name">
            <strong>{title}</strong>
            {tags[key] && <span>{tags[key]}</span>}
            {recommended !== undefined && <span className="option-tag">{t.recommended}: {recommended ? "On" : "Off"}</span>}
          </div>
          <p>{hint}</p>
          {reason && <p className="enhancement-reason">{t.reasons[reason]}</p>}
          <HeavyNote title={title} />
        </div>
        <button className="toggle" role="switch" aria-label={title} aria-describedby={description}
          aria-checked={checked} disabled={(!!reason && !checked) || checking || !!error}
          onClick={() => onChange({ toggle: [key, !checked] })}><span /></button>
      </div>
    );
  };

  return (
    <div className="enhancements">
      <section className="settings-card glass-card">
        <div className="enhancement-header">
          <h2>{t.title}</h2>
          <button className="secondary-button" disabled={checking} onClick={() => setRefresh(n => n + 1)}>
            <RefreshCw size={13} /> {t.recheck}
          </button>
        </div>
        <p className="card-description">{t.intro}</p>
        {error && <p className="inline-notice error" role="alert">{error}</p>}
        {!panel && checking && <p role="status">{t.checking}</p>}
        {panel && <>
          <div className="segment-control" aria-label={t.title} role="group">
            {(Object.keys(t.presets) as EnhancementPreset[]).map(p => {
              const features = panel.presets[p];
              const reason = p === "nvidia" ? panel.blocked.rtQuality : p === "amd" ? panel.blocked.rayRegen : undefined;
              return <button key={p} aria-pressed={p === panel.current} disabled={!features || checking || !!error}
                title={reason ? t.reasons[reason] : features?.map(key => t.features[key]?.[0]).filter(Boolean).join(", ")}
                onClick={() => onChange({ preset: p })}>{t.presets[p]}</button>;
            })}
          </div>
          <p role="status" className="enhancement-match">{t.current} · {(panel.current && t.presets[panel.current]) || t.custom}</p>
        </>}
      </section>
      {panel && <>
        <section className="settings-card glass-card">
          <h3>{t.picture}</h3>
          {picture.map(row)}
        </section>
      </>}
    </div>
  );
}
