import keyNames from "../../src-tauri/src/controls/keys.json";
import type { Captured, ControlPanel, Family, InputDevice, PadAction } from "./api";

export type Row = { id: string; label: string; value: string; kind: "keyboard" | PadAction["kind"] };
export const families = { xbox: "Xbox", playstation: "PlayStation", generic: "Generic" };

export function usbId(d: InputDevice) {
  return d.vid && d.pid && d.vid !== "0000" && d.pid !== "0000" ? d.vid + ":" + d.pid : "";
}

export function padLabel(action: PadAction, family: Family) {
  return family === "playstation" || action.kind === "axis" || action.id.startsWith("dpad_")
    ? action.playstation_label : action.id.toUpperCase();
}

export function padRows(panel: ControlPanel, family: Family, device: string, raw: boolean): Row[] {
  return panel.pad_actions.map(a => ({
    ...a, label: padLabel(a, family),
    value: panel.profiles["device " + device]?.[a.id] ?? panel.profiles[family]?.[a.id] ?? (raw ? "none" : a.id),
  }));
}

export function capturedSource(input: Captured, row: Row, family: Family, usb: string) {
  if (row.kind === "keyboard") {
    if (input.kind !== "key" && input.kind !== "mouse_button") throw Error("Use a key or mouse button for this action.");
    return input.source;
  }
  if (input.device?.family !== family || (usb && usbId(input.device) !== usb)) {
    throw Error("Use the selected controller for this output.");
  }
  if (input.kind === "axis" && row.kind !== "axis") return input.source + (input.direction === "negative" ? "-" : "+");
  return input.source;
}

export const split = (value: string) => value.split(",").map(token => token.trim());

function inputs(value: string, keyboard: boolean) {
  return split(value.toUpperCase()).filter(k => k !== "NONE").flatMap(token => {
    if (!keyboard) {
      const base = token.replace(/^[~!]+|[+-]$/g, "");
      if (!/^(?:[LR][XY]|RAW_AXIS\.\d+)$/.test(base)) return [base];
      if (!/[+-]$/.test(token) || token.startsWith("~")) return [base + "+", base + "-"];
      return [base + (token.endsWith("+") !== token.startsWith("!") ? "+" : "-")];
    }
    if (/^0X[0-9A-F]{2}$/.test(token)) {
      const code = token.replace("0X", "0x");
      const char = String.fromCharCode(Number(code));
      token = keyNames[code as keyof typeof keyNames]?.[0] ?? (/^[A-Z0-9]$/.test(char) ? char : token);
    }
    if (["SHIFT", "CTRL", "ALT"].includes(token)) return ["L" + token, "R" + token];
    return [token];
  });
}

export function conflicts(rows: Row[], row: Row, value: string) {
  const keys = inputs(value, row.kind === "keyboard");
  return rows.filter(other => other.id !== row.id &&
    inputs(other.value, row.kind === "keyboard").some(k => keys.includes(k))).map(other => other.label);
}

const range = (n: number, prefix: string, start = 0) => Array.from({ length: n }, (_, i) => prefix + (i + start));
export const keyboardGroups = {
  Mouse: range(5, "MOUSE", 1),
  "Letters and numbers": [..."ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"],
  Keyboard: "SPACE ENTER TAB ESC BACKSPACE SHIFT LSHIFT RSHIFT CTRL LCTRL RCTRL ALT LALT RALT CAPSLOCK UP DOWN LEFT RIGHT HOME END INSERT DELETE PAGEUP PAGEDOWN".split(" "),
  "Function keys": range(12, "F", 1),
  "Number pad": [...range(10, "NUM"), "NUMADD", "NUMSUBTRACT", "NUMDIVIDE", "NUMMULTIPLY", "NUMDECIMAL"],
  Punctuation: "MINUS EQUALS COMMA PERIOD SLASH SEMICOLON LBRACKET RBRACKET BACKSLASH GRAVE QUOTE".split(" "),
  "Windows key codes": Array.from({ length: 254 }, (_, i) => "0x" + (i + 1).toString(16).padStart(2, "0").toUpperCase()),
};

export const stickAxis = /^!?(?:[lr][xy]|raw_axis\.\d+)$/;
export function swapSticks(bindings: Record<string, string>) {
  const { lx, ly, rx, ry } = bindings;
  return { lx: rx, ly: ry, rx: lx, ry: ly };
}
