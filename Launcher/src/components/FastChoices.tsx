import { useEffect, useState } from "react";
import { important as t } from "../i18n/home";
import { api, Options, Report, View } from "../lib/api";
import { COUNTS, frameCard, KINDS, pickCount, pickKind, shownCount, whyNotCount, whyNotKind } from "../lib/frames";
import type { Target } from "../lib/issues";
import { useRecommended } from "../lib/options";
import { isOn, pickUpscaler, shownUpscaler, UPSCALERS, whyNotDlss5, whyNotUpscaler } from "../lib/upscale";
import { countCost } from "./FrameRows";
import { insteadOf } from "./LaunchMode";
import { Line } from "./QuickSettings";

const DLSS5 = "dlss_nr";

export function FastChoices({ view, report, locked, flush, onGo, onChange }: {
  view: View; report: Report | null; locked: boolean; flush: () => Promise<void>; onGo: (target: Target) => void; onChange: (o: Options) => void;
}) {
  const [five, setFive] = useState(false);
  const [found, setFound] = useState(view.dlss5Found);
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    flush().catch(() => {}).then(() => api.gameOptions()).then((list) => { if (live) setFive(isOn(Object.fromEntries(list)[DLSS5])); }, () => {});
    return () => { live = false; };
  }, [view, flush]);
  useEffect(() => {
    const look = () => void api.state().then((v) => setFound(v.dlss5Found), () => {});
    setFound(view.dlss5Found);
    window.addEventListener("focus", look);
    return () => window.removeEventListener("focus", look);
  }, [view.dlss5Found]);

  const o = view.config.options;
  const rec = useRecommended(o);
  const rtx = (report?.rtx ?? 0) >= 2;
  const up = shownUpscaler(o, rtx);
  const now = { ...o, upscaler: up };
  const card = frameCard(report, view.dittoReady);
  const set = (patch: Partial<Options>) => onChange({ ...o, ...patch });
  const why = report ? whyNotDlss5(up, rtx, found) : false;
  const pickFive = (on: boolean) => {
    setFive(on);
    setError("");
    api.setGameOption(DLSS5, on ? "on" : "default").catch((e) => { setFive(!on); setError(String(e)); });
  };

  return (
    <div className="important-choices">
      <Line label={t.upscaler[0]} hint={t.upscaler[1]} value={up} rec={rec.upscaler} disabled={locked} onWay={set}
        onPick={(v) => set(pickUpscaler(v, o, (report?.rtx ?? 0) >= 4))}
        picks={UPSCALERS(rtx).map(({ value, label }) => ({ value, label, why: whyNotUpscaler(value, rtx) }))} />
      <Line label={t.dlss5[0]} hint={error || why || t.dlss5[1]} value={five} disabled={locked}
        onPick={(v) => v !== five && pickFive(v)}
        after={(why || error) && <button type="button" className="text-button" onClick={() => onGo({ to: "settings", tab: "upscale", row: t.dlss5[0] })}>{t.setting}</button>}
        picks={[{ value: false, label: t.off }, { value: true, label: t.on, why: why && !five ? { text: why } : undefined }]} />
      <Line label={t.frames[0]} hint={insteadOf(view.mode) ?? t.frames[1]} value={o.frameGen} rec={rec.frameGen} disabled={locked} onWay={set}
        onPick={(v) => v !== o.frameGen && set(pickKind(v, now, card))}
        picks={KINDS.map((k) => ({ ...k, why: whyNotKind(k.value, now, card) }))} />
      <Line label={t.count[0]} hint={countCost(o.frameGen) || (o.frameGen === "fsr" && shownCount(now, card) > 2 ? t.fsr4 : t.count[1])} value={o.frameGen === "off" || up === "off" ? 0 : shownCount(now, card)} disabled={locked} onWay={set}
        onPick={(n) => set(pickCount(o.frameGen, n))}
        picks={COUNTS.map((n) => ({ value: n, label: `${n}x`, why: whyNotCount(o.frameGen, n, now, card) }))} />
    </div>
  );
}
