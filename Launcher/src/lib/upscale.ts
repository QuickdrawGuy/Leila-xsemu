import type { Options } from "./api";
import type { Way } from "./frames";

export const UPSCALERS = (rtx: boolean) => [
  { value: "auto", label: "Auto" },
  { value: "dlss", label: "DLSS", barred: !rtx },
  { value: "fsr", label: "FSR" },
  { value: "xess", label: "XeSS" },
  { value: "off", label: "Game's own" },
];

export const shownUpscaler = (o: Options, rtx: boolean) =>
  ["auto", "dlss", "fsr", "xess", "off"].includes(o.upscaler) ? (o.upscaler === "dlss" && !rtx ? "fsr" : o.upscaler) : "auto";

export const whyNotUpscaler = (kind: string, rtx: boolean): Way | undefined =>
  kind === "dlss" && !rtx ? { text: "DLSS needs an NVIDIA RTX card. FSR and XeSS work on your card.", label: "Use FSR", patch: { upscaler: "fsr" } } : undefined;

export const pickUpscaler = (kind: string, o: Options, rtx40: boolean): Partial<Options> =>
  ({ upscaler: kind, frameGen: (kind === "fsr" || kind === "xess") && o.frameGen === "dlss" && !rtx40 ? "fsr" : o.frameGen });

export const whyNotDlss = (up: string, rtx: boolean): string | false =>
  !rtx ? "Needs an NVIDIA RTX card. On this card FSR and XeSS do the upscaling." : up !== "auto" && up !== "dlss" && "Pick Auto or DLSS under Upscaler first.";

export const whyNotDlss5 = (up: string, rtx: boolean, found: boolean): string | false =>
  !rtx ? "Needs an NVIDIA RTX card." : whyNotDlss(up, rtx) || (!found && "NVIDIA's file nvngx_dlssnr.dll was not found.");

export const isOn = (value?: string | null) => !["", "off", "0", "default"].includes(value ?? "");
