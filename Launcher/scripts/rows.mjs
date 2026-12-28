import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import ts from "typescript";

const START = "src/screens/Settings.tsx";
const PLAIN = new Set(["Row", "Toggle", "Card", "Choice", "Range"]);

export function readRows(root) {
  const files = new Map();
  const load = (file) => {
    if (files.has(file)) return files.get(file);
    const source = ts.createSourceFile(file, readFileSync(path.join(root, file), "utf8"), ts.ScriptTarget.ES2022, true, file.endsWith("x") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
    const named = new Map();
    const from = new Map();
    const look = (node) => {
      if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer && !named.has(node.name.text)) named.set(node.name.text, node.initializer);
      if (ts.isFunctionDeclaration(node) && node.name && node.body && !named.has(node.name.text)) named.set(node.name.text, node.body);
      if (ts.isImportDeclaration(node) && node.moduleSpecifier.text.startsWith(".")) {
        const base = path.posix.join(path.posix.dirname(file), node.moduleSpecifier.text);
        const target = [base, `${base}.tsx`, `${base}.ts`].find((f) => /\.tsx?$/.test(f) && existsSync(path.join(root, f)));
        const list = node.importClause?.namedBindings;
        if (target && list && ts.isNamedImports(list)) for (const e of list.elements) from.set(e.name.text, [target, (e.propertyName ?? e.name).text]);
      }
      ts.forEachChild(node, look);
    };
    look(source);
    const info = { file, named, from };
    files.set(file, info);
    return info;
  };
  const find = (name, info) => {
    if (info.named.has(name)) return [info.named.get(name), info];
    const other = info.from.get(name);
    return other ? find(other[1], load(other[0])) : undefined;
  };
  const given = (node) => {
    for (let n = node.parent; n; n = n.parent) {
      if ((ts.isArrowFunction(n) || ts.isFunctionExpression(n)) && n.parameters.some((p) => p.name.getText() === node.text)) return true;
    }
    return false;
  };
  const isText = (node) => ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node);

  const texts = (node, info, seen = new Set()) => {
    if (isText(node)) return [node.text];
    if (ts.isTemplateExpression(node)) return [node.head.text, ...node.templateSpans.flatMap((s) => [...texts(s.expression, info, seen), s.literal.text])];
    if (ts.isBinaryExpression(node) && /^[!=]==?$/.test(node.operatorToken.getText())) return [];
    if (ts.isIdentifier(node)) {
      const found = !seen.has(node.text) && !given(node) && find(node.text, info);
      return found ? texts(found[0], found[1], new Set([...seen, node.text])) : [];
    }
    if (ts.isPropertyAccessExpression(node)) return ts.isIdentifier(node.expression) ? [] : texts(node.expression, info, seen);
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) return [];
    const out = [];
    ts.forEachChild(node, (n) => { out.push(...texts(n, info, seen)); });
    return out;
  };
  const labels = (node, info, seen = new Set()) => {
    if (ts.isPropertyAssignment(node)) return node.name.getText() === "label" ? texts(node.initializer, info) : isText(node.name) ? [node.name.text] : [];
    if (ts.isIdentifier(node)) {
      const found = !seen.has(node.text) && !given(node) && find(node.text, info);
      return found ? labels(found[0], found[1], new Set([...seen, node.text])) : [];
    }
    if (isText(node)) return ts.isArrayLiteralExpression(node.parent) ? [node.text] : [];
    const out = [];
    ts.forEachChild(node, (n) => { out.push(...labels(n, info, seen)); });
    return out;
  };

  const out = [];
  const attribute = (node, name) => node.attributes.properties.find((a) => ts.isJsxAttribute(a) && a.name.getText() === name)?.initializer;
  const plain = (value) => {
    const inner = value && ts.isJsxExpression(value) ? value.expression : value;
    return inner && isText(inner) ? inner.text : undefined;
  };
  const choices = (node, info) => {
    const found = [];
    const look = (n) => {
      if (ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) {
        const options = attribute(n, "options");
        if (options) found.push(...labels(options, info));
      }
      ts.forEachChild(n, look);
    };
    look(node);
    return found;
  };
  const words = (list) => [...new Set(list.map((t) => t.trim()).filter(Boolean))];

  const visit = (node, at) => {
    if (ts.isBinaryExpression(node) && ts.isCallExpression(node.left) && node.left.expression.getText() === "at") {
      return visit(node.right, { ...at, tab: node.left.arguments[0].text });
    }
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const tag = node.tagName.getText();
      const title = plain(attribute(node, "title"));
      const own = plain(attribute(node, "data-row"));
      const whole = ts.isJsxOpeningElement(node) ? node.parent : node;
      if (at.tab && (tag === "Row" || tag === "Toggle") && title) {
        const hint = attribute(node, "hint");
        out.push({ tab: at.tab, card: at.card, title, hint: plain(hint), text: hint ? words(texts(hint, at.info)).join(" ") : "", choices: words(choices(whole, at.info)) });
      } else if (at.tab && own) out.push({ tab: at.tab, card: at.card, title: own, text: "", choices: [] });
      if (at.tab && !PLAIN.has(tag) && /^[A-Z]/.test(tag) && !at.inside.includes(tag)) {
        const found = find(tag, at.info);
        if (found) visit(found[0], { ...at, info: found[1], inside: [...at.inside, tag] });
      }
    }
    if (ts.isJsxElement(node) && node.openingElement.tagName.getText() === "Card") {
      at = { ...at, card: plain(attribute(node.openingElement, "title")) ?? "" };
      const description = attribute(node.openingElement, "description");
      if (at.tab && at.card && !/<(Row|Toggle|[A-Z]\w*Rows?)\b|\b(menuRows|rows|extra)\(/.test(node.getText())) {
        out.push({ tab: at.tab, card: "", title: at.card, hint: plain(description), text: description ? words(texts(description, at.info)).join(" ") : "", choices: [] });
      }
    }
    if (at.tab && ts.isCallExpression(node) && node.arguments.length) {
      const [first] = node.arguments;
      const place = { tab: at.tab, card: at.card };
      switch (node.expression.getText()) {
        case "menuRows": out.push({ ...place, menu: first.text }); break;
        case "rows": out.push({ ...place, group: isText(first) ? first.text : "*" }); break;
        case "extra": out.push({ ...place, extra: first.getText() }); break;
      }
    }
    ts.forEachChild(node, (n) => visit(n, at));
  };
  const start = load(START);
  visit(start.named.get("Settings"), { info: start, tab: "", card: "", inside: [] });
  return { rows: out, files: [...files.keys()] };
}
