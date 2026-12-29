import actions from "../../src-tauri/src/controls/actions.json";
import found from "virtual:rows";
import { enhancements } from "../i18n/en";
import type { Fix, Gpu, PresetInfo } from "./api";
import { FIX_GROUPS } from "./fixes";
import * as graphics from "./graphics";
import { HELP } from "./help";
import { issuesFor, Target } from "./issues";
import { MENU_ROWS } from "./menu-rows";
import { SETTING_TABS } from "./pages";
import hidden from "./words.json";

export type Kind = "Setting" | "Preset" | "Fix" | "Issue" | "Help" | "Key" | "Page";
export type Entry = { title: string; kind: Kind; path: string[]; hint?: string; text?: string; choices?: string[]; words?: string; target: Target };
export type Result = { entries: Entry[]; near: boolean };

const HIDDEN = hidden as Record<string, string>;

const PLACES: Entry[] = [
  { title: "Play", kind: "Page", path: ["Play"], words: "home start page launch run game", target: { to: "play" } },
  { title: "Ready for your PC", kind: "Page", path: ["Play"], hint: "One click for the settings that fit this PC, and what needs a look.", words: "best for this pc best settings optimal recommended auto detect smoother balanced better picture best picture first question too slow how did it run make game faster make it run better", target: { to: "play", row: "Ready for your PC" } },
  { title: "Fits your card", kind: "Page", path: ["Play"], hint: "Shows whether the settings you picked should fit into your graphics card's memory.", words: "vram video memory light too much out of memory 6 gb 8 gb heavy settings slow 3 fps", target: { to: "play", row: "Fits your card" } },
  { title: "Quick settings", kind: "Page", path: ["Play"], hint: "The most used settings on the first page.", target: { to: "play", row: "Quick settings" } },
  { title: "On now", kind: "Page", path: ["Play"], hint: "What the game starts with.", words: "active current status", target: { to: "play", row: "On now" } },
  { title: "Common issues", kind: "Page", path: ["Play"], hint: "The problems players ask about most.", words: "problem bug error trouble", target: { to: "play", row: "Common issues" } },
  { title: "Library", kind: "Page", path: ["Library"], words: "game files", target: { to: "library" } },
  { title: "Add or change your build", kind: "Page", path: ["Library"], hint: "The folder with the game files.", words: "game folder path exe locate install my game directory", target: { to: "library", row: "build" } },
  { title: "Install directory", kind: "Page", path: ["Library"], hint: "Where Leila keeps its files, saves and logs.", words: "folder move drive location", target: { to: "library", row: "Install directory" } },
  { title: "Check this PC", kind: "Page", path: ["Library", "Prerequisites"], hint: "Looks at the runtime, memory, page file and storage.", words: "requirements prerequisites system specs can i run test runtime vcredist visual c++ directx ssd ram", target: { to: "check" } },
  { title: "Start without this window", kind: "Page", path: ["Library"], hint: "Starts the game straight away, with your settings, save backup and checks.", words: "shortcut desktop steam launch option direct start skip launcher", target: { to: "library", row: "Start without this window" } },
  { title: "Community", kind: "Page", path: ["Library"], hint: "News, help and bug reports.", words: "discord github twitter x news support report bug contact update download", target: { to: "library", row: "Community" } },
  { title: "Credits and licences", kind: "Page", path: ["Library", "Community"], hint: "Who made Leila, and the licence of Intel XeSS.", words: "credits team founder developers authors about license legal intel xess gpl", target: { to: "credits" } },
  { title: "Workshop", kind: "Page", path: ["Workshop"], hint: "Mods, menus, saves and settings from players, added with one click.", words: "mods saves menus download trainer community store addons install mod", target: { to: "workshop" } },
  { title: "Download mods", kind: "Page", path: ["Workshop", "Mods"], words: "mod modding asi dll script addon install", target: { to: "workshop", row: "mod" } },
  { title: "Download mod menus", kind: "Page", path: ["Workshop", "Mod menus"], words: "trainer cheats menu install", target: { to: "workshop", row: "menu" } },
  { title: "Download saves", kind: "Page", path: ["Workshop", "Saves"], words: "saved game savegame progress completed 100 percent", target: { to: "workshop", row: "save" } },
  { title: "Download settings", kind: "Page", path: ["Workshop", "Settings"], words: "preset config from players", target: { to: "workshop", row: "preset" } },
  { title: "Download controls", kind: "Page", path: ["Workshop", "Controls"], words: "layout bindings from players", target: { to: "workshop", row: "controls" } },
  { title: "Installed mods", kind: "Page", path: ["Workshop"], hint: "Turn them on or off, or delete them.", words: "my mods remove delete disable uninstall mod", target: { to: "workshop", row: "installed" } },
  { title: "Liked in the Workshop", kind: "Page", path: ["Workshop"], words: "favourites favorites hearts saved for later", target: { to: "workshop", row: "liked" } },
  { title: "Add your own", kind: "Page", path: ["Workshop"], hint: "A mod or a save from this PC.", words: "upload submit send share publish own custom discord file import zip asi dll load mod save", target: { to: "workshop", row: "own-file" } },
  { title: "Get yours in the launcher", kind: "Page", path: ["Workshop"], hint: "Post your mod, save or preset on our Discord.", words: "upload submit send share publish own custom discord forum leila-workshop mod save preset", target: { to: "workshop", row: "get-yours" } },
  { title: "All mods", kind: "Page", path: ["Workshop"], hint: "Off starts the game without any mod.", words: "disable every mod vanilla safe mode turn off mods", target: { to: "workshop", row: "All mods" } },
  { title: "Settings", kind: "Page", path: ["Settings"], words: "options configuration", target: { to: "settings", tab: "preset" } },
  { title: "Controls", kind: "Page", path: ["Controls"], hint: "Change any key or button.", words: "keybinds key bindings keybindings remap rebind binds hotkeys keyboard mouse controller gamepad buttons layout", target: { to: "controls" } },
  { title: "Swap or invert the sticks", kind: "Page", path: ["Controls", "Controller"], words: "swap sticks invert left right stick axis southpaw lefty inverted look controller", target: { to: "controls", pad: true, row: "sticks" } },
  { title: "Fixes", kind: "Page", path: ["Fixes"], hint: "Switches for things that look or run wrong.", words: "problem bug glitch workaround patch", target: { to: "fixes" } },
  { title: "Help", kind: "Page", path: ["Help"], words: "faq questions guide how to manual support", target: { to: "help" } },
  { title: "Copy diagnostics", kind: "Help", path: ["Help"], hint: "Copies your hardware, settings and the latest error. Nothing is sent.", words: "report bug support info", target: { to: "help", topic: "diagnostics" } },
  { title: "Open logs", kind: "Help", path: ["Help"], words: "log file crash folder", target: { to: "help", topic: "diagnostics" } },
  { title: "Launcher theme", kind: "Setting", path: ["At the top of the launcher"], hint: "Dark, Winter or High contrast.", choices: ["Dark", "Winter", "High contrast"], words: "colour color skin look snow light mode black", target: { to: "theme" } },
];

