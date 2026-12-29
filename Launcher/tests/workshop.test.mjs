import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { createServer } from "vite";

globalThis.document ??= { documentElement: {} };

let server, lib, words;
before(async () => {
  server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, ws: false }, appType: "custom", optimizeDeps: { noDiscovery: true }, logLevel: "error" });
  lib = await server.ssrLoadModule("/src/lib/workshop.ts");
  words = await server.ssrLoadModule("/src/text/say.ts");
});
after(() => server?.close());

const item = (id, more = {}) => ({
  id, kind: "mod", name: id, by: "someone", text: "", about: "", use: null, key: null, pictures: 0, size: 1000, version: "1", added: "2026-12-01",
  changes: null, gameOk: true, source: "workshop", installed: null, liked: false, gone: false, ...more,
});
const clash = (kind, more = {}) => ({ kind, soft: kind === "key", blocked: false, what: "a.asi", withId: null, withName: null, mine: null, theirs: null, ...more });
const ask = (clashes, more = {}) => ({ id: "new", name: "New one", kind: "mod", action: "install", check: { clashes, accept: "x" }, ...more });
const read = (line) => lib.parts(line.text).map((p) => (typeof p === "string" ? p : typeof line.with[p] === "string" ? line.with[p] : line.with[p].say)).join("");
const look = (more) => ({ ...lib.FIRST_LOOK, ...more });
const ids = (list) => list.map((i) => i.id);
const view = (...items) => ({ items, offline: false, empty: !items.length, checked: 0, note: null });

const LIST = [
  item("b2", { name: "Bridge 2", added: "2026-12-03" }),
  item("b10", { name: "Bridge 10", added: "2026-12-03", liked: true }),
  item("cafe", { name: "Café", kind: "menu", added: "2026-12-05", installed: { version: "1", on: true, update: false, date: 1 } }),
  item("own", { name: "Alpha", kind: "save", added: "", about: "All missions done" }),
];

test("newest first, then by name, with numbers in order", () => {
  assert.deepEqual(ids(lib.pick(LIST, look())), ["cafe", "b2", "b10", "own"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ sort: "name" }))), ["own", "b2", "b10", "cafe"]);
});

test("search, sections and filters work together", () => {
  assert.deepEqual(ids(lib.pick(LIST, look({ query: "cafe" }))), ["cafe"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ query: "  missions DONE " }))), ["own"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ query: "mod menu" }))), ["cafe"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ query: "spielstand" }), (t) => (t === "Saved game" ? "Spielstand" : t))), ["own"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ section: "mod", liked: true }))), ["b10"]);
  assert.deepEqual(ids(lib.pick(LIST, look({ installed: true }))), ["cafe"]);
  assert.deepEqual(lib.count(LIST, look({ section: "save", query: "bridge" })), { all: 2, mod: 2, menu: 0, save: 0, preset: 0, controls: 0 });
});

test("sizes are short", () => {
  assert.deepEqual([10, 300 * 1024, 1.5 * 1024 ** 2, 48.4 * 1024 ** 2, 1.25 * 1024 ** 3].map(lib.sizeText), ["1 KB", "300 KB", "1.5 MB", "48 MB", "1.3 GB"]);
});

test("a file of the player blocks and offers no way on", () => {
  const w = lib.warning(ask([clash("file", { blocked: true }), clash("file", { withId: "o", withName: "Other" })]));
  assert.equal(w.ways.length, 0);
  assert.equal(w.blocks.length, 1);
  assert.match(read(w.blocks[0].line), /a\.asi/);
});

test("another item is named, turned off and never called deleted", () => {
  const other = { withId: "o", withName: "Other" };
  const w = lib.warning(ask([clash("file", { ...other, what: "x.ini" }), clash("file", { ...other, what: "y.asi" }), clash("said", other)]));
  assert.equal(w.blocks.length, 1);
  assert.equal(read(w.blocks[0].line), "Other uses 2 of the same files.");
  assert.deepEqual(w.blocks[0].files, ["x.ini", "y.asi"]);
  assert.equal(read(w.blocks[0].now.fate), "Is turned off, not deleted");
  assert.equal(read(w.ways[0].label), "Turn off Other and use this");
  const two = lib.warning(ask([clash("said", other), clash("said", { withId: "p", withName: "P" })]));
  assert.equal(read(two.ways[0].label), "Turn off 2 others and use this");
});

test("the same key is only a note", () => {
  const w = lib.warning(ask([clash("key", { what: "F4" }), clash("key", { what: "Insert", withId: "o", withName: "Other" })]));
  assert.equal(read(w.ways[0].label), "Download anyway");
  assert.ok(w.blocks.every((b) => !b.now && /Both stay on/.test(b.note.text)));
  assert.equal(read(lib.warning(ask([clash("key")], { action: "turnOn" })).ways[0].label), "Turn on anyway");
});

