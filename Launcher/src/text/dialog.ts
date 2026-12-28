import * as dialog from "@tauri-apps/plugin-dialog";
import { say } from "./say";

type Named = { title?: string; filters?: dialog.DialogFilter[] };
const spoken = <T extends Named>(options?: T) => options && {
  ...options, title: options.title && say(options.title), filters: options.filters?.map((f) => ({ ...f, name: say(f.name) })),
};

export const open: typeof dialog.open = (options) => dialog.open(spoken(options) as typeof options);
export const save: typeof dialog.save = (options) => dialog.save(spoken(options));
