import { art } from "../lib/art";
import { useEffect, useRef } from "react";

import type { Theme } from "../lib/api";

const backgrounds = art.background;
const ACCENT = "#ffffff";
const GLOW = "#8fd8ff";

export function Backdrop({ still, theme }: { still: boolean; theme: Theme }) {
  const winter = theme === "winter";
  const background = backgrounds[theme];
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    document.documentElement.dataset.motion = still ? "still" : "full";
  }, [still]);
  useEffect(() => {
    const el = canvas.current,
      ctx = el?.getContext("2d");
    if (!el || !ctx) return;
    if (!winter || still || matchMedia("(prefers-reduced-motion: reduce)").matches) {
      ctx.clearRect(0, 0, el.width, el.height);
      return;
    }
    let width = 0,
      height = 0,
      frame = 0,
      last = 0;
    let dots: { x: number; y: number; vx: number; vy: number; ox: number; oy: number; r: number; a: number; c: string; s: number; w: number }[] = [];
    const mouse = { x: -1000, y: -1000 };
    const count = 140;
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
        vx: (Math.random() - 0.5) * 18,
        vy: 22 + Math.random() * 48,
        ox: 0,
        oy: 0,
        r: i % 9 === 0 ? 2.6 + Math.random() * 1.6 : 0.9 + Math.random() * 1.8,
        a: 0.45 + Math.random() * 0.5,
        c: ACCENT,
        s: Math.random() * Math.PI * 2,
        w: 0.6 + Math.random() * 1.2,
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
        glow.addColorStop(0, GLOW + "18");
        glow.addColorStop(1, GLOW + "00");
        ctx.fillStyle = glow;
        ctx.fillRect(mouse.x - 210, mouse.y - 210, 420, 420);
      }
      for (const p of dots) {
        p.s += delta * p.w;
        p.x = (p.x + (p.vx + Math.sin(p.s) * 14) * delta + width) % width;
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
  }, [still, winter]);
  return (
    <div className="cosmos" aria-hidden="true" style={background ? { backgroundImage: `url("${background}")` } : undefined}>
      {winter && <div
        className="cosmos-light"
        style={{
          background: `radial-gradient(ellipse at 12% 8%, #ffffff40, transparent 48%), radial-gradient(ellipse at 95% 95%, ${GLOW}14, transparent 45%), radial-gradient(ellipse at 70% 10%, #ffd16618, transparent 40%)`,
        }}
      />}
      <div className="cosmos-grid" />
      {winter && <div className="snow-ground" />}
      <div className="cosmos-shade" />
      <canvas ref={canvas} />
    </div>
  );
}
