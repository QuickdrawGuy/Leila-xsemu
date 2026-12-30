import assert from "node:assert/strict";
import { test } from "node:test";
import { pickCount, pickKind, shownCount } from "../src/lib/frames.ts";

const start = { upscaler: "auto", framePacing: "streamline", frameGen: "fsr", frameGenX: 2, fsrMulti: false };
const card = { rtx: 20, arc: false, noXess: false, ditto: true, known: true };

test("another frame generator and back gives the picked count back", () => {
  const pick = (o, kind, c = card) => ({ ...o, ...pickKind(kind, o, c) });
  let o = { ...start, ...pickCount("fsr", 4) };
  assert.equal(shownCount(o, card), 4);
  o = pick(o, "xess");
  assert.equal(o.frameGenX, 2);
  o = pick(o, "off");
  o = pick(o, "fsr");
  assert.equal(shownCount(o, card), 4);
  o = pick({ ...o, ...pickCount("fsr", 2) }, "mvfg");
  o = pick({ ...o, frameGenX: 6 }, "fsr");
  assert.equal(shownCount(o, card), 2);
  assert.equal(pick(o, "mvfg").frameGenX, 6);
  o = pick({ ...o, frameGen: "xess", frameGenX: 4 }, "fsr", { ...card, arc: true });
  assert.equal(pick(o, "xess").frameGenX, 2);
});
