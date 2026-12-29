import { art } from "../lib/art";
import { Gamepad2, Keyboard, Library, Settings2, CircleHelp, Store, Wrench } from "lucide-react";
import { motion } from "motion/react";

export type Screen = "play" | "library" | "workshop" | "settings" | "controls" | "fixes" | "help";

const icons: Partial<Record<Screen, string>> = art.icon;

const tabs = [
  { id: "play", label: "Play", icon: Gamepad2 },
  { id: "library", label: "Library", icon: Library },
  { id: "workshop", label: "Workshop", icon: Store },
  { id: "settings", label: "Settings", icon: Settings2 },
  { id: "controls", label: "Controls", icon: Keyboard },
  { id: "fixes", label: "Fixes", icon: Wrench },
  { id: "help", label: "Help", icon: CircleHelp },
] as const;

export function SideRail({ winter, screen, navigate, version }: { winter: boolean; screen: Screen; navigate: (s: Screen) => void; version?: string }) {
  return (
    <aside className="launcher-rail">
      <nav className={winter ? "nav-capsule festive" : "nav-capsule"} aria-label="Main navigation">
        {winter && (
          <>
            <SantaHat />
            <SnowCap />
            <span className="capsule-lights" aria-hidden="true">
              {["#8fd8ff", "#ffd166", "#4ade80", "#7cc4ff", "#8fd8ff", "#ffd166"].map((c, i) => (
                <i key={i} style={{ background: c, color: c, animationDelay: `${i * 0.35}s` }} />
              ))}
            </span>
          </>
        )}
        {tabs.map((t) => (
          <button key={t.id} aria-label={t.label} aria-current={screen === t.id ? "page" : undefined} onClick={() => navigate(t.id)}>
            {screen === t.id && <motion.span className="rail-selection" layoutId="rail-active" transition={{ type: "spring", stiffness: 380, damping: 32 }} />}
            <span className="rail-item">
              {icons[t.id] ?
                <i className="rail-art" aria-hidden="true" style={{ maskImage: `url("${icons[t.id]}")` }} />
                : <t.icon size={19} />}
              <small>{t.label}</small>
            </span>
          </button>
        ))}
      </nav>
      <span className="rail-version">
        Leila
        <br />
        {version ? `v${version.split(".").slice(0, 2).join(".")}` : ""}
      </span>
    </aside>
  );
}

function SnowCap() {
  return (
    <svg className="capsule-snow" viewBox="-2 -3 74 22" aria-hidden="true">
      <defs>
        <linearGradient id="snow-fill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor="#ffffff" />
          <stop offset="1" stopColor="#dfe9f7" />
        </linearGradient>
      </defs>
      <path
        d="M-1.5 15 C-1.5 5 7.5 -2.5 21 -2.5 H49 C62.5 -2.5 71.5 5 71.5 15 C69 10.5 65.5 8.5 62 8.5 C58.5 8.5 58 12.5 55 12.5 C52 12.5 52.5 8 48 7.5 C41 7 34 8.5 28 7.5 C24.5 7 24 11 20.5 11 C17 11 16.5 7.5 12 7.5 C6.5 7.5 2 10.5 -1.5 15 Z"
        fill="url(#snow-fill)"
      />
      <path d="M8 4 C13 0.5 18 -0.5 24 -0.5" stroke="#ffffff" strokeWidth="1.4" fill="none" strokeLinecap="round" opacity=".9" />
    </svg>
  );
}

function SantaHat() {
  return (
    <svg className="santa-hat" viewBox="0 0 64 56" aria-hidden="true">
      <defs>
        <linearGradient id="hat-red" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#ff6b6b" />
          <stop offset="1" stopColor="#c81e2b" />
        </linearGradient>
      </defs>
      <path d="M10 40 C14 22 26 8 44 6 C50 5.5 56 9 58 16 C54 13 49 13 46 17 C41 24 42 33 50 40 Z" fill="url(#hat-red)" />
      <path d="M22 18 C30 11 38 9 44 9" stroke="#ffffff30" strokeWidth="2.2" fill="none" strokeLinecap="round" />
      <rect x="5" y="37" width="50" height="11" rx="5.5" fill="#f4f8ff" />
      <path d="M9 41 q4 -2 8 0 t8 0 t8 0 t8 0 t8 0" stroke="#d7e4f5" strokeWidth="1.4" fill="none" />
      <circle cx="56" cy="18" r="6.5" fill="#f4f8ff" />
      <circle cx="54" cy="16" r="2" fill="#ffffff" />
    </svg>
  );
}
