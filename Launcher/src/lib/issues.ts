import type { Fix, Gpu, Options, Status } from "./api";

export type Target =
  | { to: "fix"; id: string }
  | { to: "settings"; tab: string; row?: string }
  | { to: "controls"; pad?: boolean; row?: string }
  | { to: "help"; topic?: string }
  | { to: "play" | "library" | "workshop"; row?: string }
  | { to: "check" | "driver" | "fixes" | "credits" | "theme" | "report" };

export type Issue = { id: string; title: string; text: string; action: string; target: Target; shown?: (gpu?: Gpu | null) => boolean };
export type NextStep = { text: string; action: string; target: Target };

export function fixOn(o: Options, fix: Fix) {
  switch (fix.switch) {
    case "LEILA_DS_TRIGGERS": return o.triggers === "1";
    case "LEILA_FG_HUDLESS": return o.hudless;
    default: return o.fixes[fix.switch] ?? (fix.default && !fix.manualOnly);
  }
}

const maybeRx6000 = (gpu?: Gpu | null) =>
  !gpu || gpu.vendor === "Other" || (gpu.vendor === "AMD" && !gpu.integrated && !/\bRX\s*(\d{3}\b|[579]\d{3})|vega/i.test(gpu.name));

export const LOW_FPS: Target = { to: "settings", tab: "preset", row: "Performance preset" };

export const ISSUES: Issue[] = [
  {
    id: "blurry",
    title: "The picture goes blurry for a moment",
    text: "This switch may help. It turns off the blur of things that are out of focus.",
    action: "Show fix",
    target: { to: "fix", id: "LEILA_DOF" },
  },
  {
    id: "grainy",
    title: "Grainy water or strange lighting",
    text: "This switch may help, but FPS will be lower.",
    action: "Show fix",
    target: { to: "fix", id: "LEILA_SAFE_PICTURE" },
  },
  {
    id: "water",
    title: "Coloured edges or specks on water",
    text: "Leila already cleans the water. If you still see this, one of these switches may help.",
    action: "Show fix",
    target: { to: "fix", id: "LEILA_FIX_SHORELINE" },
  },
  {
    id: "fps",
    title: "Low FPS",
    text: "Choose a lighter preset. Each one says what it gives up.",
    action: "See presets",
    target: { to: "settings", tab: "preset", row: "Performance preset" },
  },
  {
    id: "first",
    title: "Long loading or stutter at first",
    text: "Normal the first time. It gets better as you play.",
    action: "Read more",
    target: { to: "help", topic: "first-start" },
  },
  {
    id: "crash",
    title: "Will not start, or crashes",
    text: "See if something is missing or memory is low.",
    action: "Check this PC",
    target: { to: "check" },
  },
  {
    id: "cutscene",
    title: "Black cutscenes on Radeon RX 6000",
    text: "This switch may help, but it can crash the game.",
    action: "Show fix",
    target: { to: "fix", id: "LEILA_AMD_CUTSCENE_COMPUTE" },
    shown: maybeRx6000,
  },
];

export function issuesFor(gpu: Gpu | null | undefined, fixes: Fix[]) {
  return ISSUES.filter(({ target, shown }) =>
    (!shown || shown(gpu)) && (target.to !== "fix" || fixes.some(f => f.switch === target.id)));
}

const REPORT = "Try once more. If it happens again, send us a report.";

export function nextStep({ code, playing }: Pick<Status, "code" | "playing">, options: Options): NextStep | null {
  if (playing && options.fixes.LEILA_AMD_CUTSCENE_COMPUTE) {
    return { text: "The fix for black cutscenes is on, and it can crash the game. Try turning it off.", action: "Show fix", target: { to: "fix", id: "LEILA_AMD_CUTSCENE_COMPUTE" } };
  }
  switch (code) {
    case "folder":
      return { text: "Choose the folder that holds your game.", action: "Open Library", target: { to: "library" } };
    case "blocked":
      return { text: "A security program may have blocked a file. Help explains where to look.", action: "Read more", target: { to: "help", topic: "blocked" } };
    case "driver":
      return { text: "Install the newest graphics driver, then try again.", action: "Get driver", target: { to: "driver" } };
    case "ray-tracing":
      return options.fixes.LEILA_ALLOW_NO_RT
        ? { text: "Install the newest graphics driver, then try again.", action: "Get driver", target: { to: "driver" } }
        : { text: "Update your graphics driver first. If that does not help, this switch may let the game start.", action: "Show fix", target: { to: "fix", id: "LEILA_ALLOW_NO_RT" } };
    case "game-files":
      return { text: "Add the missing files, then choose the folder again.", action: "Open Library", target: { to: "library" } };
    case "waited":
      return options.watchdogOff
        ? { text: REPORT, action: "Report a problem", target: { to: "report" } }
        : { text: "This switch lets the game wait longer for slow loads.", action: "Show setting", target: { to: "settings", tab: "engine", row: "Stay open on very slow loads" } };
    case "mod":
      return { text: "Turn the mod off, then try again.", action: "Open Workshop", target: { to: "workshop", row: "installed" } };
    case "frames":
      return { text: "Pick another kind of frame generation, or turn it off.", action: "Show setting", target: { to: "settings", tab: "upscale", row: "Frame generation" } };
    case "ours":
    case "closed":
      return { text: REPORT, action: "Report a problem", target: { to: "report" } };
    case "running":
    case "other-running":
    case "old-card":
      return null;
    default:
      return { text: "See if something is missing or memory is low on this PC.", action: "Check this PC", target: { to: "check" } };
  }
}
