import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const root = fileURLToPath(new URL("..", import.meta.url));
const read = (file) => readFileSync(path.join(root, file), "utf8");
const switches = JSON.parse(read("src-tauri/fixes.json")).map((f) => ({ switch: f.switch }));
const presets = [...read("src-tauri/src/presets.rs").matchAll(/Preset \{\s*id: "([^"]+)",\s*name: "([^"]+)",\s*group: "[^"]+",\s*description: "([^"]+)",\s*gives_up: "([^"]*)",\s*for_whom: "([^"]*)"/g)]
  .map(([, id, name, description, givesUp, forWhom]) => ({ id, name, description, givesUp, forWhom }));

let server, lib, entries, index, menu, picture, fixes, help, issues, pages;

before(async () => {
  server = await createServer({ root, logLevel: "error", server: { middlewareMode: true, watch: null }, appType: "custom", optimizeDeps: { noDiscovery: true, include: [] }, cacheDir: path.join(tmpdir(), "leila-search-test") });
  const load = (file) => server.ssrLoadModule(`/src/lib/${file}.ts`);
  lib = await load("search");
  menu = (await load("menu-rows")).MENU_ROWS;
  picture = await load("graphics");
  fixes = (await load("fixes")).FIX_GROUPS;
  help = (await load("help")).HELP;
  issues = (await load("issues")).ISSUES;
  pages = (await load("pages")).SETTING_TABS;
  entries = lib.buildIndex({ presets, fixes: switches, gpu: null });
  index = lib.prepare(entries);
});
after(() => server?.close());

const first = (query) => lib.search(index, query).entries[0];
const same = (a, b) => lib.placeOf(a) === lib.placeOf(b);

test("everything is found first by its own name", () => {
  const wrong = entries.filter((e) => !same(first(e.title).target, e.target) && first(e.title).title !== e.title);
  assert.deepEqual(wrong.map((e) => `${e.kind} ${e.title} -> ${first(e.title).title}`), []);
});

test("every row, fix, preset, answer, issue and page is in the search", () => {
  const titles = new Set(entries.map((e) => e.title));
  const own = Object.values(JSON.parse(read("src/lib/option-rows.json")));
  const rows = [...menu, ...picture.PICTURE_GROUPS.flatMap((g) => g.rows)].map((r) => r.title);
  const listed = [...fixes.flatMap((g) => Object.values(g.fixes)), ...help, ...issues].map((x) => x.title);
  const jumps = [...read("src/lib/new-rows.ts").matchAll(/row: "([^"]+)"/g)].map((m) => m[1]);
  assert.ok(presets.length > 10);
  const missing = [...own, ...rows, ...listed, ...jumps, ...presets.map((p) => p.name), ...pages.map((p) => p.name)].filter((t) => !titles.has(t));
  assert.deepEqual(missing, []);
  const written = [...read("src/screens/Settings.tsx").matchAll(/<(?:Row|Toggle)\s+title="([^"]+)"/g)].map((m) => m[1]);
  assert.ok(written.length > 40);
  assert.deepEqual(written.filter((t) => !titles.has(t)), []);
});

test("a setting leads to the tab that draws it", () => {
  const of = (title) => entries.find((e) => e.title === title && e.kind === "Setting").target;
  for (const [title, tab] of [["HDR", "display"], ["Lens flares", "graphics"], ["Mirrors", "graphics"], ["DLSS 5 strength", "upscale"], ["VRAM limit", "performance"], ["DualSense light bar", "input"], ["Saves", "share"], ["Foveated rendering (softer screen edges)", "enhancements"], ["Reset launcher options", "engine"]]) {
    assert.equal(of(title).tab, tab, title);
  }
  const jumps = [...read("src/lib/new-rows.ts").matchAll(/row: "([^"]+)", tab: "([^"]+)"/g)];
  for (const [, row, tab] of jumps) assert.equal(of(row).tab, tab, row);
  for (const e of entries) if (e.target.to === "settings") assert.ok(pages.some((p) => p.id === e.target.tab), e.title);
});

test("hidden words belong to something", () => {
  const known = new Set([...entries.map((e) => e.title), ...help.map((h) => `help:${h.id}`), ...issues.map((i) => `issue:${i.id}`)]);
  assert.deepEqual(Object.keys(JSON.parse(read("src/lib/words.json"))).filter((k) => !known.has(k)), []);
});

const PLAYER_WORDS = {
  "xess": ["Upscaler", "Frame generation"],
  "4x": ["Added frames", "FSR 4x (experimental)"],
  "3x": ["Added frames"],
  "mfg": ["Added frames", "MFG Unlocker"],
  "frame gen": ["Frame generation"],
  "framegen": ["Frame generation"],
  "fake frames": ["Frame generation"],
  "fps limit": ["Frame rate limit"],
  "fps cap": ["Frame rate limit"],
  "60 fps": ["Frame rate limit"],
  "limit fps to 30": ["Frame rate limit"],
  "vsync": ["Screen refreshes for each frame", "Frame rate limit", "Tearing in fullscreen"],
  "v-sync": ["Screen refreshes for each frame", "Frame rate limit", "Tearing in fullscreen"],
  "tearing": ["Tearing in fullscreen"],
  "blurry": ["Blurry flickering", "The picture goes blurry for a moment", "Texture sharpness", "Upscaler sharpening"],
  "stutter": ["Stutter on some processors", "Long loading or stutter at first", "Stutter or flicker from direct card memory"],
  "low fps": ["Low FPS", "Performance preset"],
  "more fps": ["More FPS", "Performance preset"],
  "haptic": ["DualSense haptic feedback (USB)", "DualSense haptic feedback strength"],
  "ps5": ["PS5 Pro", "Button icons", "DualSense adaptive triggers", "DualSense light bar", "DualSense haptic feedback (USB)"],
  "ps5 pro": ["PS5 Pro"],
  "rebar": ["Resizable BAR / direct card memory"],
  "resizable bar": ["Resizable BAR / direct card memory"],
  "sam": ["Resizable BAR / direct card memory"],
  "reflex 2": ["NVIDIA Reflex 2 (Frame Warp)"],
  "frame warp": ["NVIDIA Reflex 2 (Frame Warp)"],
  "input lag": ["NVIDIA Reflex", "NVIDIA Reflex 2 (Frame Warp)", "AMD Anti-Lag 2"],
  "dlss": ["DLSS version", "Upscaler", "DLSS 5 (neural rendering)", "DLSS Ray Reconstruction"],
  "dlss 5": ["DLSS 5 (neural rendering)"],
  "dlaa": ["Upscaler mode", "Upscaler"],
  "fsr 4x": ["FSR 4x (experimental)"],
  "bios": ["Resizable BAR / direct card memory"],
  "uefi": ["Resizable BAR / direct card memory"],
  "above 4g decoding": ["Resizable BAR / direct card memory"],
  "best for this pc": ["Ready for your PC"],
  "best settings": ["Ready for your PC", "Performance preset"],
  "make game faster": ["Ready for your PC", "Performance preset"],
  "smoother": ["Ready for your PC"],
  "save file": ["Saves"],
  "rtx": ["Higher ray tracing quality"],
  "fsr 4": ["FSR 4x (experimental)"],
  "intel arc": ["Upscaler"],
  "8gb": ["VRAM limit", "Texture memory"],
  "sharper image": ["Upscaler sharpening", "Texture sharpness"],
  "undo": ["Reset launcher options"],
  "uninstall": ["Install folder"],
  "volume": ["Volume", "Controller speaker volume", "Room echo"],
  "ray tracing": ["Finer ray tracing", "Higher ray tracing quality", "Full-detail reflections (max ray tracing)", "Shape detail for ray tracing"],
  "path tracing": ["DLSS Ray Reconstruction", "Full-detail reflections (max ray tracing)", "Higher ray tracing quality"],
  "ultrawide": ["Aspect ratio", "Resolution"],
  "21:9": ["Aspect ratio"],
  "1440p": ["Resolution"],
  "borderless": ["Fullscreen"],
  "vram": ["VRAM limit", "Texture memory", "Low video memory", "Give back unused video memory"],
  "out of memory": ["VRAM limit", "Texture memory", "Low video memory", "How do I change the page file?"],
  "anisotropic": ["16x texture filtering"],
  "af": ["16x texture filtering"],
  "crowd": ["People on the streets"],
  "traffic": ["Cars on the road"],
  "view distance": ["Draw distance"],
  "motion blur": ["Motion blur"],
  "too dark": ["Brightness"],
  "fps counter": ["FPS counter at launch", "FPS counter layout"],
  "crash": ["Will not start, or crashes", "What if the game will not start, crashes or shows a black screen?"],
  "black screen": ["What if the game will not start, crashes or shows a black screen?", "Will not start, or crashes", "Black cutscenes on Radeon RX 6000"],
  "wont start": ["Will not start, or crashes", "What if the game will not start, crashes or shows a black screen?", "Will not start on a card without ray tracing"],
  "error 225": ["What does Windows error 225 mean?"],
  "antivirus": ["What does Windows error 225 mean?"],
  "pagefile": ["How do I change the page file?"],
  "steam deck": ["Pick your PC", "Is Linux supported?"],
  "saves": ["Saves"],
  "savegame": ["Saves"],
  "backup": ["Backups"],
  "logs": ["Open logs", "Logs folder", "Pack logs for support"],
  "keybinds": ["Controls"],
  "remap controller": ["Controls"],
  "horn": ["Horn (in vehicle)", "Sprint / Horn (LS)"],
  "sensitivity": ["Mouse sensitivity", "Mouse speed while aiming"],
  "vibration": ["DualSense haptic feedback (USB)", "DualSense haptic feedback strength"],
  "discord": ["Discord status", "Community"],
  "credits": ["Credits", "Credits and licences"],
  "licence": ["Credits and licences"],
  "dark mode": ["Launcher theme"],
  "mod menu": ["Leila mod menu (F4)"],
  "letterbox": ["No black bars in cutscenes"],
  "x3d": ["Processor use", "Stutter on some processors"],
  "radeon black cutscene": ["Black cutscenes on Radeon RX 6000"],
  "4 gb": ["4 GB Cards", "VRAM limit", "Low video memory"],
  "minimap": ["Map size", "Map position on wide screens"],
};

test("player words lead to the right place", () => {
  assert.ok(Object.keys(PLAYER_WORDS).length >= 60);
  const wrong = [];
  for (const [query, right] of Object.entries(PLAYER_WORDS)) {
    const got = lib.search(index, query);
    if (got.near || !right.includes(got.entries[0].title)) wrong.push(`${query} -> ${got.near ? "near: " : ""}${got.entries.slice(0, 4).map((e) => e.title).join(" | ")}`);
  }
  assert.deepEqual(wrong, []);
});

const SLIPS = {
  "relfex": /Reflex/, "anistropic": /16x texture/, "hapitc": /haptic/, "resolutoin": /Resolution/, "upscalar": /Upscal/, "keybord": /Keyboard|Controls/,
  "refelctions": /reflection/i, "brigthness": /[Bb]rightness/, "framrate limit": /Frame rate limit/, "ultrawied": /Aspect|Resolution/, "tearnig": /Tearing/, "stuter": /[Ss]tutter/, "contoller": /[Cc]ontrol/,
};

test("the main DLSS rows are among the first", () => {
  const four = lib.search(index, "dlss").entries.slice(0, 4).map((e) => e.title);
  for (const title of ["Upscaler", "DLSS version", "DLSS 5 (neural rendering)"]) assert.ok(four.includes(title), title);
});

test("small slips still lead there", () => {
  const wrong = Object.entries(SLIPS).filter(([q, right]) => { const got = lib.search(index, q); return got.near || !right.test(got.entries[0].title); });
  assert.deepEqual(wrong.map(([q]) => `${q} -> ${first(q)?.title}`), []);
});

test("nothing found still shows the closest", () => {
  for (const query of ["zzqqxx", "reflex banana", "unicorn"]) {
    const got = lib.search(index, query);
    assert.ok(got.near, query);
    assert.ok(got.entries.length > 0 && got.entries.length <= 5, query);
  }
  assert.match(first("reflex banana").title, /Reflex/);
  assert.deepEqual(lib.search(index, "   "), { entries: [], near: false });
});

test("no result is shown twice", () => {
  for (const query of [...Object.keys(PLAYER_WORDS), "a", "quality"]) {
    const places = lib.search(index, query).entries.map((e) => lib.placeOf(e.target));
    assert.equal(new Set(places).size, places.length, query);
  }
});

test("a translated name is found too", () => {
  const own = lib.prepare(entries, (t) => (t === "Brightness" ? "Helligkeit" : t === "Fullscreen" ? "全画面" : t));
  assert.equal(lib.search(own, "helligkeit").entries[0].title, "Brightness");
  assert.equal(lib.search(own, "全画").entries[0].title, "Fullscreen");
});

test("every place that is not a row of the settings has a mark on its page", async () => {
  const kinds = (await server.ssrLoadModule("/src/lib/workshop.ts")).KINDS.map((k) => k.id);
  const sources = ["screens/Play", "screens/Library", "screens/Help", "screens/Controls", "components/QuickSettings", "components/Important", "components/CardFit", "components/OnNow", "components/CommonIssues", "components/TitleBar", "screens/Workshop"].map((f) => read(`src/${f}.tsx`)).join("");
  for (const e of entries) {
    const row = e.target.row ?? (e.target.to === "help" ? e.target.topic : undefined);
    if (!row || ["settings", "fix"].includes(e.target.to) || e.kind === "Key") continue;
    if (e.target.to === "help" && help.some((h) => h.id === row)) continue;
    assert.ok(sources.includes(`data-row="${row}"`) || (row === "Ready for your PC" && sources.includes("data-row={t.title}")) || (e.target.to === "workshop" && kinds.includes(row) && sources.includes("data-row={id}")), `${e.title}: ${row}`);
  }
  assert.ok(sources.includes('data-row="Launcher theme"'));
});

test("the search takes the player's own language too", async () => {
  globalThis.document ??= { documentElement: {} };
  const words = await server.ssrLoadModule("/src/text/say.ts");
  for (const [tag, query, title] of [["de", "Bewegungsunschärfe", "Motion blur"], ["ru", "Яркость", "Brightness"], ["zh-CN", "亮度", "Brightness"], ["de", "mehr fps", "Performance preset"], ["de", "zu dunkel", "Brightness"], ["es", "partidas guardadas", "Saves"], ["es", "retardo", "NVIDIA Reflex"], ["de", "motion blur", "Motion blur"]]) {
    words.putTable(tag, JSON.parse(read(`src/i18n/${tag}.json`)));
    const own = lib.prepare(entries, words.say);
    assert.equal(lib.search(own, query).entries[0].title, title, `${tag} ${query}`);
  }
  words.putTable("en", {});
});

test("the language row is found by a language's own name", () => {
  for (const query of ["language of the launcher", "Deutsch", "Русский"]) assert.ok(lib.search(index, query).entries.some((e) => e.title === "Language of the launcher"), query);
});
