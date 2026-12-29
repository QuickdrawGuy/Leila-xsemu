import { Heart, Plus, Trash2, TriangleAlert } from "lucide-react";
import type { ShopItem } from "../lib/api";
import { brings, kindOf, ShopStore, Work } from "../lib/workshop";
import { GlowCard } from "./GlowCard";
import { Action } from "./WorkshopAction";
import { Picture } from "./WorkshopPicture";

export function Like({ item, shop, nameId }: { item: ShopItem; shop: ShopStore; nameId: string }) {
  return (
    <button className="shop-like" aria-pressed={item.liked} aria-label="Like" title={item.liked ? "Liked. Click to take it off your list" : "Like it to find it again under Liked"}
      aria-describedby={nameId} onClick={() => void shop.like(item.id, !item.liked)}>
      <Heart size={16} fill={item.liked ? "currentColor" : "none"} />
    </button>
  );
}

export function Brings({ adds, turns }: { adds: string[]; turns: string[] }) {
  return (
    <>
      {adds.length > 0 && <p className="shop-brings"><Plus size={13} aria-hidden="true" /> <span>Also adds: <b translate="no">{adds.join(", ")}</b></span></p>}
      {turns.length > 0 && <p className="shop-brings"><Plus size={13} aria-hidden="true" /> <span>Also turns on: <b translate="no">{turns.join(", ")}</b></span></p>}
    </>
  );
}

export function Card({ item, items, work, locked, shop, onOpen }: { item: ShopItem; items: ShopItem[]; work?: Work; locked: boolean; shop: ShopStore; onOpen: () => void }) {
  const nameId = `shop-${item.id}`;
  const off = item.installed && !item.installed.on;
  return (
    <GlowCard className={`shop-card ${item.installed ? "is-mine" : ""} ${off ? "is-off" : ""}`}>
      <Picture item={item} />
      <span className="shop-kind">{kindOf(item.kind).one}</span>
      <Like item={item} shop={shop} nameId={nameId} />
      <div className="shop-info">
        <h3>
          <button className="shop-open" id={nameId} translate="no" title={item.name} onClick={onOpen}>{item.name}</button>
        </h3>
        {item.by && <small className="shop-by" translate="no">{item.by}</small>}
        <p translate="no">{item.text}</p>
        {(item.source !== "workshop" || item.gone || !item.gameOk) && (
          <div className="shop-tags">
            {item.source === "try" && <span className="option-tag">Only on this PC</span>}
            {item.source === "mine" && <span className="option-tag">Added by you</span>}
            {item.gone && item.source === "workshop" && <span className="option-tag">No longer in the Workshop</span>}
            {!item.gameOk && <span className="option-tag shop-warn"><TriangleAlert size={11} /> Other game version</span>}
          </div>
        )}
        {item.failed && <p className="shop-brings"><TriangleAlert size={13} aria-hidden="true" /> <span>{item.failed}</span></p>}
        <Brings {...brings(item, items)} />
        <div className="shop-foot">
          <Action item={item} work={work} locked={locked} shop={shop} nameId={nameId} />
          {item.installed && work?.doing !== "add" && (
            <button className="icon-button shop-delete" aria-label="Delete" title="Delete" aria-describedby={nameId} disabled={locked || Boolean(work)} onClick={() => void shop.remove(item.id)}>
              <Trash2 size={15} />
            </button>
          )}
        </div>
      </div>
    </GlowCard>
  );
}
