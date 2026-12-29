import { Check, Download, RefreshCw, X } from "lucide-react";
import type { ShopItem } from "../lib/api";
import { sizeText, ShopStore, switchable, Work } from "../lib/workshop";

export function Action({ item, work, locked, shop, nameId }: { item: ShopItem; work?: Work; locked: boolean; shop: ShopStore; nameId: string }) {
  const { id, installed } = item;
  const main = `${nameId}-do`;
  if (work?.doing === "add") {
    const loading = work.total > 0 && work.got < work.total;
    return (
      <div className="shop-work">
        <div>
          <span role="status">{work.stopping ? "Stopping…" : loading ? "Downloading…" : "Adding…"}</span>
          {loading && <span translate="no">{Math.floor(work.got / work.total * 100)}%</span>}
        </div>
        <div className={`launch-track ${loading ? "" : "indeterminate"}`} role="progressbar" aria-labelledby={nameId} aria-valuemin={0} aria-valuemax={100}
          aria-valuenow={loading ? Math.floor(work.got / work.total * 100) : undefined}>
          <div className="launch-fill" style={loading ? { width: `${work.got / work.total * 100}%` } : undefined} />
        </div>
        <button className="icon-button" aria-label="Stop" title="Stop" aria-describedby={nameId} disabled={work.stopping} onClick={() => shop.stop(id)}><X size={15} /></button>
      </div>
    );
  }
  const still = locked || Boolean(work);
  const toggle = installed && switchable(item.kind) && (
    <div className="shop-switch">
      <button className="toggle" role="switch" aria-checked={installed.on} aria-labelledby={nameId} disabled={still} onClick={() => shop.turn(id, !installed.on)}><span /></button>
      <span className={installed.on ? "on" : undefined}>{installed.on ? "On" : "Off"}</span>
    </div>
  );
  const unused = installed && !installed.on && !switchable(item.kind) && <span className="shop-unused">Not in use</span>;
  if (!installed || installed.update) {
    return (
      <>
        <button id={main} className="primary-button" aria-labelledby={`${main} ${nameId}`} disabled={still} onClick={() => shop.install(id)}>
          {installed ? <><RefreshCw size={14} /> Update</> : <><Download size={14} /> Download</>}
        </button>
        {toggle || unused || (!installed && <small className="shop-size" translate="no">{sizeText(item.size)}</small>)}
      </>
    );
  }
  if (unused) {
    return (
      <>
        <button id={main} className="primary-button" aria-labelledby={`${main} ${nameId}`} disabled={still} onClick={() => shop.turn(id, true)}><Check size={14} /> Use this</button>
        {unused}
      </>
    );
  }
  return toggle || <span className="shop-have"><Check size={15} /> Installed</span>;
}
