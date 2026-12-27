import { Check, Gauge, Image, Scale } from "lucide-react";
import { best as t } from "../i18n/home";
import type { BestPlan, Wish } from "../lib/api";

const ICONS = { smoother: Gauge, balanced: Scale, "best-picture": Image };

export function WishButtons({ label, on, disabled, reasons, onPick }: { label: string; reasons?: BestPlan[]; on?: Wish | null; disabled: boolean; onPick: (wish: Wish) => void }) {
  return (
    <div className="wishes" role="group" aria-label={label}>
      {t.wishes.map(({ id, label: name, line }) => {
        const Icon = on === id ? Check : ICONS[id];
        return (
          <button key={id} aria-pressed={on === undefined ? undefined : on === id} title={reasons?.find((p) => p.wish === id)?.reason} disabled={disabled} onClick={() => on !== id && onPick(id)}>
            <Icon size={18} aria-hidden="true" />
            <span>
              <strong>{name}{id === "balanced" && <i>{t.recommended}</i>}</strong>
              <small>{line}</small>
            </span>
          </button>
        );
      })}
    </div>
  );
}
