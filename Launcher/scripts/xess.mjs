import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, renameSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const files = JSON.parse(readFileSync(path.join(root, "src-tauri/xess.json"), "utf8"));
const target = path.join(root, "src-tauri/resources/xess");
const folders = process.argv.slice(2);
const right = (file, want) => {
  if (!existsSync(file)) return false;
  const bytes = readFileSync(file);
  return bytes.length === want.size && createHash("sha256").update(bytes).digest("hex") === want.sha256;
};

let missing = 0;
mkdirSync(target, { recursive: true });
for (const want of files) {
  const to = path.join(target, want.name);
  if (right(to, want)) {
    console.log(`${want.name}: in place`);
    continue;
  }
  const from = folders.map((f) => path.join(f, want.name)).find((f) => right(f, want));
  if (!from) {
    console.error(`${want.name}: not found with the right size and SHA-256`);
    missing++;
    continue;
  }
  copyFileSync(from, `${to}.part`);
  if (!right(`${to}.part`, want)) throw new Error(`${want.name}: the copy is damaged`);
  renameSync(`${to}.part`, to);
  console.log(`${want.name}: copied`);
}
if (missing) {
  console.error("Usage: npm run xess -- <folder> [<folder>], the bin folder of Intel's XeSS SDK 3.0.2");
  process.exit(1);
}
