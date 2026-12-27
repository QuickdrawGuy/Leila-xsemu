import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";
import path from "node:path";
import ts from "typescript";
import { units } from "../src/text/split.ts";

const root = fileURLToPath(new URL("..", import.meta.url));
const read = (file) => readFileSync(path.join(root, file), "utf8");
const json = (file) => JSON.parse(read(file));
const files = (dir, end) => readdirSync(path.join(root, dir), { recursive: true, withFileTypes: true })
  .filter((f) => f.isFile() && end.test(f.name)).map((f) => path.relative(root, path.join(f.parentPath, f.name)).replaceAll("\\", "/"));

const HIDDEN_ATTRS = new Set(["className", "id", "key", "type", "role", "name", "href", "src", "d", "viewBox", "fill", "stroke", "style", "mode", "layoutId", "initial", "animate", "exit", "transition", "scope", "rel", "target", "reducedMotion", "vendor", "preload", "as", "value", "points", "xmlns"]);
const HIDDEN_KEYS = new Set(["className", "id", "type", "ease", "switch", "stage", "state", "code", "topic", "tab", "to", "row", "value", "key", "kind", "vendor", "extensions", "defaultPath", "background", "width", "maxWidth", "transform", "transformPerspective", "needs", "card", "file", "query", "default", "words"]);
const HIDDEN_CALLS = /^(invoke|listen|slot|querySelector|querySelectorAll|getElementById|addEventListener|removeEventListener|closest|matches|replace|replaceAll|split|join|includes|startsWith|endsWith|getItem|setItem|createElement|setProperty|add|remove|toggle|glob|setScreen|openFolder|setTab|test|escape|show|onGo|fix|indexOf|setAttribute|getAttribute|getPropertyValue|useState|matchMedia|onOpen|dispatchEvent|CustomEvent|Error|needs|menuRows|rows|at|put)$/;
const readable = (text) => /\p{L}/u.test(text) && (/\p{L}\S*\s+\S/u.test(text) || /^[\p{Lu}\d]/u.test(text)) && !/^[\w-]+\.\w+$|^https?:|^LEILA_|^#|^\.\.?\/|^[A-Z0-9_-]{1,3}$/.test(text);

const NAMES = /^(?:\d+x|\d+(?:\.\d+)?p?|\d+x\d+|\d+ [GM]B|4K|[\d·.x{}() -]+|Leila(?: v.*)?|DLSS(?: 5)?|FSR|XeSS|MVFG|DittoSR|NVIDIA(?: Reflex| DLSS| Streamline| Frame Warp| Reflex 2 \(Frame Warp\))?|AMD(?: FSR| Anti-Lag 2)?|Intel(?: XeSS)?|Reflex(?: 2| Boost)?|Anti-Lag 2|Xe Low Latency|MFG Unlocker|HDR|Xbox|PlayStation|PS5 Pro|Discord|GitHub|Windows(?: 1[01])?|Max FPS|Series [SX]|D-pad|Boost|DLSS Ray Reconstruction|Ray Reconstruction|Extra Q\.|Ultra Q\.)$/u;
const IGNORE = /^NFKD$|^Ctrl\+F$|^Enter$|^Esc$|place-items|hover:|^(?:launch-card|share-note|save-drop|nav-capsule|No\. 01|LIVE|miz, |MINUS EQ|SPACE EN|ABCDE|SHIFT$|CTRL$|MOUSE$|NUM|0x$|\dd$|\ddeg$|English$|Deutsch$|Français$|Español|Italiano$|Português|Polski$|Русский$|performance preset presets|Program Files|D3D12 device|NVIDIA GeForce RTX|Logs zipped|Unknown (?:GPU|CPU|kind)$|CUSTOM|Z[12] |RYZEN|VAN GOGH|HD GR|UHD|Arc |ARC |Iris|Intel Gr|INTEL|MAX Q|RADEON|VEGA|RX |·|game_scarlett)|MB VRAM|RT moving/;

const squash = (raw) => {
  const lines = raw.split(/\r\n|\n|\r/);
  return lines.map((l, i) => {
    let s = l.replace(/\t/g, " ");
    if (i > 0) s = s.replace(/^ +/, "");
    if (i < lines.length - 1) s = s.replace(/ +$/, "");
    return s;
  }).filter(Boolean).join(" ");
};
const entity = { "&amp;": "&", "&nbsp;": "\u00a0", "&lt;": "<", "&gt;": ">", "&quot;": '"', "&apos;": "'" };
const unescape = (s) => s.replace(/&\w+;/g, (e) => entity[e] ?? e);