const FIRST: Record<string, string[]> = {
  dlss: ["Upscaler", "DLSS version", "DLSS 5 (neural rendering)", "DLSS Ray Reconstruction"],
  rtx: ["Higher ray tracing quality", "Full-detail reflections (max ray tracing)", "DLSS Ray Reconstruction", "Upscaler"],
  "ray tracing": ["Higher ray tracing quality", "Full-detail reflections (max ray tracing)", "DLSS Ray Reconstruction"],
  raytracing: ["Higher ray tracing quality", "Full-detail reflections (max ray tracing)", "DLSS Ray Reconstruction"],
  smoother: ["Ready for your PC", "Performance preset", "Frame generation"],
  "more fps": ["Performance preset", "Ready for your PC"],
  volume: ["Volume", "Controller speaker volume", "Room echo"],
};

const TAB_WORDS: Record<string, string> = {
  new: "news changes changelog patch notes update whats new",
  preset: "my pc specs hardware",
  enhancements: "ray tracing extras",
  display: "screen monitor window",
  upscale: "upscaling framegen",
  graphics: "picture quality video",
  performance: "fps speed latency memory",
  input: "gamepad pad ps5 xbox keyboard mouse",
  audio: "sound",
  engine: "advanced extra logs folders discord",
  share: "export import saves backup transfer",
  about: "version credits",
};

