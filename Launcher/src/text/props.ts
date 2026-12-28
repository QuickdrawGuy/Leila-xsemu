import { Fragment } from "react";
import { language, say } from "./say";

const SPOKEN = ["title", "aria-label", "aria-valuetext", "placeholder", "alt", "label"];
const MOTION = Symbol.for("motionComponentSymbol");

const isPage = (type: unknown) =>
  typeof type === "string" || type === Fragment || (type !== null && typeof type === "object" && MOTION in type);

const isWord = (node: unknown) => typeof node === "string" || typeof node === "number";
const isNothing = (node: unknown) => node === null || node === undefined || typeof node === "boolean";

function words(node: unknown): unknown {
  if (typeof node === "string") return say(node);
  if (!Array.isArray(node)) return node;
  const out = [...node];
  for (let i = 0; i < out.length; i++) {
    if (!isWord(out[i])) {
      if (Array.isArray(out[i])) out[i] = words(out[i]);
      continue;
    }
    let end = i + 1;
    while (end < out.length && (isWord(out[end]) || isNothing(out[end]))) end++;
    const run = out.slice(i, end).filter(isWord).join("");
    const got = say(run);
    if (got !== run) {
      out.fill(null, i, end);
      out[i] = got;
    }
    i = end - 1;
  }
  return out;
}

export function translated<T>(type: unknown, props: T): T {
  if (language() === "en" || !props || typeof props !== "object") return props;
  const from = props as Record<string, unknown>;
  if (!isPage(type)) return type !== null && typeof type === "object" && typeof from["aria-label"] === "string" ? { ...props, "aria-label": say(from["aria-label"]) } : props;
  if (from.translate === "no") return props;
  const next = { ...from };
  if ("children" in next) next.children = words(next.children);
  for (const name of SPOKEN) if (typeof next[name] === "string") next[name] = say(next[name] as string);
  return next as T;
}
