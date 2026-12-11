import { FolderPlus, Play } from "lucide-react";
import { CSSProperties, PointerEvent, useRef } from "react";
import poster from "../assets/card-art.jpg";

const cover = Object.values(import.meta.glob<string>("../assets/local/cover.*", { eager: true, query: "?url", import: "default" }))[0];

export function LaunchCard({
  mode,
  percent,
  label,
  disabled,
  onClick,
}: {
  mode: "launch" | "add" | "busy" | "running";
  percent: number | null;
  label: string;
  disabled: boolean;
  onClick: () => void;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const move = (e: PointerEvent<HTMLButtonElement>) => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const x = (e.clientX - r.left) / r.width;
    const y = (e.clientY - r.top) / r.height;
    el.style.setProperty("--rx", `${(0.5 - y) * 16}deg`);
    el.style.setProperty("--ry", `${(x - 0.5) * 20}deg`);
    el.style.setProperty("--mx", `${x * 100}%`);
    el.style.setProperty("--my", `${y * 100}%`);
  };
  const leave = () => {
    const el = ref.current;
    if (!el) return;
    el.style.setProperty("--rx", "0deg");
    el.style.setProperty("--ry", "0deg");
  };
  const idle = mode === "launch" || mode === "add";

  return (
    <button
      ref={ref}
      className={`launch-card is-${mode}`}
      disabled={disabled}
      onClick={onClick}
      onPointerMove={move}
      onPointerLeave={leave}
      style={{ "--rx": "0deg", "--ry": "0deg", "--mx": "50%", "--my": "50%" } as CSSProperties}
    >
      <span className="launch-card-tilt">
        <span className="launch-card-edge" />
        <span className="launch-card-face">
          <span className="launch-card-art">
            {cover ? <img src={cover} alt="" /> : <img className="launch-card-poster" src={poster} alt="" />}
            <span className="launch-card-foil" />
            <span className="launch-card-tag">
              <i /> {mode === "running" ? "LIVE" : "No. 01"}
            </span>
            {idle && (
              <span className="launch-card-play">{mode === "add" ? <FolderPlus size={22} /> : <Play size={22} fill="currentColor" />}</span>
            )}
          </span>
          <span className="launch-card-stub">
            {mode === "busy" && <span className="launch-card-progress" style={{ width: `${percent ?? 100}%` }} />}
            <span className="launch-card-stub-text">
              {mode === "busy" ? <span className="launch-spinner" /> : mode === "running" ? <span className="launch-dot" /> : <Play size={12} fill="currentColor" />}
              {label}
            </span>
            <span className="launch-card-code" />
          </span>
        </span>
      </span>
    </button>
  );
}
