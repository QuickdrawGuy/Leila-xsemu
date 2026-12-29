import type { ShopAction, ShopAnswer, ShopCheck, ShopChoice, ShopItem, ShopKind, ShopSave, ShopView } from "./api";

export const KINDS: { id: ShopKind; one: string; many: string; none: string }[] = [
  { id: "mod", one: "Mod", many: "Mods", none: "No mods here yet" },
  { id: "menu", one: "Mod menu", many: "Mod menus", none: "No mod menus here yet" },
  { id: "save", one: "Saved game", many: "Saves", none: "No saves here yet" },
  { id: "preset", one: "Settings", many: "Settings", none: "No settings here yet" },
  { id: "controls", one: "Controls", many: "Controls", none: "No controls here yet" },
];
export const kindOf = (id: ShopKind) => KINDS.find((k) => k.id === id) ?? KINDS[0];
export const switchable = (kind: ShopKind) => kind === "mod" || kind === "menu";

export type Section = "all" | ShopKind;
export type Look = { section: Section; query: string; installed: boolean; liked: boolean; sort: "new" | "name" };
export const FIRST_LOOK: Look = { section: "all", query: "", installed: false, liked: false, sort: "new" };

const plain = (text: string) => text.normalize("NFKD").replace(/\p{M}/gu, "").toLowerCase();
const same = (text: string) => text;

function matching(items: ShopItem[], look: Look, say: (text: string) => string) {
  const asked = plain(look.query).split(/\s+/).filter(Boolean);
  return items.filter((item) => {
    if (look.installed && !item.installed) return false;
    if (look.liked && !item.liked) return false;
    if (!asked.length) return true;
    const { one, many } = kindOf(item.kind);
    const text = plain([item.name, item.by, item.text, item.about, one, many, say(one), say(many)].join(" "));
    return asked.every((word) => text.includes(word));
  });
}

export function pick(items: ShopItem[], look: Look, say = same): ShopItem[] {
  const byName = (a: ShopItem, b: ShopItem) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });
  return matching(items, look, say)
    .filter((item) => look.section === "all" || item.kind === look.section)
    .sort((a, b) => (look.sort === "new" && (b.added ?? "").localeCompare(a.added ?? "")) || byName(a, b));
}

export function count(items: ShopItem[], look: Look, say = same): Record<Section, number> {
  const out: Record<Section, number> = { all: 0, mod: 0, menu: 0, save: 0, preset: 0, controls: 0 };
  for (const item of matching(items, look, say)) {
    out.all++;
    out[item.kind]++;
  }
  return out;
}