const tabName = (id: string) => SETTING_TABS.find((t) => t.id === id)?.name ?? "";

function settings(): Entry[] {
  const out: Entry[] = [];
  const picture = graphics as unknown as Record<string, graphics.PictureRow>;
  const grouped = new Set(found.map((f) => f.group).filter((g) => g && g !== "*"));
  const add = (tab: string, card: string, title: string, hint?: string, text?: string, choices: string[] = []) => {
    if (out.some((e) => e.title === title)) return;
    out.push({ title, kind: "Setting", path: ["Settings", tabName(tab), ...(card && card !== tabName(tab) ? [card] : [])], hint, text, choices, target: { to: "settings", tab, row: title } });
  };
  for (const f of found) {
    if (f.title) add(f.tab, f.card, f.title, f.hint, f.text, f.choices);
    if (f.menu) for (const r of MENU_ROWS.filter((m) => m.card === f.menu)) add(f.tab, f.card, r.title, r.hint, undefined, r.choices.map((c) => c.label));
    if (f.extra && picture[f.extra]) add(f.tab, f.card, picture[f.extra].title, picture[f.extra].hint, undefined, picture[f.extra].choices.map((c) => c.label));
    if (f.group) {
      for (const g of graphics.PICTURE_GROUPS.filter((p) => (f.group === "*" ? !grouped.has(p.name) : p.name === f.group))) {
        for (const r of g.rows) add(f.tab, g.name, r.title, r.hint, undefined, r.choices.map((c) => c.label));
      }
    }
  }
  for (const [title, hint] of Object.values(enhancements.features)) add("enhancements", "", title, hint);
  return out;
}

export function buildIndex({ presets, fixes, gpu }: { presets: PresetInfo[]; fixes: Fix[]; gpu?: Gpu | null }): Entry[] {
  const entries: Entry[] = [
    ...settings(),
    ...presets.map((p): Entry => ({ title: p.name, kind: "Preset", path: ["Settings", tabName("preset")], hint: p.description, text: `${p.forWhom} ${p.givesUp}`, words: "preset", target: { to: "settings", tab: "preset", row: `preset:${p.id}` } })),
    { title: "Custom", kind: "Preset", path: ["Settings", tabName("preset")], words: "preset own setup", target: { to: "settings", tab: "preset", row: "preset:custom" } },
    { title: "My settings", kind: "Preset", path: ["Settings", tabName("preset")], hint: "Brings back the last settings you made yourself.", words: "own old settings back restore lost undo preset custom", target: { to: "settings", tab: "preset", row: "preset:custom" } },
    ...FIX_GROUPS.flatMap((g) => Object.entries(g.fixes).filter(([id]) => fixes.some((f) => f.switch === id)).map(([id, f]): Entry => ({
      title: f.title, kind: "Fix", path: ["Fixes", g.name], hint: f.text, text: f.cost, words: "fix", target: { to: "fix", id },
    }))),
    ...issuesFor(gpu, fixes).map((i): Entry => ({ title: i.title, kind: "Issue", path: ["Common issues"], hint: i.text, words: `issue ${HIDDEN[`issue:${i.id}`] ?? ""}`, target: i.target })),
    ...HELP.map((h): Entry => ({ title: h.title, kind: "Help", path: ["Help"], text: h.text, words: HIDDEN[`help:${h.id}`], target: { to: "help", topic: h.id } })),
    ...PLACES,
    ...SETTING_TABS.map((t): Entry => ({ title: t.name, kind: "Page", path: ["Settings"], words: TAB_WORDS[t.id], target: { to: "settings", tab: t.id } })),
    ...actions.keyboard_actions.map((a): Entry => ({ title: a.label, kind: "Key", path: ["Controls", "Keyboard & Mouse"], words: `key binding ${a.defaults.modern.join(" ")}`, target: { to: "controls", row: a.id } })),
    ...actions.pad_actions.map((a): Entry => ({
      title: a.kind === "axis" || a.id.startsWith("dpad_") ? a.playstation_label : `${a.id.toUpperCase()} / ${a.playstation_label}`,
      kind: "Key", path: ["Controls", "Controller"], words: "controller button gamepad", target: { to: "controls", pad: true, row: a.id },
    })),
  ];
  return entries.map((e) => {
    const more = HIDDEN[e.title];
    return more && !e.words?.includes(more) ? { ...e, words: [e.words, more].filter(Boolean).join(" ") } : e;
  });
}

