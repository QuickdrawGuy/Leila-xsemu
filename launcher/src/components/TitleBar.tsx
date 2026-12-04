import { getCurrentWindow } from "@tauri-apps/api/window";
import { Minus, Square, X } from "lucide-react";

export function TitleBar() {
  const win = getCurrentWindow();
  return (
    <div
      data-tauri-drag-region
      className="relative z-50 flex h-8 shrink-0 select-none items-center justify-end border-b border-white/5 bg-black/20 px-2 backdrop-blur-2xl"
    >
      <span data-tauri-drag-region className="mr-auto text-[10px] tracking-wide text-white/50">
        LEILA
      </span>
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
      className={`grid h-7 w-9 place-items-center rounded-sm text-white/45 transition-colors duration-150 hover:text-white ${
        danger ? "hover:bg-red-600/90" : "hover:bg-white/10"
      }`}
    >
      {children}
    </button>
  );
}
