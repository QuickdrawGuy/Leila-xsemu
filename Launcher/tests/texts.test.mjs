import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createServer } from "vite";
import { check, collect } from "../scripts/texts.mjs";

globalThis.document = { documentElement: {} };

let server, words;
before(async () => {
  server = await createServer({ configFile: false, server: { middlewareMode: true, hmr: false, ws: false }, appType: "custom", optimizeDeps: { noDiscovery: true }, logLevel: "error" });
  words = await server.ssrLoadModule("/src/text/say.ts");
});
after(() => server.close());

const table = (tag) => JSON.parse(readFileSync(new URL(`../src/i18n/${tag}.json`, import.meta.url), "utf8"));
const tags = () => words.LANGUAGES.map(([tag]) => tag).filter((tag) => tag !== "en");

test("every text has a translation", () => assert.deepEqual(check().faults, []));

test("the language follows Windows", () => {
  const pick = (...list) => words.languageFor("auto", list);
  assert.equal(pick("de-AT", "en"), "de");
  assert.equal(pick("pt-BR"), "pt-BR");
  assert.equal(pick("pt-PT"), "pt-PT");
  assert.equal(pick("zh-Hant-HK"), "zh-TW");
  assert.equal(pick("zh-Hans-CN"), "zh-CN");
  assert.equal(pick("ja", "fr-CA"), "fr");
  assert.equal(pick("ja"), "en");
  assert.equal(words.languageFor("ru", ["de"]), "ru");
});

test("texts are put together", () => {
  words.putTable("en", {});
  assert.equal(words.say("Anything at all"), "Anything at all");
  words.putTable("de", { Save: "Sichern", "Up to {0} GB": "Bis {0} GB", "Set it.": "Stell es ein.", "{0} of {1}": "{0} von {1}", Launch: "Starten" });
  assert.equal(words.say("Save"), "Sichern");
  assert.equal(words.say("Save."), "Sichern.");
  assert.equal(words.say("LAUNCH"), "STARTEN");
  assert.equal(words.say("Up to 8 GB. Set it."), "Bis 8 GB. Stell es ein.");
  assert.equal(words.say(" Save \u00b7 Launch "), " Sichern \u00b7 Starten ");
  assert.equal(words.say("Save: Launch"), "Sichern: Starten");
  assert.equal(words.say("3 of 4"), "3 von 4");
  assert.equal(words.say("The blur of things that are out of focus"), "The blur of things that are out of focus");
  assert.equal(words.say("No such text."), "No such text.");
});

test("every text comes out translated with values in it", () => {
  const english = new Set(JSON.parse(readFileSync(new URL("../scripts/texts-english.json", import.meta.url), "utf8")));
  for (const tag of tags()) {
    const own = table(tag);
    words.putTable(tag, own);
    for (const text of collect().keys()) {
      const to = own[text] ?? own[text.replace(/\.$/, "")];
      if (english.has(text) || to === undefined || to === text || `${to}.` === text) continue;
      const said = words.say(text.replace(/\{(\d)\}/g, (_, n) => String(71 + Number(n))));
      assert.notEqual(said, text.replace(/\{(\d)\}/g, (_, n) => String(71 + Number(n))), `${tag}: ${text}`);
      assert.ok(!/\{\d\}/.test(said), `${tag}: ${text}`);
    }
  }
});

test("sentences with values do not swallow each other", () => {
  words.putTable("de", table("de"));
  const none = (text) => assert.doesNotMatch(words.say(text), / (the|with|your|has|about|cards) /i);
  none("Best for: Graphics cards with about 6 GB of video memory.");
  none("Suggested for your PC: Quality Light, because your graphics card has 8 GB of video memory and this leaves it some room. Quality fits too.");
  none("What your graphics card can use. Leila is still reading it");
  assert.equal(words.say("DLSS Quality*"), "DLSS Qualität*");
  assert.equal(words.say("GRAPHICS / 8 GB video memory"), "GRAFIK / 8 GB Grafikspeicher");
  assert.equal(words.say("4 saves"), "4 Spielstände");
});
