import { important as t } from "../i18n/home";
import type { CardState, Options } from "./api";

export const CARD_WAY = "LEILA_CARD_WINDOW";
export const NEW_CARD_WAY = "LEILA_HEAP_DIRECT";

export const cardWay = (o: Options) => (o.fixes[CARD_WAY] ? "off" : o.fixes[NEW_CARD_WAY] ? "new" : "auto");

export const pickCardWay = (way: string, o: Options): Partial<Options> => ({ fixes: { ...o.fixes, [CARD_WAY]: way === "off", [NEW_CARD_WAY]: way === "new" } });

export function barText(card: CardState | null | undefined, vendor: string | undefined, o: Options, kept = false): readonly [string, string] | undefined {
  const bar = card?.bar;
  if (!bar) return undefined;
  const way = cardWay(o);
  if (bar === "on") return way === "off" ? t.bar["on-unused"] : way === "new" ? t.bar["on-new"] : t.bar.on;
  const text = bar === "off" && kept ? t.bar["off-kept"] : t.bar[bar];
  return [text[0], way !== "off" && vendor === "NVIDIA" ? text[1] : text[1].replace(t.own[0], t.own[1])];
}