const FILLER = new Set("a an and are at be can do does for how i in is it my me of on or the there to turn use what when where why with find set change off please want".split(" "));
const WEIGHTS = { title: 10, words: 8, choices: 6, path: 3, text: 2.4 };
type Field = keyof typeof WEIGHTS;
type Ready = { entry: Entry; name: string; solid: string; solidWords: string; fields: Record<Field, string[]> };

const plain = (text: string) => text.normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase().replace(/['’]/g, "").replace(/×/g, "x").replace(/ß/g, "ss");
const split = (text: string) => plain(text).split(/[^\p{L}\p{N}+]+/u).filter(Boolean);
const singular = (word: string) => (word.length > 3 && word.endsWith("s") && !word.endsWith("ss") ? word.slice(0, -1) : word);
const dense = /[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af]/;

function slips(a: string, b: string, most: number): number {
  if (Math.abs(a.length - b.length) > most) return most + 1;
  let before: number[] = [];
  let last = Array.from({ length: b.length + 1 }, (_, i) => i);
  for (let i = 1; i <= a.length; i++) {
    const now = [i];
    for (let j = 1; j <= b.length; j++) {
      now[j] = Math.min(last[j] + 1, now[j - 1] + 1, last[j - 1] + Number(a[i - 1] !== b[j - 1]));
      if (i > 1 && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) now[j] = Math.min(now[j], before[j - 2] + 1);
    }
    before = last;
    last = now;
  }
  return last[b.length];
}

function fit(asked: string, word: string, loose: boolean): number {
  if (asked === word || singular(asked) === singular(word)) return 1;
  if (word.startsWith(asked) && (asked.length > 1 || dense.test(asked))) return 0.7 + 0.2 * (asked.length / word.length);
  if (word.length > 3 && asked.startsWith(word) && asked.length - word.length < 4) return 0.55;
  if ((asked.length > 2 || dense.test(asked)) && word.includes(asked)) return 0.35;
  if (!loose || asked.length < 4 || word.length < 4 || /\d/.test(asked)) return 0;
  const most = asked.length > 7 ? 2 : 1;
  const off = Math.min(slips(asked, word, most), word.length > asked.length + 1 ? slips(asked, word.slice(0, asked.length), most) + 0.5 : 9);
  return off <= most ? 0.5 - 0.12 * off : 0;
}

export function prepare(entries: Entry[], say: (text: string) => string = (t) => t): Ready[] {
  const both = (text: string) => { const other = say(text); return other === text ? text : `${text} ${other}`; };
  return entries.map((entry) => ({
    entry,
    name: split(entry.title).join(" "),
    solid: split(entry.title).join(""),
    solidWords: split(entry.words ?? "").join(""),
    fields: {
      title: split(both(entry.title)),
      words: split(entry.words ?? ""),
      choices: split((entry.choices ?? []).map(both).join(" ")),
      path: split([entry.kind, ...entry.path].map(both).join(" ")),
      text: split([entry.hint, entry.text].filter((t): t is string => Boolean(t)).map(both).join(" ")),
    },
  }));
}

export const placeOf = (target: Target) => JSON.stringify(Object.entries(target).filter(([, v]) => v !== undefined && v !== false).sort(([a], [b]) => a.localeCompare(b)));

function rate(item: Ready, asked: string[], loose: boolean): { met: number; score: number } {
  const long = item.entry.kind === "Help" || item.entry.kind === "Issue" ? 0.75 : 1;
  let met = 0;
  let sum = 0;
  for (const word of asked) {
    let best = 0;
    for (const field of Object.keys(WEIGHTS) as Field[]) {
      const spelling = loose && field !== "text" && field !== "path";
      for (const w of item.fields[field]) best = Math.max(best, WEIGHTS[field] * (field === "title" ? long : 1) * fit(word, w, spelling));
    }
    if (word.length > 3) {
      if (item.solid.includes(word)) best = Math.max(best, 6);
      else if (item.solidWords.includes(word)) best = Math.max(best, 4.5);
    }
    if (best) met++;
    sum += best;
  }
  const phrase = asked.join(" ");
  const words = item.fields.words.join(" ");
  let score = sum / asked.length;
  if (item.name === phrase) score += 20;
  else if (`${item.name} `.startsWith(`${phrase} `)) score += 3;
  else if (asked.length > 1 && ` ${item.name} `.includes(` ${phrase} `)) score += 2;
  if (asked.length > 1 && ` ${words} `.includes(` ${phrase} `)) score += 3;
  if (asked.length > 1 && (item.solid.includes(asked.join("")) || item.solidWords.includes(asked.join("")))) score += 1;
  score += { Setting: 0.6, Preset: 0.3, Fix: 0.4, Issue: 1.1, Help: 0.2, Page: 0.45, Key: 0 }[item.entry.kind];
  score -= Math.min(0.5, item.fields.title.length * 0.04);
  return { met, score };
}

function pieces(text: string) {
  const solid = ` ${text} `;
  return new Set(Array.from({ length: Math.max(0, solid.length - 1) }, (_, i) => solid.slice(i, i + 2)));
}

function likeness(a: string, b: string) {
  const one = pieces(a);
  const two = pieces(b);
  let same = 0;
  for (const p of one) if (two.has(p)) same++;
  return (2 * same) / (one.size + two.size || 1);
}

export function search(index: Ready[], query: string, most = 24): Result {
  const all = split(query);
  if (!all.length) return { entries: [], near: false };
  const useful = all.filter((w) => !FILLER.has(w));
  const asked = useful.length ? useful : all;
  const whole = all.join(" ");
  const pick = (list: { item: Ready; score: number }[], limit: number) => {
    const seen = new Set<string>();
    return list.sort((a, b) => b.score - a.score).filter(({ item }) => {
      const key = placeOf(item.entry.target);
      return !seen.has(key) && Boolean(seen.add(key));
    }).slice(0, limit).map(({ item }) => item.entry);
  };
  for (const loose of [false, true]) {
    const rated = index.map((item) => {
      const { met, score } = rate(item, asked, loose);
      const place = FIRST[whole]?.indexOf(item.entry.title) ?? -1;
      return { item, met, score: score + (item.name === whole ? 40 : 0) + (place < 0 ? 0 : 30 - place) };
    });
    const full = rated.filter((r) => r.met === asked.length);
    if (full.length) return { entries: pick(full, most), near: false };
  }
  const near = index.map((item) => {
    const { met, score } = rate(item, asked, true);
    const close = Math.max(likeness(asked.join(" "), item.name), ...asked.flatMap((a) => [...item.fields.title, ...item.fields.words].map((w) => likeness(a, w) * 0.8)));
    return { item, score: (met / asked.length) * score + close * 10 - (item.entry.kind === "Key" ? 2 : 0) };
  });
  return { entries: pick(near, 5), near: true };
}
