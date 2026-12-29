import { createContext, useEffect, useState } from "react";
import { api, CardFit, Options } from "./api";

export function useCardFit(options: Options, view: unknown) {
  const [fit, setFit] = useState<CardFit | null>(null);
  const key = JSON.stringify(options);
  useEffect(() => {
    let live = true;
    api.cardFit(JSON.parse(key) as Options).then((f) => live && setFit(f), () => live && setFit(null));
    return () => { live = false; };
  }, [key, view]);
  return fit;
}

export const HeavyRows = createContext<{ rows: string[]; over: boolean; act?: () => void }>({ rows: [], over: false });
