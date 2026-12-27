import { useRef, useState } from "react";
import { best as t } from "../i18n/home";
import type { Wish } from "../lib/api";
import { Dialog } from "./Dialog";
import { WishButtons } from "./WishButtons";

export function FirstWish({ onAnswer }: { onAnswer: (wish: Wish | null) => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const sent = useRef(false);
  const answer = (wish: Wish | null) => {
    if (sent.current) return;
    sent.current = true;
    setBusy(true);
    void onAnswer(wish).finally(() => {
      sent.current = false;
      setBusy(false);
    });
  };
  return (
    <Dialog title={t.first.title} dismissOnBackdrop={false} onClose={() => answer(null)}>
      <div className="dialog-body first-wish">
        <WishButtons label={t.first.title} disabled={busy} onPick={answer} />
        <p className="muted">{t.first.later}</p>
      </div>
    </Dialog>
  );
}
