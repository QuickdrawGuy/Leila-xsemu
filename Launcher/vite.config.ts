import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath } from "node:url";
import { readRows } from "./scripts/rows.mjs";

const NAME = "virtual:rows";

const rows = (): Plugin => ({
  name: "rows",
  resolveId: (id) => (id === NAME ? `\0${NAME}` : undefined),
  load(id) {
    if (id !== `\0${NAME}`) return;
    const found = readRows(import.meta.dirname);
    for (const file of found.files) this.addWatchFile(`${import.meta.dirname}/${file}`);
    return `export default ${JSON.stringify(found.rows)}`;
  },
});

export default defineConfig({
  plugins: [react({ jsxImportSource: "@text" }), tailwindcss(), rows()],
  resolve: { alias: { "@text": fileURLToPath(new URL("./src/text", import.meta.url)) } },
  clearScreen: false,
  server: {
    port: 1430,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
});
