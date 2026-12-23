import { CSSProperties, PointerEvent, ReactNode, useCallback, useRef } from "react";

export function GlowCard({ children, className = "", beam = false, onClick }: { children: ReactNode; className?: string; beam?: boolean; onClick?: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const move = useCallback((e: PointerEvent<HTMLDivElement>) => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    el.style.setProperty("--gx", `${e.clientX - r.left}px`);
    el.style.setProperty("--gy", `${e.clientY - r.top}px`);
  }, []);
  const leave = useCallback(() => {
    ref.current?.style.setProperty("--gx", "-400px");
    ref.current?.style.setProperty("--gy", "-400px");
  }, []);
  return (
    <div
      ref={ref}
      className={`glow-card ${onClick ? "clickable" : ""} ${className}`}
      style={{ "--gx": "-400px", "--gy": "-400px" } as CSSProperties}
      onPointerMove={move}
      onPointerLeave={leave}
      role={onClick ? "button" : undefined}
      tabIndex={onClick ? 0 : undefined}
      onKeyDown={onClick ? (e) => {
        if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onClick(); }
      } : undefined}
      onClick={onClick}
    >
      <div className="glow-card-edge" />
      <div className="glow-card-fill" />
      <div className="glow-card-light" />
      {beam && (
        <div className="glow-card-beam">
          <span />
        </div>
      )}
      <div className="glow-card-body">{children}</div>
    </div>
  );
}
