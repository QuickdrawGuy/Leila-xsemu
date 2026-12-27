import { AppWindow, CircleHelp, Keyboard, Search, SlidersHorizontal, Sparkles, TriangleAlert, Wrench, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import type { Report, View } from "../lib/api";
import type { Target } from "../lib/issues";
import { buildIndex, Entry, Kind, placeOf, prepare, search } from "../lib/search";
import { say, useLanguage } from "../text/say";
import { usePresets } from "./PresetPicker";

const ICONS: Record<Kind, typeof Search> = {
  Setting: SlidersHorizontal, Preset: Sparkles, Fix: Wrench, Issue: TriangleAlert, Help: CircleHelp, Key: Keyboard, Page: AppWindow,
};
const NAMES: Record<Kind, string> = {
  Setting: "Setting", Preset: "Preset", Fix: "Fix", Issue: "Common issue", Help: "Help", Key: "Key", Page: "Page",
};
const OFTEN = ["Performance preset", "Frame generation", "Upscaler", "NVIDIA Reflex 2 (Frame Warp)", "Frame rate limit", "New in this update"];

export function SearchBar({ view, report, onGo }: { view: View; report: Report | null; onGo: (target: Target) => void }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [at, setAt] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const before = useRef<HTMLElement | null>(null);
  const { list: presets } = usePresets(view.config.options, view.presets);
  const gpu = report?.specs.gpu;
  const { fixes } = view;
  const spoken = useLanguage();
  const index = useMemo(() => prepare(buildIndex({ presets, fixes, gpu }), say), [presets, fixes, gpu, spoken]);
  const asked = query.trim();
  const { entries, near } = useMemo(() => (open ? search(index, asked) : { entries: [], near: false }), [index, asked, open]);
  const often = useMemo(() => OFTEN.flatMap((title) => index.find((i) => i.entry.title === title)?.entry ?? []), [index]);
  const shown = asked ? entries : often;
  const help: Entry = { title: "Open Help", kind: "Help", path: ["Answers to common questions"], target: { to: "help" } };
  const lines = asked && near ? [...shown, help] : shown;
  const active = lines[Math.min(at, lines.length - 1)];

  useEffect(() => {
    const key = (e: KeyboardEvent) => {
      if (!e.ctrlKey || e.altKey || e.shiftKey || e.metaKey || (e.code !== "KeyF" && e.key.toLowerCase() !== "f")) return;
      e.preventDefault();
      if (document.querySelector("dialog[open]")) return;
      input.current?.focus();
      input.current?.select();
      setOpen(true);
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, []);
  useEffect(() => {
    list.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" });
  }, [at, asked, open]);

  const pick = (entry: Entry) => {
    setOpen(false);
    setQuery("");
    input.current?.blur();
    onGo(entry.target);
  };
  const keys = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) {
      e.preventDefault();
      if (!open) setOpen(true);
      else if (lines.length) setAt((Math.min(at, lines.length - 1) + step + lines.length) % lines.length);
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (open && active) pick(active);
      else setOpen(true);
    } else if (e.key === "Escape") {
      e.preventDefault();
      setOpen(false);
      const back = before.current;
      if (back?.isConnected && back !== document.body) back.focus();
      else input.current?.blur();
    }
  };

  return (
    <div className="search-bar" role="search" onBlur={(e) => { if (!e.currentTarget.contains(e.relatedTarget)) setOpen(false); }}>
      <label>
        <Search size={14} aria-hidden="true" />
        <input ref={input} type="text" role="combobox" aria-label="Search the launcher" aria-expanded={open} aria-controls="search-list" aria-autocomplete="list"
          aria-activedescendant={open && active ? `search-${lines.indexOf(active)}` : undefined} spellCheck={false} autoComplete="off"
          placeholder="Search settings, fixes and help" value={query}
          onFocus={(e) => { before.current = e.relatedTarget as HTMLElement | null; setAt(0); setOpen(true); }}
          onClick={() => setOpen(true)}
          onChange={(e) => { setQuery(e.target.value); setAt(0); setOpen(true); }}
          onKeyDown={keys} />
        {query ? (
          <button type="button" aria-label="Clear the search" tabIndex={-1} onMouseDown={(e) => e.preventDefault()} onClick={() => { setQuery(""); setAt(0); input.current?.focus(); }}><X size={13} /></button>
        ) : <kbd>Ctrl+F</kbd>}
      </label>
      {open && (
        <div className="search-panel" onMouseDown={(e) => e.preventDefault()}>
          <p role="status">{!asked ? "Players often look for" : near ? "Nothing found with these words. The closest ones:" : `${lines.length} found`}</p>
          <div id="search-list" ref={list} role="listbox" aria-label="Search results">
            {lines.map((entry, i) => {
              const Icon = ICONS[entry.kind];
              return (
                <div key={placeOf(entry.target)} id={`search-${i}`} role="option" aria-selected={entry === active} className="search-hit"
                  onMouseMove={() => { if (i !== at) setAt(i); }} onClick={() => pick(entry)}>
                  <Icon size={15} aria-hidden="true" />
                  <div>
                    <strong>{entry.title}</strong>
                    {entry.hint && <small>{entry.hint}</small>}
                    <span>{entry.path.join(" › ")}</span>
                  </div>
                  <i>{NAMES[entry.kind]}</i>
                </div>
              );
            })}
          </div>
          <footer aria-hidden="true"><kbd>↑</kbd><kbd>↓</kbd> choose <kbd>Enter</kbd> open <kbd>Esc</kbd> close</footer>
        </div>
      )}
    </div>
  );
}
