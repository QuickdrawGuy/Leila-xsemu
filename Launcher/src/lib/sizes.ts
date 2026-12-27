export const OUTPUT: Record<string, [number, number]> = {
  "720": [1280, 720], "936": [1664, 936], "1080": [1920, 1080], "1440": [2560, 1440], "4k": [3840, 2160],
  "1920x800": [1920, 800], "2560x1080": [2560, 1080], "3440x1440": [3440, 1440], "3840x1600": [3840, 1600],
  "3840x1080": [3840, 1080], "5120x1440": [5120, 1440], "3840x1200": [3840, 1200],
};

export const RESOLUTIONS = [
  { value: "auto", label: "My screen" },
  { value: "720", label: "720p" },
  { value: "936", label: "936p" },
  { value: "1080", label: "1080p" },
  { value: "1440", label: "1440p" },
  { value: "4k", label: "4K" },
  ...["1920x800", "2560x1080", "3440x1440", "3840x1600", "3840x1080", "5120x1440", "3840x1200"].map((value) => ({ value, label: value.replace("x", "×") })),
];

const SHAPES: Record<string, string[]> = {
  "16:9": ["720", "936", "1080", "1440", "4k"],
  "21:9": ["1920x800", "2560x1080", "3440x1440", "3840x1600"],
  "32:9": ["3840x1080", "5120x1440"],
  "32:10": ["3840x1200"],
};

export const ASPECTS = [{ value: "auto", label: "My screen" }, ...Object.keys(SHAPES).map((value) => ({ value, label: value }))];

function screen(): [number, number] {
  return [Math.round(window.screen.width * window.devicePixelRatio), Math.round(window.screen.height * window.devicePixelRatio)];
}

const fits = (key: string, [w, h]: [number, number]) => OUTPUT[key][0] <= w && OUTPUT[key][1] <= h;

export function myScreen(): string {
  const [w, h] = screen();
  const shape = (a: number, b: number) => Math.round((a * 20) / b);
  if (w <= h * 2) return ["4k", "1440", "1080"].find((key) => fits(key, [w, h])) ?? "720";
  const off = (key: string) => Math.max(0, Math.abs(shape(...OUTPUT[key]) - shape(w, h)) - 1);
  const best = Object.keys(OUTPUT)
    .filter((key) => OUTPUT[key][0] > OUTPUT[key][1] * 2 && fits(key, [w, h]))
    .sort((a, b) => off(a) - off(b) || OUTPUT[b][0] * OUTPUT[b][1] - OUTPUT[a][0] * OUTPUT[a][1]);
  return best[0] ?? "1080";
}

export const outputOf = (resolution: string) => OUTPUT[resolution === "auto" ? myScreen() : resolution] ?? OUTPUT["1080"];

export function veryWide(resolution: string): boolean {
  const [w, h] = outputOf(resolution);
  return w > h * 2;
}

export const aspectOf = (resolution: string) => Object.keys(SHAPES).find((name) => SHAPES[name].includes(resolution)) ?? "auto";

export const sizesOf = (aspect: string) => RESOLUTIONS.filter((r) => aspect === "auto" || SHAPES[aspect].includes(r.value));

export function sizeFor(aspect: string): string {
  if (aspect === "auto") return "auto";
  const list = SHAPES[aspect];
  return [...list].reverse().find((key) => fits(key, screen())) ?? list[0];
}
