import { useState } from "react";
import { Check } from "lucide-react";
import type { Options, Report } from "../lib/api";
import { COUNTS, FrameCard, KINDS, makers, shownCount, Way, whyNotCount, whyNotKind } from "../lib/frames";
import { Choice, Note, Row, Toggle } from "./SettingRow";

export const countCost = (kind: string) =>
  kind === "mvfg" ? "Each added frame costs some speed, and more of them look rougher. 5x and 6x are experimental."
    : kind === "dlss" ? "If your card cannot make that many, fewer are added. More than 2x on RTX 30 and 40 cards uses a community mod Leila sets up for you, and it is experimental." : "";

export function FrameRows({ o, r, card, report, set }: { o: Options; r: Options; card: FrameCard; report: Report | null; set: (patch: Partial<Options>) => void }) {
  const [kindWay, setKindWay] = useState<Way>();
  const [countWay, setCountWay] = useState<Way>();
  const apply = (patch: Partial<Options>) => {
    setKindWay(undefined);
    setCountWay(undefined);
    set(patch);
  };
  const note = (way?: Way): Note | null => (way ? { text: way.text, label: way.label, act: way.patch && (() => apply(way.patch!)) } : null);
  const now = whyNotKind(o.frameGen, o, card);
  const offNow = o.frameGen === "off" ? whyNotCount("off", 2, o, card) : undefined;
  const about = [
    "Adds in-between frames for smoother motion while controls react at the normal speed. A new setup starts with it on, except on cards with 4 or 6 GB, with little memory or with shared graphics memory. 6 GB Cards and 4 GB Cards turn it off, and other presets keep your choice.",
    o.frameGen === "dlss" && card.rtx > 0 && card.rtx < 40 && "DLSS on this card uses a community mod Leila sets up for you, and it is experimental.",
    o.frameGen === "xess" && "XeSS looks best when the game already runs smoothly.",
    o.frameGen === "xess" && report?.specs.hybrid && "On laptops with two graphics chips XeSS may not work well. Use FSR if the picture stutters.",
    o.frameGen === "xess" && report?.specs.gpu?.vendor === "NVIDIA" && "While XeSS adds frames, Intel's own delay reduction runs instead of NVIDIA Reflex.",
    "MVFG is Leila's own way. It works on every card and makes up to 6x, but moving things can look rougher.",
    o.frameGen === "ditto" && "DittoSR uses the files you added yourself.",
  ].filter(Boolean).join(" ");
  const unlocked = o.frameGen === "dlss" && !now && (card.rtx === 30 || (card.rtx === 40 && shownCount(o, card) > 2));
  const costs = countCost(o.frameGen) && ` ${countCost(o.frameGen)}`;
  return (
    <>
      <Row title="Frame generation" hint={about} rec={KINDS.find((k) => k.value === r.frameGen)?.label} note={note(kindWay ?? now)}>
        <Choice value={o.frameGen} onBarred={(v) => setKindWay(whyNotKind(v, o, card))}
          onChange={(v) => { if (v !== o.frameGen) apply({ frameGen: v, frameGenX: 2 }); }}
          options={KINDS.map((k) => ({ ...k, barred: Boolean(whyNotKind(k.value, o, card)) }))} />
      </Row>
      <Row title="Added frames" hint={`How many frames you see for each real one. 2x adds one, 6x adds five.${costs}`} rec={r.frameGen === "dlss" && r.frameGenX > 2 ? `${r.frameGenX}x` : "2x"} note={note(countWay ?? offNow)}>
        <Choice value={o.frameGen === "off" ? 0 : shownCount(o, card)} onBarred={(n) => setCountWay(whyNotCount(o.frameGen, n, o, card))} onChange={(n) => apply({ frameGenX: n })}
          options={COUNTS.map((n) => ({ value: n, label: `${n}x`, barred: Boolean(whyNotCount(o.frameGen, n, o, card)) }))} />
      </Row>
      <Toggle title="FSR 4x (experimental)" hint="Lets AMD FSR add three frames instead of one, on every card. Then pick 4x under Added frames. Moving edges can flicker." rec={r.fsrMulti} checked={o.fsrMulti}
        onChange={(on) => apply({ fsrMulti: on, ...(!on && o.frameGen === "fsr" && o.frameGenX > 2 ? { frameGenX: 2 } : {}) })} />
      <Toggle title="Even spacing of added frames" hint="At 4x to 6x the added frames are spread evenly between the game's own, which can look smoother. Experimental." rec={r.evenSteps} checked={o.evenSteps} blocked={!o.evenSteps && (o.frameGen === "off" || shownCount(o, card) < 4) && "Only for 4x to 6x. Pick one of them under Added frames first."} onChange={(evenSteps) => apply({ evenSteps })} />
      <Row title="MFG Unlocker" hint="A community mod for DLSS frames on RTX 30 cards and for more than 2x on RTX 40 cards. Leila sets it up by itself as soon as your choice needs it. Experimental."
        blocked={card.known && card.rtx !== 30 && card.rtx !== 40 && (card.rtx >= 50 ? "Your card makes these frames without it." : "Only for RTX 30 and RTX 40 cards. MVFG makes 2x to 6x on your card.")}>
        <strong>{unlocked ? "In use" : "Not in use"}</strong>
      </Row>
    </>
  );
}

export function MakerTable({ card }: { card: FrameCard }) {
  const mark = (yes: boolean) => (yes ? <Check size={14} aria-label="Yes" /> : <span aria-label="No">–</span>);
  return (
    <div className="maker-table">
      <table>
        <caption>What your graphics card can use{card.known ? "" : ". Leila is still reading it"}</caption>
        <thead><tr><th scope="col">Maker</th><th scope="col">Upscaling</th>{COUNTS.map((n) => <th scope="col" key={n}>{n}x</th>)}</tr></thead>
        <tbody>
          {makers(card).map((m) => (
            <tr key={m.kind} className={m.works ? undefined : "maker-out"}>
              <th scope="row">{m.name}{m.works && card.known && <span className="option-tag">{m.counts[0] ? "Works on your card" : "Upscaling works on your card"}</span>}<small>{m.note}</small></th>
              <td>{mark(m.upscales)}</td>
              {m.counts.map((yes, i) => <td key={COUNTS[i]}>{mark(yes)}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