test("a save names the slot and both dates", () => {
  const w = lib.warning(ask([clash("save", { what: "Slot 3", mine: 100, theirs: 200 })], { kind: "save" }));
  assert.equal(w.title, "Replace your save in Slot 3?");
  assert.deepEqual([w.blocks[0].now.date, w.blocks[0].next.date], [100, 200]);
  assert.match(read(w.blocks[0].now.fate), /kept safe/);
});

test("deleting something used since asks which one to keep", () => {
  for (const kind of ["save", "settings", "controls"]) {
    const w = lib.warning(ask([clash(kind, { what: "Slot 3" })], { action: "remove" }));
    assert.deepEqual(w.ways.map((x) => x.choice), ["back", "keep"], kind);
  }
  assert.deepEqual(lib.warning(ask([], { action: "remove", sure: "mine" })).ways.map((x) => x.choice), ["plain"]);
});

test("names from the list are never translated", () => {
  words.putTable("de", { "{0} uses the same file, {1}.": "{0} nutzt dieselbe Datei, {1}.", Settings: "Einstellungen" });
  const { line } = lib.warning(ask([clash("file", { withId: "o", withName: "Settings" })])).blocks[0];
  assert.equal(read({ ...line, text: words.say(line.text) }), "Settings nutzt dieselbe Datei, a.asi.");
  words.putTable("en", {});
});

const makeShop = (calls) => {
  const said = [];
  const shop = lib.createShop({ state: async () => view(item("a")), ...calls });
  shop.tell({ notice: (t) => said.push(t), problem: (t) => said.push(`! ${t}`) });
  return { shop, said };
};

test("one click adds it when nothing clashes", async () => {
  const { shop, said } = makeShop({ install: async (id, accept) => (assert.equal(accept, ""), { done: true, view: view(item(id, { installed: { on: true } })) }) });
  await shop.load(false);
  await shop.install("a");
  assert.ok(shop.now().view.items[0].installed);
  assert.deepEqual([shop.now().work, shop.now().asks.length, said.length], [{}, 0, 1]);
});

test("a clash asks first, goes on only with a yes, and asks again when it changed", async () => {
  const got = [];
  const { shop } = makeShop({ install: async (_, accept) => {
    got.push(accept);
    return accept === "2" ? { done: true, view: view() } : { done: false, check: { clashes: [clash("said", { withId: "o" })], accept: String(got.length) } };
  } });
  await shop.load(false);
  await shop.install("a");
  await shop.answer(shop.now().asks[0], null);
  assert.deepEqual([got, shop.now().asks.length], [[""], 0]);
  await shop.install("a");
  await shop.answer(shop.now().asks[0], "plain");
  assert.deepEqual([got, shop.now().asks.length], [["", "", "2"], 0]);
});

test("stopping a download is not an error, a failure is", async () => {
  let fail;
  const { shop, said } = makeShop({ install: () => new Promise((_, no) => { fail = no; }), stop: async () => fail("Stopped") });
  await shop.load(false);
  const first = shop.install("a");
  shop.progress({ id: "a", got: 5, total: 10 });
  assert.equal(shop.now().work.a.got, 5);
  shop.stop("a");
  await first;
  assert.deepEqual([said, shop.now().work], [[], {}]);
  const second = shop.install("a");
  fail("The file is damaged.");
  await second;
  assert.deepEqual(said, ["! The file is damaged."]);
});

test("a file of your own is deleted only after a yes", async () => {
  const got = [];
  const { shop } = makeShop({ state: async () => view(item("mine-a", { source: "mine" })), remove: async (id, choice, accept) => (got.push([id, choice, accept]), { done: true, view: view() }) });
  await shop.load(false);
  await shop.remove("mine-a");
  assert.deepEqual(got, []);
  await shop.answer(shop.now().asks[0], "plain");
  assert.deepEqual(got, [["mine-a", "plain", ""]]);
});

test("a slow refresh never brings back an older list", async () => {
  let slow, state = view(item("a"));
  const { shop } = makeShop({
    state: (refresh) => (refresh ? new Promise((yes) => { const old = state; slow = () => yes(old); }) : Promise.resolve(state)),
    install: async () => ({ done: true, view: (state = view(item("a", { installed: { on: true } }))) }),
  });
  const loading = shop.load(true);
  await new Promise((r) => setTimeout(r, 5));
  await shop.install("a");
  slow();
  await loading;
  assert.ok(shop.now().view.items[0].installed);
});

