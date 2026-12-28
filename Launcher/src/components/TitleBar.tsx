import { getCurrentWindow } from "@tauri-apps/api/window";
import { Contrast, Moon, Snowflake, Minus, Square, X } from "lucide-react";

import { CornerLinks } from "./CornerLinks";
import { LanguageButton } from "./LanguageChoice";
import type { Theme } from "../lib/api";

const themes = [
  ["dark", "Dark", Moon],
  ["winter", "Winter", Snowflake],
  ["contrast", "High contrast", Contrast],
] as const;

export function TitleBar({ theme, onTheme, title, children }: { theme: Theme; onTheme: (t: Theme) => void; title?: string; children?: React.ReactNode }) {
  const win = getCurrentWindow();
  return (
    <div
      data-tauri-drag-region
      className="title-bar relative z-50 flex h-11 shrink-0 select-none items-center justify-end border-b border-white/5 bg-black/20 px-2 backdrop-blur-2xl"
    >
      <span data-tauri-drag-region className="shrink-0 text-[10px] tracking-wide brand-name">
        {title ?? "Leila v2.4"}
      </span>
      {children}
      <CornerLinks />
      <LanguageButton />
      <div role="group" aria-label="Launcher theme" className="theme-switch" data-row="Launcher theme" tabIndex={-1}>
        {themes.map(([id, name, Icon]) => (
          <button key={id} aria-pressed={theme === id} onClick={() => onTheme(id)}><Icon size={13} />{name}</button>
        ))}
      </div>
      <div className="flex items-center gap-0.5">
        <WinButton onClick={() => win.minimize()} label="Minimize">
          <Minus size={14} />
        </WinButton>
        <WinButton onClick={() => win.toggleMaximize()} label="Maximize">
          <Square size={11} />
        </WinButton>
        <WinButton onClick={() => win.close()} label="Close" danger>
          <X size={14} />
        </WinButton>
      </div>
    </div>
  );
}

function WinButton({ children, onClick, label, danger }: { children: React.ReactNode; onClick: () => void; label: string; danger?: boolean }) {
  return (
    <button
      aria-label={label}
      onClick={onClick}
      className={`grid h-7 w-9 place-items-center rounded-sm window-control transition-colors duration-150 ${
        danger ? "hover:bg-red-600/90" : "hover:bg-white/10"
      }`}
    >
      {children}
    </button>
  );
}
