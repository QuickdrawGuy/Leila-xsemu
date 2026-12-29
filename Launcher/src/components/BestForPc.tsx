import { Undo2 } from "lucide-react";
import { useState } from "react";
import { best as t } from "../i18n/home";
import { api, Felt, Options, View, Wish } from "../lib/api";
import { planOn, useBest } from "../lib/best";
import { LOW_FPS, Target } from "../lib/issues";
import { usePresetActions, usePresets } from "./PresetPicker";
import { MineButton } from "./OwnSettings";
import { WishButtons } from "./WishButtons";

type Props = {
  view: View; locked: boolean; flush: () => Promise<void>;
  onApplied: (o: Options) => void; onRated: (view: View) => void; onGo: (target: Target) => void;
};

export function BestForPc({ view, locked, flush, onApplied, onRated, onGo }: Props) {
  const o = view.config.options;
  const plans = useBest(o, view);
  const { status } = usePresets(o, view.presets);
  const { error, working, ask, undo, mine, question } = usePresetActions(flush, o, onApplied, status);
  const [rating, setRating] = useState(false);
  const [failed, setFailed] = useState("");
  const [picked, setPicked] = useState<{ wish: Wish; reason: string }>();
  if (!plans.length) return null;
  const on = planOn(plans);
  const busy = working || rating;
  const rate = async (felt: Felt) => {
    setFailed("");
    setRating(true);
    try {
      await flush();
      const next = await api.runRated(felt);
      onRated(next.view);
      if (next.atTheEnd) onGo(LOW_FPS);
    } catch (e) {
      setFailed(String(e));
    } finally {
      setRating(false);
    }
  };
  const back = status?.canUndo && <button className="text-button" disabled={locked} aria-disabled={busy} onClick={undo}><Undo2 size={13} aria-hidden="true" />{t.undo}</button>;
  const changed = !locked && view.runChange;
  const wrong = error || failed;
  return (
    <div className="best-pc">
      <div className="best-line">
        <strong>{t.title}</strong>
        {!changed && back}
        <MineButton status={status} disabled={locked || busy} onPick={mine} />
        {question}
      </div>
      <WishButtons label={t.title} on={on?.wish ?? null} disabled={locked || busy} reasons={plans} onPick={(wish) => {
        const plan = plans.find((p) => p.wish === wish);
        const name = t.wishes.find((w) => w.id === wish)?.label ?? "";
        ask(name, () => api.bestApply(wish, o), () => setPicked(plan && { wish, reason: plan.reason }));
      }} />
      <small role={wrong ? "alert" : "status"} className={wrong ? "best-error" : undefined}>{wrong || (picked && picked.wish === on?.wish ? picked.reason : on?.reason) || t.own}</small>
      {changed && <div className="best-ran" role="status"><span><b>{t.ran.changed}:</b> {changed}</span>{back}</div>}
      {view.askRun && on && !locked && (
        <div className="best-ran" role="group" aria-label={t.ran.ask}>
          <span><b>{t.ran.ask}</b></span>
          {(["slow", "good", "nicer"] as const).map((felt) => <button key={felt} className="text-button" disabled={busy} onClick={() => void rate(felt)}>{t.ran[felt]}</button>)}
        </div>
      )}
    </div>
  );
}
