import { useEffect } from "react";

export function ButtonEffects() {
  useEffect(() => {
    const active = new Map<HTMLElement, ReturnType<typeof setTimeout>>();
    const activate = (event: PointerEvent | MouseEvent) => {
      if (event.type === "click" && event.detail !== 0) return;
      if (event.type === "pointerdown" && (event as PointerEvent).button !== 0) return;
      const button = (event.target as Element)?.closest<HTMLButtonElement>(".page button, .launcher-rail button, .cas-dialog button");
      if (!button || button.disabled) return;
      const rect = button.getBoundingClientRect();
      const keyboard = event.type === "click";
      const layer = document.createElement("span"),
        wave = document.createElement("span");
      layer.className = "button-ripple-layer";
      layer.setAttribute("aria-hidden", "true");
      wave.className = "button-ripple-wave";
      const size = Math.hypot(rect.width, rect.height) * 2;
      wave.style.cssText = `width:${size}px;height:${size}px;left:${keyboard ? rect.width / 2 : event.clientX - rect.left}px;top:${keyboard ? rect.height / 2 : event.clientY - rect.top}px`;
      layer.append(wave);
      button.append(layer);
      const finish = () => {
        clearTimeout(active.get(layer));
        active.delete(layer);
        layer.remove();
      };
      active.set(layer, setTimeout(finish, 800));
      wave.addEventListener("animationend", finish, { once: true });
    };
    document.addEventListener("pointerdown", activate, true);
    document.addEventListener("click", activate, true);
    return () => {
      document.removeEventListener("pointerdown", activate, true);
      document.removeEventListener("click", activate, true);
      active.forEach((timer, layer) => {
        clearTimeout(timer);
        layer.remove();
      });
    };
  }, []);
  return null;
}
