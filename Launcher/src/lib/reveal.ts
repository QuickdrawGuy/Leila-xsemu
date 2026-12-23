export function reveal(element: HTMLElement | null) {
  const stage = element?.closest<HTMLElement>(".screen-stage");
  if (!element || !stage) return;
  const top = element.getBoundingClientRect().top - stage.getBoundingClientRect().top + stage.scrollTop;
  stage.scrollTo(0, top - Math.max(16, (stage.clientHeight - element.offsetHeight) / 2));
  element.focus({ preventScroll: true });
}
