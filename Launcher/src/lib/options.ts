import { useEffect, useState } from "react";
import { api, type Options } from "./api";

let start: Options | undefined;

export function useRecommended(options: Options): Options {
  const [found, setFound] = useState(start);
  useEffect(() => {
    if (start) return;
    api.recommended("reset").then((o) => {
      start = o;
      setFound(o);
    }, () => {});
  }, []);
  return found ?? options;
}

export function pick<T>(list: { value: T; label: string }[], value: T): string | undefined {
  return list.find((o) => o.value === value)?.label;
}

export function nearest(list: { value: number }[], value: number): number {
  return list.reduce((best, o) => (Math.abs(o.value - value) < Math.abs(best - value) ? o.value : best), list[0].value);
}

export const onOff = (v: boolean) => (v ? "On" : "Off");