const pack = (n, free, more = {}) => ({ clashes: [], accept: "s", saves: Array.from({ length: n }, (_, i) => ({ pick: `P${i}`, title: `Save ${i}`, from: `Slot ${i + 1}`, to: i < free ? `Slot ${i + 1}` : null, date: 100 + i })), ...more });

test("the list of saves says how many fit", () => {
  assert.deepEqual([lib.saveList(pack(3, 3)).most, lib.saveList(pack(16, 15)).most, lib.saveList(pack(8, 1)).most], [3, 15, 1]);
  assert.match(lib.saveList(pack(16, 7)).note, /7 empty slots/);
  const full = lib.saveList(pack(4, 0));
  assert.equal(full.most, 4);
  assert.match(full.note, /asks you before/);
  const fixed = lib.saveList(pack(2, 2, { clashes: [clash("save", { what: "Slot 1" })] }));
  assert.equal(fixed.most, 2);
  assert.match(fixed.note, /asks you before/);
  const [auto, bare] = lib.saveList({ clashes: [], accept: "", saves: [{ pick: "a", title: "(Autosave) Moses", from: "Autosave", to: "Slot 2", date: 1 }, { pick: "b", title: " ", from: "Slot 4", to: "Slot 3", date: 1 }] }).rows;
  assert.deepEqual([auto.title, auto.auto, bare.title], ["Moses", true, "Slot 4"]);
});

test("a pack of saves asks which ones, then adds only those", async () => {
  const got = [];
  const { shop, said } = makeShop({
    state: async () => view(item("a", { kind: "save" })),
    install: async (id, accept, picks) => {
      got.push([accept, picks]);
      return picks ? { done: true, view: view(item(id, { kind: "save", slot: "Slot 4, Slot 5, Slot 6, Slot 9", installed: { on: true } })) } : { done: false, check: pack(16, 9) };
    },
  });
  await shop.load(false);
  await shop.install("a");
  const [question] = shop.now().asks;
  assert.ok(lib.choosing(question));
  await shop.choose(question, ["P2", "P5"]);
  assert.deepEqual(got, [["", undefined], ["s", ["P2", "P5"]]]);
  assert.deepEqual([shop.now().asks, said], [[], ["Done. Load them from the game's menu: Slot 4–6, 9."]]);
});

test("with no free slot the picks are kept through the warning, and no clash goes unseen", async () => {
  const got = [];
  const clashes = [clash("save", { what: "Slot 1" })];
  const { shop } = makeShop({
    state: async () => view(item("a", { kind: "save" })),
    install: async (_, accept, picks) => (got.push([accept, picks]), accept === "c" && picks ? { done: true, view: view() } : { done: false, check: pack(2, 0, { clashes, accept: "c" }) }),
  });
  await shop.load(false);
  await shop.install("a");
  await shop.choose(shop.now().asks[0], ["P1"]);
  const [question] = shop.now().asks;
  assert.ok(!lib.choosing(question));
  assert.equal(lib.warning(question).title, "Replace your save in Slot 1?");
  await shop.answer(question, "plain");
  assert.deepEqual(got, [["", undefined], ["", ["P1"]], ["c", ["P1"]]]);
});

test("one save, or picks that no longer fit, ask the right way", () => {
  assert.ok(!lib.choosing(ask([], { check: pack(1, 1) })));
  assert.ok(lib.choosing(ask([], { check: pack(5, 1), picks: ["P1", "P2"] })));
  assert.ok(!lib.choosing(ask([], { action: "remove", check: pack(5, 5) })));
});

test("slots are named shortly, and in the player's language", () => {
  assert.deepEqual(["Slot 3", "Slot 4, Slot 5", "Slot 2, Slot 1, Slot 3, Slot 8", "Slot 3, Autosave"].map(lib.slotText), ["Slot 3", "Slot 4, 5", "Slot 1–3, 8", "Slot 3, Autosave"]);
  words.putTable("de", { "Slot {0}": "Platz {0}", "Load them from the game's menu": "Lade sie im Menü des Spiels" });
  assert.equal(words.say(lib.loadFrom("Slot 4, Slot 5")), "Lade sie im Menü des Spiels: Platz 4, 5.");
  words.putTable("en", {});
});

test("what comes along is named, and what is only turned on is said so", () => {
  const list = [item("menu", { adds: [{ id: "base", name: "Base" }, { id: "extra", name: "Extra" }] }), item("base", { installed: { on: false } }), item("extra")];
  assert.deepEqual(lib.brings(list[0], list), { adds: ["Extra"], turns: ["Base"] });
  assert.deepEqual(lib.brings(item("plain"), list), { adds: [], turns: [] });
});

