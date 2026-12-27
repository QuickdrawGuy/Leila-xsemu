import { useEffect, useState } from "react";
import { api, BestPlan, Options } from "./api";

export function useBest(options: Options, view: unknown) {
  const [plans, setPlans] = useState<BestPlan[]>([]);
  const key = JSON.stringify(options);
  useEffect(() => {
    let live = true;
    api.bestPlans(JSON.parse(key) as Options).then((p) => live && setPlans(p), () => {});
    return () => { live = false; };
  }, [key, view]);
  return plans;
}

export const planOn = (plans: BestPlan[]) =>
  (["balanced", "smoother", "best-picture", "lighter", "lightest"] as const).map((wish) => plans.find((p) => p.on && p.wish === wish)).find(Boolean);
