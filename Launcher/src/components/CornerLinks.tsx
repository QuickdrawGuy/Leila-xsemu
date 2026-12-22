import { openUrl } from "@tauri-apps/plugin-opener";
import { Coffee } from "lucide-react";
import { motion } from "motion/react";
import { DISCORD, KOFI } from "../lib/links";
import { DiscordMark } from "./Brands";

const LINKS = [
  { label: "Buy me a coffee", href: KOFI, icon: <Coffee size={17} />, hover: "hover:border-[#FF5E5B]/50 hover:text-[#ff8c8a]" },
  { label: "Discord", href: DISCORD, icon: <DiscordMark size={17} />, hover: "hover:border-[#5865F2]/50 hover:text-[#9aa2ff]" },
];

export function CornerLinks() {
  return (
    <div className="corner-links flex gap-2">
      {LINKS.map(({ label, href, icon, hover }) => (
        <motion.button
          key={label}
          title={label}
          aria-label={label}
          onClick={() => openUrl(href)}
          whileHover={{ y: -2 }}
          whileTap={{ scale: 0.94 }}
          transition={{ type: "spring", stiffness: 520, damping: 26 }}
          className={`grid h-10 w-10 place-items-center rounded-xl border border-[var(--border)] bg-[color-mix(in_srgb,var(--card)_82%,transparent)] text-white/70 backdrop-blur-xl transition-colors duration-200 ${hover}`}
        >
          {icon}
        </motion.button>
      ))}
    </div>
  );
}
