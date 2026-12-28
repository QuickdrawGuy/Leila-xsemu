import { useEffect } from "react";

export type Jump = { tab: string; row: string; pad?: boolean };

function center(element: HTMLElement) {
  const stage = element.closest<HTMLElement>(".screen-stage");
  if (!stage) return;
  const top = element.getBoundingClientRect().top - stage.getBoundingClientRect().top + stage.scrollTop;
  stage.scrollTo(0, top - Math.max(16, (stage.clientHeight - element.offsetHeight) / 2));
}

export function reveal(element: HTMLElement | null) {
  if (!element) return;
  center(element);
  element.focus({ preventScroll: true });
}

function lookFor(row: string, screen: string) {
  const name = CSS.escape(row);
  for (const place of [`.screen-stage[data-screen="${screen}"]`, ".title-bar"]) {
    const root = document.querySelector(place);
    const found = root?.querySelector<HTMLElement>(`[data-row="${name}"]`) ?? root?.querySelector<HTMLElement>(`[data-card="${name}"]`);
    if (found) return found;
  }
  return null;
}

export function useJump(jump: Jump, screen: string) {
  useEffect(() => {
    if (!jump.row) return;
    let tries = 0;
    let found: HTMLElement | null = null;
    let again = 0;
    let done = 0;
    let moved = false;
    const own = () => { moved = true; };
    const look = window.setInterval(() => {
      found = lookFor(jump.row, screen);
      if (!found && ++tries < 100) return;
      window.clearInterval(look);
      if (!found) return;
      if (found instanceof HTMLDetailsElement) found.open = true;
      found.dataset.found = "";
      reveal(found);
      again = window.setTimeout(() => { if (found && !moved) center(found); }, 500);
      done = window.setTimeout(() => found?.removeAttribute("data-found"), 4500);
    }, 60);
    window.addEventListener("wheel", own, { passive: true });
    window.addEventListener("pointerdown", own);
    window.addEventListener("keydown", own);
    return () => {
      window.clearInterval(look);
      window.clearTimeout(again);
      window.clearTimeout(done);
      window.removeEventListener("wheel", own);
      window.removeEventListener("pointerdown", own);
      window.removeEventListener("keydown", own);
      found?.removeAttribute("data-found");
    };
  }, [jump, screen]);
}
