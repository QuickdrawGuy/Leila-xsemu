import { openUrl } from "@tauri-apps/plugin-opener";
import { ChevronLeft, ChevronRight, ExternalLink, Trash2 } from "lucide-react";
import { useState } from "react";
import type { ShopItem } from "../lib/api";
import { brings, kindOf, loadFrom, NEWEST, projectPage, ShopStore, sizeText, switchable, Work } from "../lib/workshop";
import { Dialog } from "./Dialog";
import { Action } from "./WorkshopAction";
import { Brings, Like } from "./WorkshopCard";
import { Picture } from "./WorkshopPicture";
import { day } from "./WorkshopText";

function Part({ title, children }: { title: string; children: string }) {
  return (
    <section className="shop-part">
      <h4>{title}</h4>
      <p translate="no">{children}</p>
    </section>
  );
}

export function ItemView({ item, items, work, locked, shop, onClose }: { item: ShopItem; items: ShopItem[]; work?: Work; locked: boolean; shop: ShopStore; onClose: () => void }) {
  const [at, setAt] = useState(0);
  const nameId = "shop-view-name";
  const many = item.pictures;
  const shown = Math.min(at, Math.max(0, many - 1));
  const turn = (by: number) => setAt((shown + by + many) % many);
  const page = projectPage(item);
  const added = day(item.added ?? "");
  return (
    <Dialog title={kindOf(item.kind).one} onClose={onClose}>
      <div className="shop-view">
        <div className="shop-gallery" role="group" aria-label="Pictures" onKeyDown={(e) => {
          const by = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
          if (by && many > 1) { e.preventDefault(); turn(by); }
        }}>
          <Picture key={shown} item={item} index={shown} eager />
          {many > 1 && (
            <>
              <button className="icon-button" aria-label="Previous picture" onClick={() => turn(-1)}><ChevronLeft size={18} /></button>
              <button className="icon-button" aria-label="Next picture" onClick={() => turn(1)}><ChevronRight size={18} /></button>
              <span role="status">{shown + 1} of {many}</span>
            </>
          )}
        </div>
        <div className="shop-title">
          <div>
            <h3 id={nameId} translate="no">{item.name}</h3>
            {item.by && <small translate="no">{item.by}</small>}
          </div>
          <Like item={item} shop={shop} nameId={nameId} />
        </div>
        <p className="shop-line" translate="no">{item.text}</p>

        <div className="shop-main">
          <Action item={item} work={work} locked={locked} shop={shop} nameId={nameId} />
          {item.installed && work?.doing !== "add" && (
            <button className="secondary-button shop-delete" disabled={locked || Boolean(work)} onClick={() => void shop.remove(item.id)}><Trash2 size={14} /> Delete</button>
          )}
        </div>
        <Brings {...brings(item, items)} />
        {locked && <p className="inline-notice">Close the game before you add, change or delete anything here.</p>}
        {item.kind === "save" && item.installed?.on && (
          <p className="shop-how">{loadFrom(item.slot)}</p>
        )}
        {item.kind === "save" && <p className="shop-how">{NEWEST}</p>}
        {switchable(item.kind) && item.installed?.on && !item.key && <p className="shop-how">It starts with the game.</p>}
        {!item.gameOk && <p className="inline-notice">This was made for another version of the game. It may not work.</p>}
        {item.gone && item.source === "workshop" && <p className="inline-notice">This is no longer in the Workshop. You can keep yours, but not download it again.</p>}

        {item.key && (
          <section className="shop-part shop-key">
            <h4>Opens in the game with</h4>
            <kbd translate="no">{item.key}</kbd>
          </section>
        )}
        {item.about && <Part title="About">{item.about}</Part>}
        {item.use && <Part title="How to use it">{item.use}</Part>}
        {item.changes && <Part title="What changed">{item.changes}</Part>}
        <dl className="shop-facts">
          <div><dt>Version</dt><dd translate="no">{item.version || "1"}</dd></div>
          <div><dt>Size</dt><dd translate="no">{sizeText(item.size)}</dd></div>
          {added && <div><dt>Added</dt><dd translate="no">{added}</dd></div>}
          {item.source !== "workshop" && <div><dt>From</dt><dd>{item.source === "mine" ? "Added by you" : "Only on this PC"}</dd></div>}
          {item.licence && <div><dt>Licence</dt><dd translate="no">{item.licence}</dd></div>}
          {page && (
            <div><dt>Website</dt><dd><button className="shop-link" title={page} onClick={() => void openUrl(page).catch(() => {})}>Project page <ExternalLink size={12} aria-hidden="true" /></button></dd></div>
          )}
        </dl>
      </div>
    </Dialog>
  );
}
