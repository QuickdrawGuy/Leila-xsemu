import { useEffect, useState } from "react";
import { open } from "../text/dialog";
import { api, EnhancementChange, EnhancementPanel, Options, View, WarpFile } from "../lib/api";
import { FrameCard, timedBy } from "../lib/frames";
import { enhancements } from "../i18n/en";
import { Choice, Row } from "./SettingRow";

export function FrameWarpRow({ view, o, card, nvidia, set, value, put, onEnhance, flush }: {
  view: View;
  value: string;
  put: (key: string, value: string) => Promise<void>;
  onEnhance: (action: EnhancementChange) => void;
  flush: () => Promise<void>;
  o: Options;
  card: FrameCard;
  nvidia: boolean;
  set: (patch: Partial<Options>) => void;
}) {
  const [panel, setPanel] = useState<EnhancementPanel>();
  const [found, setFound] = useState<WarpFile>();
  const [error, setError] = useState("");
  const [why, setWhy] = useState(false);
  useEffect(() => {
    let live = true;
    flush().then(() => Promise.all([api.enhancementPanel(), api.warpFile()])).then(([p, f]) => {
      if (live) { setPanel(p); setFound(f); }
    }, (e) => { if (live) setError(String(e)); });
    return () => { live = false; };
  }, [view, flush]);

  const choose = async (path: string | null) => {
    setError("");
    try {
      setFound(await api.chooseWarpFile(path));
      setPanel(await api.enhancementPanel());
    } catch (e) { setError(String(e)); }
  };
  const pickFile = async () => {
    const file = await open({ multiple: false, title: "Choose nvngx_latewarp.dll", filters: [{ name: "NVIDIA Frame Warp", extensions: ["dll"] }] });
    if (typeof file === "string") await choose(file);
  };
  const timed = timedBy(o, card);
  const other = card.known && !nvidia;
  const reason = timed ?? (other ? "nvidia" : panel?.blocked.frameWarp);
  const now = value === "native" ? "native" : panel?.enabled.includes("frameWarp") ? "on" : "off";
  const change = (to: string) => {
    setWhy(false);
    if (to === "on") void put("frame_warp", "off").then(() => onEnhance({ toggle: ["frameWarp", true] }));
    else void put("frame_warp", to);
  };
  const way = timed === "streamline" && card.rtx >= 40 ? { label: "Set Frame timing to Leila's own", act: () => set({ framePacing: "leila" }) }
    : timed ? { label: "Use FSR frames", act: () => set({ frameGen: "fsr", frameGenX: 2 }) } : {};
  const state = other ? "NVIDIA's file needs an NVIDIA card. Leila's own works on yours and needs no file."
    : !found ? "Looking for NVIDIA's file…"
    : found.good ? `NVIDIA's file was found: ${found.file}`
    : found.file ? "A file was found, but it is not one Leila can use. Choose nvngx_latewarp.dll from THE FINALS."
    : "NVIDIA's file was not found. Leila may not ship it. It comes with THE FINALS, or choose it here.";
  return (
    <Row title="NVIDIA Reflex 2 (Frame Warp)" tag="Experimental" rec="Off"
      hint="Moves the finished picture to your newest camera turn just before it shows, so turning feels quicker. Edges can bend a little. Leila's own way works on every card and needs no file."
      note={error ? { text: error } : timed ? { text: enhancements.reasons[timed], ...way } : why && reason ? { text: enhancements.reasons[reason] } : null}>
      <div className="warp-control">
        <Choice value={now} onChange={change} onBarred={() => setWhy(true)}
          options={[{ value: "off", label: "Off" }, { value: "on", label: "NVIDIA's file", barred: !panel || Boolean(reason) }, { value: "native", label: "Leila's own", barred: Boolean(timed) }]} />
        <small className={found?.good && !other ? "warp-found" : undefined} role="status">{state}</small>
        {!other && <div className="warp-file">
          <button type="button" className="secondary-button" onClick={() => void pickFile()}>Choose the file…</button>
          {found?.chosen && <button type="button" className="text-button" onClick={() => void choose(null)}>Forget this file</button>}
        </div>}
      </div>
    </Row>
  );
}