export function collect() {
  const out = new Map();
  const add = (text, where, always) => {
    if (where === "src/lib/search.ts" && /^[a-z0-9 ]+$/.test(text)) return;
    if (!always && (IGNORE.test(text.trim()) || !readable(text.trim().replace(/\{\d+\}/g, "").trim()))) return;
    for (const unit of units(text)) if (!NAMES.test(unit) && !out.has(unit)) out.set(unit, where);
  };
  for (const text of json("scripts/texts-extra.json")) add(text, "extra", true);
  for (const file of files("src", /\.tsx?$/).filter((f) => !f.startsWith("src/text/"))) {
    const source = ts.createSourceFile(file, read(file), ts.ScriptTarget.ES2022, true, file.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    const holdsJsx = (node) => ts.isJsxElement(node) || ts.isJsxSelfClosingElement(node) || ts.isJsxFragment(node) || ts.forEachChild(node, (n) => holdsJsx(n) || undefined) || false;
    const hidden = (node) => {
      const p = node.parent;
      if (ts.isImportDeclaration(p) || ts.isExternalModuleReference(p) || ts.isLiteralTypeNode(p) || ts.isCaseClause(p)) return true;
      if (ts.isElementAccessExpression(p) || (ts.isPropertyAssignment(p) && p.name === node)) return true;
      if (ts.isBinaryExpression(p) && /^(===|!==|==|!=|in)$/.test(p.operatorToken.getText())) return true;
      for (let n = node; n.parent; n = n.parent) {
        const q = n.parent;
        if (ts.isJsxAttribute(q) && HIDDEN_ATTRS.has(q.name.getText())) return true;
        if (ts.isJsxAttribute(q) || ts.isJsxExpression(q)) return false;
        if (ts.isPropertyAssignment(q) && HIDDEN_KEYS.has(q.name.getText())) return true;
        if (ts.isCallExpression(q) && q.expression !== n) {
          const name = ts.isPropertyAccessExpression(q.expression) ? q.expression.name.text : q.expression.getText();
          if (HIDDEN_CALLS.test(name) && !(name === "join" || name === "Error")) return true;
        }
        if (ts.isBlock(q) || ts.isSourceFile(q)) return false;
      }
      return false;
    };
    const visit = (node) => {
      if (ts.isJsxElement(node) || ts.isJsxFragment(node)) {
        let run = "", holes = 0, words = false;
        const end = () => {
          if (words) add(run, file);
          run = ""; holes = 0; words = false;
        };
        for (const child of node.children) {
          if (ts.isJsxText(child)) {
            const text = unescape(squash(child.text));
            if (text) { run += text; words ||= /\p{L}/u.test(text); }
          } else if (ts.isJsxExpression(child) && child.expression) {
            if (ts.isStringLiteral(child.expression)) run += child.expression.text;
            else if (holdsJsx(child.expression)) end();
            else run += `{${holes++}}`;
          } else if (!ts.isJsxExpression(child)) end();
        }
        end();
      }
      if ((ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) && !hidden(node)) add(node.text, file);
      if (ts.isTemplateExpression(node) && !hidden(node)) add(node.head.text + node.templateSpans.map((s, i) => `{${i}}${s.literal.text}`).join(""), file);
      ts.forEachChild(node, visit);
    };
    visit(source);
  }
  for (const row of json("src/lib/menu-rows.json")) {
    add(row.title, "menu-rows"); add(row.hint, "menu-rows");
    for (const [, label] of row.choices) if (row.key !== "language") add(label, "menu-rows");
  }
  const deep = (value, keys, where) => {
    if (Array.isArray(value)) value.forEach((v) => deep(v, keys, where));
    else if (value && typeof value === "object") for (const [k, v] of Object.entries(value)) {
      if (typeof v === "string") { if (keys.has(k)) add(v, where); } else deep(v, keys, where);
    }
  };
  deep(json("src-tauri/fixes.json"), new Set(["title"]), "fixes");
  deep(json("src-tauri/src/controls/actions.json"), new Set(["label", "playstation_label"]), "actions");
  deep(json("src-tauri/hardware-presets.json"), new Set(["title", "group"]), "hardware");
  for (const file of files("src-tauri/src", /\.rs$/).filter((f) => !/tests?\.rs$/.test(f))) {
    let text = read(file).split(/#\[cfg\(test\)\]\s*(?:pub )?mod /)[0].replace(/^\s*\/\/.*$/gm, "");
    for (const [, body] of text.matchAll(/(?<![\w'])"((?:[^"\\]|\\[\s\S])*)"/g)) {
      let hole = 0;
      const plain = body.replace(/\\\r?\n\s*/g, "").replace(/\\n/g, "\n").replace(/\\(["\\'])/g, "$1").replace(/\{\{/g, "\u0001").replace(/\}\}/g, "\u0002")
        .replace(/\{[\w.]*(?::[^}]*)?\}/g, () => `{${hole++}}`).replace(/\u0001/g, "{").replace(/\u0002/g, "}");
      if (/^[\p{Lu}\d{]/u.test(plain) && /\p{L}\S*\s+\S/u.test(plain) && !/[\\<>=;]|^\{0\} \{1\}/.test(plain)) add(plain, file);
      else if (/^(?:a lot|a little|some|speed|nothing|your) ?/.test(plain) && / /.test(plain) && file.endsWith("presets.rs")) add(plain, file, true);
    }
  }
  return out;
}

const holes = (text) => [...new Set(text.match(/\{\d+\}/g) ?? [])].sort().join();

export function check() {
  const found = collect();
  const english = new Set(json("scripts/texts-english.json"));
  const faults = [];
  for (const file of files("src/i18n", /\.json$/)) {
    const table = json(file);
    for (const [text, where] of found) {
      if (!english.has(text) && !Object.hasOwn(table, text) && !Object.hasOwn(table, text.replace(/\.$/, ""))) faults.push(`${file}: no text for "${text}" (${where})`);
    }
    for (const [from, to] of Object.entries(table)) {
      if (!to.trim()) faults.push(`${file}: empty text for "${from}"`);
      if (holes(from) !== holes(to)) faults.push(`${file}: other places for values in "${from}"`);
    }
  }
  return { count: found.size, english: english.size, faults };
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (process.argv.includes("--list")) for (const [text, where] of collect()) console.log(JSON.stringify([where, text]));
  else {
    const { count, english, faults } = check();
    for (const fault of faults) console.log(fault);
    console.log(`${count} texts, ${english} stay English, ${faults.length} faults`);
    process.exitCode = faults.length ? 1 : 0;
  }
}
