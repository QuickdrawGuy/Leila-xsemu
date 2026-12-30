import { ArrowRight, FileWarning, Keyboard, KeyRound, PowerOff, RotateCcw, Save, ShieldCheck, SlidersHorizontal } from "lucide-react";
import { useEffect, useRef } from "react";
import type { ShopChoice } from "../lib/api";
import { Ask, Block, Side, warning } from "../lib/workshop";
import { Dialog } from "./Dialog";
import { moment, Said } from "./WorkshopText";

const ICONS: Record<Block["icon"], typeof Save> = { off: PowerOff, file: FileWarning, key: KeyRound, save: Save, settings: SlidersHorizontal, controls: Keyboard };
const MOST = 4;

function Half({ side, next }: { side: Side; next?: boolean }) {
  return (
    <div className={`shop-half ${next ? "next" : ""}`}>
      <strong><Said {...side.label} /></strong>
      {side.date ? <small translate="no">{moment(side.date)}</small> : null}
      <span><Said {...side.fate} /></span>
    </div>
  );
}

export function AskView({ ask, onAnswer }: { ask: Ask; onAnswer: (choice: ShopChoice | null) => void }) {
  const { title, blocks, ways, calm } = warning(ask);
  const safe = useRef<HTMLButtonElement>(null);
  useEffect(() => safe.current?.focus(), []);
  const picks = ways.length > 1;
  return (
    <Dialog title={title} dismissOnBackdrop={false} onClose={() => onAnswer(null)}>
      <div className="shop-ask">
        {blocks.map((block, i) => {
          const Icon = ICONS[block.icon];
          return (
            <section key={i} className="shop-clash">
              <Icon size={19} aria-hidden="true" />
              <div>
                <p><Said {...block.line} /></p>
                {block.files && (
                  <ul>
                    {block.files.slice(0, MOST).map((file) => <li key={file} translate="no">{file}</li>)}
                    {block.files.length > MOST && <li>and {block.files.length - MOST} more</li>}
                  </ul>
                )}
                {block.now && block.next && (
                  <div className="shop-halves">
                    <Half side={block.now} />
                    <ArrowRight size={18} aria-hidden="true" />
                    <Half side={block.next} next />
                  </div>
                )}
                {block.note && <small><Said {...block.note} /></small>}
              </div>
            </section>
          );
        })}
        {picks && (
          <div className="wishes shop-ways">
            {ways.map((way) => {
              const Icon = way.choice === "back" ? RotateCcw : Save;
              return (
                <button key={way.choice} onClick={() => onAnswer(way.choice)}>
                  <Icon size={18} aria-hidden="true" />
                  <span><strong><Said {...way.label} /></strong><small>{way.hint}</small></span>
                </button>
              );
            })}
          </div>
        )}
        <footer>
          {calm && <p className="shop-calm"><ShieldCheck size={16} aria-hidden="true" /> {calm}</p>}
          <button ref={safe} className="secondary-button" onClick={() => onAnswer(null)}>{ways.length ? "Cancel" : "OK"}</button>
          {!picks && ways.map((way) => (
            <button key={way.choice} className="primary-button" onClick={() => onAnswer(way.choice)}><span><Said {...way.label} /></span></button>
          ))}
        </footer>
      </div>
    </Dialog>
  );
}