test("the options are saved before a change and read again after it", async () => {
  const got = [];
  const { shop } = makeShop({
    install: async () => (got.push("install"), { done: true, view: view(item("a", { kind: "preset", installed: { on: true } })) }),
    remove: async () => { got.push("remove"); throw "full"; },
  });
  shop.tell({ notice: () => {}, problem: () => {}, before: async () => { await 0; got.push("saved"); }, changed: () => got.push("read") });
  await shop.load(false);
  await shop.install("a");
  await shop.remove("a");
  assert.deepEqual(got, ["saved", "install", "read", "saved", "remove", "read"]);
});

test("a stop that comes before the download starts is kept", async () => {
  const { shop, said } = makeShop({ install: async () => assert.fail("not wanted any more"), stop: async () => {} });
  let saved;
  shop.tell({ notice: (t) => said.push(t), problem: (t) => said.push(t), before: () => new Promise((yes) => { saved = yes; }) });
  await shop.load(false);
  const first = shop.install("a");
  shop.stop("a");
  saved();
  await first;
  assert.deepEqual([said, shop.now().work], [[], {}]);
});

test("something another one replaced is used again, and deleting it promises nothing", async () => {
  const off = { version: "1", on: false, update: false, date: 1 };
  const { shop, said } = makeShop({
    state: async () => view(item("a", { kind: "save", installed: off }), item("b", { kind: "preset", installed: off }), item("c", { kind: "preset", installed: { ...off, on: true } })),
    turn: async (id, on) => (assert.ok(on), { done: true, view: view(item(id, { kind: "save", slot: "Slot 2", installed: { ...off, on: true } }), item("b", { kind: "preset", installed: off }), item("c", { kind: "preset", installed: { ...off, on: true } })) }),
    remove: async (id) => ({ done: true, view: view(...shop.now().view.items.filter((i) => i.id !== id)) }),
  });
  await shop.load(false);
  await shop.turn("a", true);
  await shop.remove("b");
  await shop.remove("c");
  assert.deepEqual(said, ["Done. Load it from the game's menu: Slot 2.", "Deleted.", "Deleted. What you had before is back."]);
});

test("a soft word against another one is not called a key", () => {
  const other = { withId: "o", withName: "Other", soft: true };
  const w = lib.warning(ask([clash("said", { ...other, what: "Other" })]));
  assert.equal(read(w.blocks[0].line), "Other does not work well together with this one.");
  assert.deepEqual([w.title, w.blocks[0].now, read(w.ways[0].label)], ["These two may not work well together", undefined, "Download anyway"]);
  assert.deepEqual(lib.warning(ask([clash("said", other), clash("key", { ...other, what: "F6" })])).blocks.map((b) => b.icon), ["key", "file"]);
});

test("the list is read again each time the tab opens", async () => {
  let now = { ...view(item("a", { installed: { on: true } })), checked: 5 };
  const asked = [];
  const { shop } = makeShop({ state: async (refresh) => (asked.push(refresh), now) });
  await shop.load(false);
  now = { ...view(item("a")), checked: 5 };
  await shop.load(false);
  assert.equal(shop.now().view.items[0].installed, null);
  assert.deepEqual(asked, [false, true, false]);
});

test("turning off or deleting what others need names them", async () => {
  const needs = [clash("needs", { withId: "m", withName: "Menu" })];
  const w = lib.warning(ask(needs, { action: "remove" }));
  assert.equal(read(w.blocks[0].line), "Menu does not work without New one.");
  assert.equal(read(w.ways[0].label), "Delete anyway");
  assert.deepEqual(lib.warning(ask([...needs, clash("needs", { withId: "n", withName: "N" })], { action: "turnOff" })).blocks[0].files, ["Menu", "N"]);
  const got = [];
  const { shop } = makeShop({ turn: async (id, on, accept) => (got.push([id, on, accept]), accept ? { done: true, view: view() } : { done: false, check: { clashes: needs, accept: "n" } }) });
  await shop.load(false);
  await shop.turn("a", false);
  await shop.answer(shop.now().asks[0], "plain");
  assert.deepEqual(got, [["a", false, ""], ["a", false, "n"]]);
});

test("only a project page on GitHub is opened", () => {
  const page = (p) => lib.projectPage(item("a", { page: p }));
  assert.equal(page("https://github.com/a/b"), "https://github.com/a/b");
  assert.deepEqual(["http://github.com/a", "https://github.com.evil.example/a", "https://github.com/", "javascript:alert(1)", null, undefined].map(page), [null, null, null, null, null, null]);
});