export function sizeText(bytes: number) {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
  if (bytes >= 10 * 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

const PROJECTS = "https://github.com/";
export const projectPage = (item: ShopItem) => (item.page?.startsWith(PROJECTS) && item.page.length > PROJECTS.length ? item.page : null);

export function brings(item: ShopItem, items: ShopItem[]) {
  const have = (id: string) => items.some((i) => i.id === id && i.installed);
  const names = (list: { name: string }[]) => list.map((e) => e.name);
  const all = item.adds ?? [];
  return { adds: names(all.filter((e) => !have(e.id))), turns: names(all.filter((e) => have(e.id))) };
}

export function slotText(slot: string) {
  const numbers = slot.split(", ").map((s) => Number(/^Slot (\d+)$/.exec(s)?.[1]));
  if (numbers.length < 2 || numbers.some(Number.isNaN)) return slot;
  const runs: number[][] = [];
  for (const n of [...new Set(numbers)].sort((a, b) => a - b)) {
    const last = runs[runs.length - 1];
    if (last?.[last.length - 1] === n - 1) last.push(n);
    else runs.push([n]);
  }
  return `Slot ${runs.map((r) => (r.length > 2 ? `${r[0]}–${r[r.length - 1]}` : r.join(", "))).join(", ")}`;
}

export const loadFrom = (slot?: string | null) =>
  !slot ? "Load it from the game's menu." : slot.includes(", ") ? `Load them from the game's menu: ${slotText(slot)}.` : `Load it from the game's menu: ${slot}.`;

export const NEWEST = "When it starts, the game opens the newest save, even one you added here.";

export type SaveRow = { pick: string; title: string; auto: boolean; date: number };
export type SaveList = { rows: SaveRow[]; most: number; note: string };

export function saveList({ saves = [], clashes }: ShopCheck): SaveList {
  const rows = saves.map((s: ShopSave) => {
    const auto = /^autosave$|^SARC0015/i.test(s.from);
    return { pick: s.pick, title: (auto ? s.title.replace(/^\([^)]*\)\s*/, "") : s.title).trim() || s.from, auto, date: s.date };
  });
  const free = saves.filter((s) => s.to).length;
  const asks = !free || clashes.some((c) => c.kind === "save");
  const most = asks || free === rows.length ? rows.length : free;
  const note = !free ? "All your slots are in use. Leila asks you before it replaces one."
    : asks ? "Leila asks you before it replaces a save of yours."
    : most === rows.length ? "They go into empty slots. Your own saves stay as they are."
    : most === 1 ? "You have 1 empty slot, so you can pick one. Your own saves stay as they are."
    : `You have ${most} empty slots, so you can pick up to ${most}. Your own saves stay as they are.`;
  return { rows, most, note };
}

export const choosing = (ask: Ask) =>
  (ask.action === "install" || ask.action === "turnOn") && (ask.check.saves?.length ?? 0) > 1 && (!ask.picks || !ask.check.clashes.length);

export type Value = string | { say: string };
export type Line = { text: string; with?: Value[] };

export function parts(text: string): (string | number)[] {
  return text.split(/\{(\d+)\}/).map((part, i) => (i % 2 ? Number(part) : part)).filter((part) => part !== "");
}

export type Side = { label: Line; date?: number | null; fate: Line };
export type Block = { icon: "off" | "file" | "key" | "save" | "settings" | "controls"; line: Line; files?: string[]; now?: Side; next?: Side; note?: Line };
export type Way = { label: Line; hint?: string; choice: ShopChoice };
export type Ask = { id: string; name: string; kind: ShopKind; action: ShopAction; check: ShopCheck; sure?: "gone" | "mine"; picks?: string[] };
export type Warning = { title: string; blocks: Block[]; ways: Way[]; calm: string | null };

const KEPT = "Nothing of yours is deleted.";
const BACKUP = "Leila makes a backup first, whichever you pick.";

const REMOVED = {
  save: {
    title: "You played on with this save", line: "You played on in {0} since you added this save.",
    back: ["Put back what was there before", "Your old save comes back. If the slot was empty, it is empty again."], keep: ["Keep what I played on", "It stays in its slot. Saves from here that you did not play on are deleted."],
  },
  settings: {
    title: "You changed your settings since", line: "Your settings are not the same as when you added this.",
    back: ["Put my old settings back", "The settings from before you added this come back."], keep: ["Keep my settings as they are now", "Nothing changes in your game."],
  },
  controls: {
    title: "You changed your controls since", line: "Your controls are not the same as when you added this.",
    back: ["Put my old controls back", "The controls from before you added this come back."], keep: ["Keep my controls as they are now", "Nothing changes in your game."],
  },
} as const;

function needed(ask: Ask): Warning | null {
  const names = [...new Map(ask.check.clashes.filter((c) => c.withId && !["save", "settings", "controls"].includes(c.kind)).map((c) => [c.withId, c.withName ?? c.withId!])).values()];
  if (!names.length) return null;
  const gone = ask.action === "remove";
  return {
    title: names.length === 1 ? "Something else needs this" : "Other things need this",
    blocks: [{
      icon: "off",
      line: names.length === 1 ? { text: "{0} does not work without {1}.", with: [names[0], ask.name] } : { text: "These do not work without {0}.", with: [ask.name] },
      files: names.length === 1 ? undefined : names,
      note: { text: names.length === 1 ? "It is turned off too." : "They are turned off too." },
    }],
    ways: [{ label: { text: gone ? "Delete anyway" : "Turn off anyway" }, choice: "plain" }],
    calm: null,
  };
}

function removal(ask: Ask): Warning {
  const clash = ask.check.clashes.find((c) => c.kind === "save" || c.kind === "settings" || c.kind === "controls");
  const slots = ask.check.clashes.filter((c) => c.kind === "save").map((c) => c.what).join(", ");
  if (clash) {
    const t = REMOVED[clash.kind as keyof typeof REMOVED];
    return {
      title: t.title,
      blocks: [{ icon: clash.kind as "save", line: { text: t.line, with: clash.kind === "save" ? [{ say: slotText(slots) }] : [] } }],
      ways: [
        { label: { text: t.back[0] }, hint: t.back[1], choice: "back" },
        { label: { text: t.keep[0] }, hint: t.keep[1], choice: "keep" },
      ],
      calm: BACKUP,
    };
  }
  return {
    title: "Delete it for good?",
    blocks: [{ icon: "file", line: { text: "This deletes {0} from Leila.", with: [ask.name] }, note: { text: ask.sure === "mine"
      ? "Only Leila's own copy goes. The file you added it from stays where it is."
      : "It is no longer in the Workshop, so you could not download it again." } }],
    ways: [{ label: { text: "Delete" }, choice: "plain" }],
    calm: null,
  };
}

export function warning(ask: Ask): Warning {
  if (ask.action === "remove" || ask.action === "turnOff") {
    const others = needed(ask);
    if (others || ask.action === "remove") return others ?? removal(ask);
  }
  const { clashes } = ask.check;
  const own = clashes.filter((c) => c.blocked && !c.withId);
  const wrong = clashes.find((c) => c.blocked && c.withId);
  if (wrong && !own.length) {
    return {
      title: "This cannot be added right now",
      blocks: [{
        icon: "file",
        line: { text: "It needs {0}, but both have a different file with the same name, {1}.", with: [wrong.withName ?? wrong.withId!, wrong.what] },
        note: { text: "This is a mistake in the Workshop, not on your PC." },
      }],
      ways: [],
      calm: "Nothing was changed.",
    };
  }
  if (own.length) {
    return {
      title: "Your own file is in the way",
      blocks: [{
        icon: "file",
        line: own.length === 1 ? { text: "You have your own file with this name, {0}.", with: [own[0].what] } : { text: "You have your own files with these names." },
        files: own.length === 1 ? undefined : own.map((c) => c.what),
        note: { text: "Leila never replaces or deletes files you added yourself. To use {0}, take yours out of Leila's folder first.", with: [ask.name] },
      }],
      ways: [],
      calm: "Nothing was changed.",
    };
  }

  const blocks: Block[] = [];
  const others = new Map<string, typeof clashes>();
  for (const c of clashes) if (c.withId) others.set(c.withId, [...(others.get(c.withId) ?? []), c]);
  const off: string[] = [];
  let swaps = 0;
  for (const [id, list] of others) {
    const name = list[0].withName ?? id;
    const hard = list.filter((c) => !c.soft);
    if (!hard.length) {
      const key = list.find((c) => c.kind === "key");
      if (key) blocks.push({ icon: "key", line: { text: "{0} opens with the same key, {1}.", with: [name, key.what] }, note: { text: "Both stay on. The key may open both at once." } });
      if (list.some((c) => c.kind !== "key")) blocks.push({ icon: "file", line: { text: "{0} does not work well together with this one.", with: [name] }, note: { text: "Both stay as they are." } });
      continue;
    }
    off.push(name);
    const { kind, what } = hard[0];
    if (hard.every((c) => c.kind === kind) && (kind === "save" || kind === "settings" || kind === "controls")) {
      swaps++;
      blocks.push({
        icon: kind,
        line: kind === "save" ? { text: "{0} is in {1} now.", with: [name, { say: slotText(hard.map((c) => c.what).join(", ")) }] }
          : { text: kind === "settings" ? "The settings you use now are from {0}." : "The controls you use now are from {0}.", with: [name] },
        now: { label: { text: "{0}", with: [name] }, fate: { text: "Is no longer used, but not deleted" } },
        next: { label: { text: "{0}", with: [ask.name] }, fate: { text: "Is used instead" } },
      });
      continue;
    }
    const files = [...new Set(hard.filter((c) => c.kind === "file").map((c) => c.what))];
    blocks.push({
      icon: "off",
      line: hard.every((c) => c.kind === "needs") ? { text: "{0} does not work without {1}.", with: [name, what] }
        : !files.length ? { text: "{0} does not work together with this one.", with: [name] }
        : files.length === 1 ? { text: "{0} uses the same file, {1}.", with: [name, files[0]] }
        : { text: "{0} uses {1} of the same files.", with: [name, String(files.length)] },
      files: files.length > 1 ? files : undefined,
      now: { label: { text: "{0}", with: [name] }, fate: { text: "Is turned off, not deleted" } },
      next: { label: { text: "{0}", with: [ask.name] }, fate: { text: "Is turned on" } },
    });
  }
  const saves = clashes.filter((c) => c.kind === "save" && !c.withId);
  for (const c of saves) {
    blocks.push({
      icon: "save",
      line: { text: "You already have a save in {0}.", with: [{ say: c.what }] },
      now: { label: { text: "Your save" }, date: c.mine, fate: { text: "Is kept safe, with a backup" } },
      next: { label: { text: "The new save" }, date: c.theirs, fate: { text: "Goes into {0}", with: [{ say: c.what }] } },
      note: { text: "Delete the new one here later, and yours comes back." },
    });
  }
  const settings = clashes.some((c) => c.kind === "settings" && !c.withId);
  const controls = clashes.some((c) => c.kind === "controls" && !c.withId);
  if (settings) {
    blocks.push({
      icon: "settings", line: { text: "This changes the settings you use now." },
      now: { label: { text: "Your settings" }, fate: { text: "Are kept safe" } },
      next: { label: { text: "The new settings" }, fate: { text: "Are used from the next start" } },
      note: { text: "Delete the new ones here later, and yours come back." },
    });
  }
  if (controls) {
    blocks.push({
      icon: "controls", line: { text: "This changes the controls you use now." },
      now: { label: { text: "Your controls" }, fate: { text: "Are kept safe" } },
      next: { label: { text: "The new controls" }, fate: { text: "Are used from the next start" } },
      note: { text: "Delete the new ones here later, and yours come back." },
    });
  }
  const keys = [...new Set(clashes.filter((c) => c.kind === "key" && !c.withId).map((c) => c.what))];
  for (const key of keys) blocks.push({ icon: "key", line: { text: "Leila itself also uses the key {0}.", with: [key] }, note: { text: "Both stay on. The key may open both at once." } });

  const go: Line = off.length === 1 && swaps ? { text: "Use this instead of {0}", with: [off[0]] }
    : off.length && swaps === off.length ? { text: "Use this instead" }
    : off.length === 1 ? { text: "Turn off {0} and use this", with: [off[0]] }
    : off.length ? { text: "Turn off {0} others and use this", with: [String(off.length)] }
    : saves.length ? { text: "Use the new save, keep mine safe" }
    : settings ? { text: "Use the new settings" }
    : controls ? { text: "Use the new controls" }
    : ask.action === "turnOn" ? { text: "Turn on anyway" } : { text: "Download anyway" };
  const title = off.length === 1 ? "These two cannot be used at the same time"
    : off.length ? "Some of yours cannot be used with this"
    : saves.length === 1 ? `Replace your save in ${saves[0].what}?`
    : saves.length ? "Replace your saves?"
    : settings ? "Change your settings?"
    : controls ? "Change your controls?"
    : clashes.some((c) => c.kind !== "key") ? "These two may not work well together"
    : "The same key opens two things";
  return { title, blocks, ways: [{ label: go, choice: "plain" }], calm: KEPT };
}

export type Work = { doing: "add" | "turn" | "remove"; got: number; total: number; stopping?: boolean };
export type Shop = {
  view: ShopView | null;
  loading: boolean;
  error: string;
  work: Record<string, Work>;
  asks: Ask[];
};
export type ShopCalls = {
  state: (refresh: boolean) => Promise<ShopView>;
  install: (id: string, accept: string, picks?: string[]) => Promise<ShopAnswer>;
  stop: (id: string) => Promise<void>;
  turn: (id: string, on: boolean, accept: string) => Promise<ShopAnswer>;
  remove: (id: string, choice: ShopChoice, accept: string) => Promise<ShopAnswer>;
  like: (id: string, on: boolean) => Promise<ShopView>;
  addFile: (path: string) => Promise<ShopAnswer & { id?: string }>;
};

type Told = { notice: (text: string) => void; problem: (text: string) => void; before?: () => Promise<unknown>; changed?: () => void };

export const OWN_FILE = "+file";

const added = (kind: ShopKind, slot?: string) =>
  kind === "save" ? `Done. ${loadFrom(slot)}`
    : switchable(kind) ? "Added and turned on. It starts with the game."
    : kind === "preset" ? "Done. The new settings are used from the next start."
    : "Done. The new controls are used from the next start.";

export function createShop(calls: ShopCalls) {
  let now: Shop = { view: null, loading: false, error: "", work: {}, asks: [] };
  let tell: Told = { notice: () => {}, problem: () => {} };
  let turn = 0;
  let asked = false;
  const watching = new Set<() => void>();
  const set = (next: Partial<Shop>) => {
    now = { ...now, ...next };
    watching.forEach((f) => f());
  };
  const show = (view: ShopView) => {
    turn++;
    set({ view, error: "" });
  };
  const find = (id: string) => now.view?.items.find((item) => item.id === id);
  const done = (id: string) => {
    const { [id]: _, ...work } = now.work;
    set({ work });
  };
  const working = (id: string): Work | undefined => now.work[id];
  const quiet = () => void calls.state(false).then(show, () => {});

  const run = async (key: string, doing: Work["doing"], job: () => Promise<void>) => {
    if (working(key)) return;
    set({ work: { ...now.work, [key]: { doing, got: 0, total: 0 } } });
    try {
      if (tell.before) await tell.before().catch(() => {});
      if (working(key)?.stopping) return;
      await job();
    } catch (e) {
      if (!working(key)?.stopping) tell.problem(String(e));
      quiet();
    } finally {
      done(key);
      tell.changed?.();
    }
  };
  const settle = (answer: ShopAnswer, ask: Omit<Ask, "check">, said: string) => {
    if (answer.done) {
      show(answer.view);
      if (said) tell.notice(said);
    } else set({ asks: [...now.asks.filter((a) => a.id !== ask.id), { ...ask, check: answer.check }] });
  };
  const about = (id: string, name = "") => {
    const item = find(id);
    return { id, name: item?.name ?? name, kind: item?.kind ?? ("mod" as ShopKind) };
  };

  const install = (id: string, accept = "", known: Partial<Ask> = {}, picks?: string[]) => run(id, "add", async () => {
    const what = { ...about(id, known.name), ...(known.kind && !find(id) ? { kind: known.kind } : {}) };
    const before = find(id)?.installed;
    const slots = known.check?.clashes.filter((c) => c.kind === "save") ?? [];
    const answer = await calls.install(id, accept, picks);
    const slot = (answer.done && answer.view.items.find((i) => i.id === id)?.slot) || (slots.length === 1 ? slots[0].what : undefined);
    settle(answer, { ...what, action: "install", picks }, before?.update ? "Updated." : added(what.kind, slot));
  });
  const turnOn = (id: string, on: boolean, accept = "") => run(id, "turn", async () => {
    const what = about(id);
    const answer = await calls.turn(id, on, accept);
    const slot = answer.done ? answer.view.items.find((i) => i.id === id)?.slot ?? undefined : undefined;
    settle(answer, { ...what, action: on ? "turnOn" : "turnOff" }, on && !switchable(what.kind) ? added(what.kind, slot) : "");
  });
  const drop = (id: string, choice: ShopChoice, accept: string) => run(id, "remove", async () => {
    const what = about(id);
    const off = !find(id)?.installed?.on;
    settle(await calls.remove(id, choice, accept), { ...what, action: "remove" },
      off || switchable(what.kind) || (what.kind === "save" && choice !== "keep") ? "Deleted." : choice === "keep" ? "Deleted here. What you use now stays." : "Deleted. What you had before is back.");
  });

  return {
    now: () => now,
    watch: (f: () => void) => {
      watching.add(f);
      return () => void watching.delete(f);
    },
    tell: (next: Told) => { tell = next; },
    async load(refresh: boolean) {
      if (now.loading) return;
      set({ loading: true, error: "" });
      const read = async (fresh: boolean) => {
        const before = turn;
        const view = await calls.state(fresh);
        show(before === turn ? view : await calls.state(false));
      };
      try {
        await read(false).catch(() => {});
        if (refresh || !asked || !now.view?.checked) await read(true);
        asked = true;
      } catch (e) {
        if (now.view) tell.problem(String(e));
        else set({ error: String(e) });
      } finally {
        set({ loading: false });
      }
    },
    progress({ id, got, total }: { id: string; got: number; total: number }) {
      const work = now.work[id];
      if (work) set({ work: { ...now.work, [id]: { ...work, got, total } } });
    },
    install: (id: string) => install(id),
    stop(id: string) {
      const work = now.work[id];
      if (!work || work.stopping) return;
      set({ work: { ...now.work, [id]: { ...work, stopping: true } } });
      void calls.stop(id).catch((e) => tell.problem(String(e)));
    },
    turn: (id: string, on: boolean) => turnOn(id, on),
    remove(id: string) {
      const item = find(id);
      const sure = item?.source === "mine" ? "mine" : item?.gone ? "gone" : undefined;
      if (sure) set({ asks: [...now.asks.filter((a) => a.id !== id), { ...about(id), action: "remove", sure, check: { clashes: [], accept: "" } }] });
      else return drop(id, "plain", "");
    },
    async like(id: string, on: boolean) {
      try {
        show(await calls.like(id, on));
      } catch (e) {
        tell.problem(String(e));
      }
    },
    addFile: (path: string) => run(OWN_FILE, "add", async () => {
      const name = path.split(/[\\/]/).pop() ?? path;
      const old = new Set(now.view?.items.map((i) => i.id));
      const answer = await calls.addFile(path);
      const fresh = answer.done ? answer.view.items.find((i) => !old.has(i.id)) : undefined;
      const kind = fresh?.kind ?? (!answer.done && (answer.check.saves?.length || answer.check.clashes.some((c) => c.kind === "save")) ? "save" : "mod");
      settle(answer, { id: answer.id ?? "", name, kind, action: "install" }, added(kind, fresh?.slot ?? undefined));
    }),
    choose(ask: Ask, picks: string[]) {
      set({ asks: now.asks.filter((a) => a !== ask) });
      return install(ask.id, ask.check.clashes.length ? "" : ask.check.accept, ask, picks);
    },
    answer(ask: Ask, choice: ShopChoice | null) {
      set({ asks: now.asks.filter((a) => a !== ask) });
      if (!choice) return;
      const { accept } = ask.check;
      if (ask.action === "install") return install(ask.id, accept, ask, ask.picks);
      if (ask.action === "turnOn") return turnOn(ask.id, true, accept);
      if (ask.action === "turnOff") return turnOn(ask.id, false, accept);
      return drop(ask.id, choice, accept);
    },
  };
}
export type ShopStore = ReturnType<typeof createShop>;
