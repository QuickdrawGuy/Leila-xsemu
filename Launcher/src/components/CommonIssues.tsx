import { ArrowUpRight, Clapperboard, Droplets, Focus, Gauge, Hourglass, TriangleAlert, Waves, Wrench } from "lucide-react";
import { motion } from "motion/react";
import type { Gpu, View } from "../lib/api";
import { fixOn, issuesFor, Target } from "../lib/issues";

const ICONS: Record<string, typeof Wrench> = {
  blurry: Focus, grainy: Waves, water: Droplets, fps: Gauge, first: Hourglass, crash: TriangleAlert, cutscene: Clapperboard,
};

export function CommonIssues({ view, gpu, onGo, onAll }: { view: View; gpu?: Gpu | null; onGo: (target: Target) => void; onAll: () => void }) {
  return (
    <motion.section className="home-issues panel" data-row="Common issues" tabIndex={-1} aria-labelledby="common-issues" initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.4, delay: 0.15 }}>
      <header>
        <h2 id="common-issues">Common issues</h2>
        <button className="settings-link-inline" onClick={onAll}>See all fixes <ArrowUpRight size={14} /></button>
      </header>
      <ul>
        {issuesFor(gpu, view.fixes).map(({ id, title, text, action, target }) => {
          const Icon = ICONS[id] ?? Wrench;
          const fix = target.to === "fix" ? view.fixes.find(f => f.switch === target.id) : undefined;
          const on = !!fix && fixOn(view.config.options, fix) && (!fix.vendor || gpu?.vendor === fix.vendor);
          return (
            <li key={id}>
              <Icon size={17} aria-hidden="true" />
              <div>
                <strong>{title}{on && <span className="option-tag">On</span>}</strong>
                <small>{on ? "This switch is on. If it did not help, turn it off again." : text}</small>
              </div>
              <button className="secondary-button" aria-label={`${action}: ${title}`} onClick={() => onGo(target)}>{action}</button>
            </li>
          );
        })}
      </ul>
    </motion.section>
  );
}
