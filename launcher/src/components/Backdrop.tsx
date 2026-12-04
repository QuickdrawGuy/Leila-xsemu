import { useEffect, useRef } from "react";

const BACKGROUND = "#140a1e";
const ACCENT = "#ff7a5c";
const PINK = "#ff4f9a";

export function Backdrop({ still }: { still: boolean }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    document.documentElement.dataset.motion = still ? "still" : "full";
  }, [still]);
  useEffect(() => {
    const el = canvas.current,
      ctx = el?.getContext("2d");
    if (!el || !ctx) return;
    if (still) {
      ctx.clearRect(0, 0, el.width, el.height);
      return;
    }
    let width = 0,
      height = 0,
      frame = 0,
      last = 0;
    let dots: { x: number; y: number; vx: number; vy: number; ox: number; oy: number; r: number; a: number; c: string }[] = [];
    const mouse = { x: -1000, y: -1000 };
    const count = 65;
    const resize = () => {
      width = el.clientWidth;
      height = el.clientHeight;
      const ratio = Math.min(devicePixelRatio, 1.5);
      el.width = width * ratio;
      el.height = height * ratio;
      ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
      dots = Array.from({ length: count }, (_, i) => ({
        x: Math.random() * width,
        y: Math.random() * height,
        vx: (Math.random() - 0.5) * 46,
        vy: -42 - Math.random() * 38,
        ox: 0,
        oy: 0,
        r: 0.8 + Math.random() * 1.6,
        a: 0.28 + Math.random() * 0.5,
        c: i % 3 === 0 ? PINK : ACCENT,
      }));
    };
    const draw = (now: number) => {
      frame = 0;
      if (document.hidden) return;
      if (now - last < 1000 / 40) {
        frame = requestAnimationFrame(draw);
        return;
      }
      const delta = Math.min((now - last) / 1000, 0.08);
      last = now;
      ctx.clearRect(0, 0, width, height);
      if (mouse.x >= 0) {
        const glow = ctx.createRadialGradient(mouse.x, mouse.y, 0, mouse.x, mouse.y, 210);
        glow.addColorStop(0, ACCENT + "16");
        glow.addColorStop(1, ACCENT + "00");
        ctx.fillStyle = glow;
        ctx.fillRect(mouse.x - 210, mouse.y - 210, 420, 420);
      }
      for (const p of dots) {
        p.x = (p.x + p.vx * delta + width) % width;
        p.y = (p.y + p.vy * delta + height) % height;
        const dx = p.x - mouse.x,
          dy = p.y - mouse.y,
          distance = Math.hypot(dx, dy);
        const reach = distance < 240;
        const force = reach ? (1 - distance / 240) ** 2 * 125 : 0;
        const smoothing = 1 - Math.exp(-delta * 12);
        p.ox += ((distance > 0 ? (dx / distance) * force : 0) - p.ox) * smoothing;
        p.oy += ((distance > 0 ? (dy / distance) * force : 0) - p.oy) * smoothing;
        const x = p.x + p.ox,
          y = p.y + p.oy;
        ctx.globalAlpha = p.a;
        ctx.fillStyle = p.c;
        ctx.beginPath();
        ctx.arc(x, y, p.r, 0, Math.PI * 2);
        ctx.fill();
        if (reach) {
          ctx.globalAlpha = (1 - distance / 240) * 0.32;
          ctx.strokeStyle = p.c;
          ctx.lineWidth = 0.6;
          ctx.beginPath();
          ctx.moveTo(x, y);
          ctx.lineTo(mouse.x, mouse.y);
          ctx.stroke();
        }
      }
      ctx.globalAlpha = 1;
      frame = requestAnimationFrame(draw);
    };
    const start = () => {
      cancelAnimationFrame(frame);
      last = 0;
      frame = requestAnimationFrame(draw);
    };
    const pointer = (e: PointerEvent) => {
      const r = el.getBoundingClientRect();
      mouse.x = e.clientX - r.left;
      mouse.y = e.clientY - r.top;
    };
    const leave = () => {
      mouse.x = -1000;
      mouse.y = -1000;
    };
    const observer = new ResizeObserver(() => {
      resize();
      start();
    });
    observer.observe(el);
    window.addEventListener("pointermove", pointer, { passive: true });
    document.addEventListener("pointerleave", leave);
    window.addEventListener("blur", leave);
    document.addEventListener("visibilitychange", start);
    window.addEventListener("focus", start);
    resize();
    start();
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      window.removeEventListener("pointermove", pointer);
      document.removeEventListener("pointerleave", leave);
      window.removeEventListener("blur", leave);
      document.removeEventListener("visibilitychange", start);
      window.removeEventListener("focus", start);
    };
  }, [still]);
  return (
    <div className="cosmos" aria-hidden="true" style={{ background: BACKGROUND }}>
      <div
        className="cosmos-light"
        style={{
          background: `radial-gradient(ellipse at 12% 8%, ${ACCENT}22, transparent 48%), radial-gradient(ellipse at 95% 95%, ${PINK}1a, transparent 45%), radial-gradient(ellipse at 70% 10%, #ffb34712, transparent 40%)`,
        }}
      />
      <div className="cosmos-grid" />
      <div className="cosmos-shade" />
      <canvas ref={canvas} />
    </div>
  );
}
