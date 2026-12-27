import { useSyncExternalStore } from "react";
import { sentences } from "./split";

type Table = Record<string, string>;

export const LANGUAGES = [
  ["en", "English"], ["de", "Deutsch"], ["es", "Español"], ["fr", "Français"], ["it", "Italiano"], ["pl", "Polski"],
  ["pt-BR", "Português (Brasil)"], ["pt-PT", "Português (Portugal)"], ["ru", "Русский"], ["tr", "Türkçe"], ["zh-CN", "简体中文"], ["zh-TW", "繁體中文"],
] as const;

const tables = import.meta.glob<Table>("../i18n/*.json", { import: "default" });

let table: Table = {};
let known = new Map<string, string>();
let loud = new Map<string, string>();
let patterns: { test: RegExp; to: string; loose: boolean }[] = [];
let now = "en";
let asked = "auto";
let turn = 0;
const watching = new Set<() => void>();

export function languageFor(wanted: string | undefined, system: readonly string[]): string {
  for (const raw of wanted && wanted !== "auto" ? [wanted] : system) {
    const tag = raw.toLowerCase();
    if (/^zh\b/.test(tag)) return /hant|tw|hk|mo/.test(tag) ? "zh-TW" : "zh-CN";
    if (/^pt\b/.test(tag)) return tag === "pt-pt" ? "pt-PT" : "pt-BR";
    const found = LANGUAGES.find(([id]) => id === tag.split("-")[0]);
    if (found) return found[0];
  }
  return "en";
}

const escape = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

export function putTable(language: string, given: Table) {
  const next: Table = {};
  for (const [from, to] of Object.entries(given)) if (/[^.]\.$/.test(from)) next[from.slice(0, -1)] = to.replace(/[.。]$/, "");
  Object.assign(next, given);
  now = language;
  table = next;
  known = new Map();
  loud = new Map(Object.entries(next).filter(([from]) => from.length < 30).map(([from, to]) => [from.toUpperCase(), to]));
  patterns = Object.entries(next).filter(([from]) => from.includes("{0}"))
    .sort(([a], [b]) => b.length - a.length)
    .map(([from, to]) => ({ test: new RegExp(`^${escape(from).replace(/\\\{\d+\\\}/g, "(.+?)")}$`, "s"), to, loose: from.replace(/\{\d+\}|[^\p{L}]/gu, "").length < 5 }));
  turn++;
  document.documentElement.lang = language;
  watching.forEach((tell) => tell());
}

export async function setLanguage(wanted: string) {
  asked = wanted;
  const language = languageFor(wanted, navigator.languages);
  const load = tables[`../i18n/${language}.json`];
  putTable(language, load ? await load() : {});
}

export const language = () => now;
export const askedLanguage = () => asked;
export const useLanguage = () => useSyncExternalStore((tell) => {
  watching.add(tell);
  return () => watching.delete(tell);
}, () => turn);

const chinese = () => now.startsWith("zh");

const ended = (text: string) => (/[.。]$/.test(text) ? text : text + (chinese() ? "。" : "."));

function whole(text: string): string | undefined {
  if (Object.hasOwn(table, text)) return table[text];
  if (text.endsWith(".") && Object.hasOwn(table, text.slice(0, -1))) return ended(table[text.slice(0, -1)]);
  if (text.length > 3 && loud.has(text)) return loud.get(text)!.toLocaleUpperCase(now);
  for (const { test, to, loose } of patterns) {
    const found = test.exec(text);
    if (found && found.slice(1).every((hole) => sentences(hole).length === 1 && !(loose && hole.split(" ").length > 3 && /(?:^| )\p{Ll}/u.test(hole)))) return to.replace(/\{(\d+)\}/g, (_, n) => say(found[Number(n) + 1]));
  }
  if (text.endsWith(".") && !text.endsWith("..")) {
    const bare = whole(text.slice(0, -1));
    if (bare !== undefined) return ended(bare);
  }
}

function pair(text: string): string | undefined {
  const at = text.indexOf(": ");
  const from = at < 0 && text.endsWith(":") ? text.length - 1 : at;
  if (from < 1) return;
  const head = whole(text.slice(0, from));
  if (head === undefined) return;
  const rest = text.slice(from + 1).trim();
  return head + (chinese() ? "：" : now === "fr" ? "\u00a0: " : ": ") + (rest ? say(rest) : "");
}

function piece(text: string): string {
  const found = whole(text);
  if (found !== undefined) return found;
  if (/(?:^|\s)[·/](?:\s|$)/.test(text)) return text.split(/((?:^|\s+)[·/](?=\s|$)\s*)/).map((p, i) => (i % 2 ? p : p && piece(p))).join("");
  const named = /^(DLSS|FSR|XeSS) (.+?)(\*?)$/.exec(text);
  if (named) return `${named[1]} ${whole(named[2]) ?? named[2]}${named[3]}`;
  return pair(text) ?? text;
}

function lookUp(text: string): string {
  if (text.includes(" › ")) return text.split(" › ").map(lookUp).join(" › ");
  const found = whole(text);
  if (found !== undefined) return found;
  const parts = sentences(text);
  let out = "";
  for (let i = 0; i < parts.length;) {
    let used = 1, got: string | undefined;
    for (let end = parts.length; end > i + 1 && got === undefined; end--) {
      const joined = parts.slice(i, end).join(" ");
      got = Object.hasOwn(table, joined) ? table[joined] : undefined;
      if (got !== undefined) used = end - i;
    }
    got ??= piece(parts[i]);
    out += (out && !(chinese() && /[。！？]$/.test(out)) ? " " : "") + got;
    i += used;
  }
  return out;
}

export function say(text: string): string {
  if (now === "en" || !/\p{L}/u.test(text)) return text;
  const had = known.get(text);
  if (had !== undefined) return had;
  const [, before, middle, after] = /^(\s*)([\s\S]*?)(\s*)$/.exec(text)!;
  const got = before + middle.split("\n").map((line) => (line ? lookUp(line) : line)).join("\n") + after;
  if (known.size > 6000) known.clear();
  known.set(text, got);
  return got;
}
