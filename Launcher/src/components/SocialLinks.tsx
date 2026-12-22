import { openUrl } from "@tauri-apps/plugin-opener";
import { motion } from "motion/react";
import { DISCORD, GITHUB, TWITTER } from "../lib/links";
import { DiscordMark, GithubMark, XMark } from "./Brands";

const LINKS = [
  { label: "GitHub", href: GITHUB, Mark: GithubMark, hover: "hover:border-white/25 hover:text-white" },
  { label: "X", href: TWITTER, Mark: XMark, hover: "hover:border-white/25 hover:text-white" },
  { label: "Discord", href: DISCORD, Mark: DiscordMark, hover: "hover:border-[#5865F2]/45 hover:text-[#9aa2ff]" },
];

export function SocialLinks() {
  return (
    <div className="social-row">
      {LINKS.map(({ label, href, Mark, hover }) => (
        <motion.button
          key={label}
          title={href ? label : `${label} coming soon`}
          disabled={!href}
          onClick={() => href && openUrl(href)}
          whileHover={href ? { y: -2 } : undefined}
          whileTap={href ? { scale: 0.94 } : undefined}
          transition={{ type: "spring", stiffness: 520, damping: 26 }}
          aria-label={label}
          className={`grid h-12 w-12 place-items-center rounded-xl border border-[var(--border)] bg-[color-mix(in_srgb,var(--card)_82%,transparent)] text-white/60 backdrop-blur-xl transition-colors duration-200 ${hover}`}
        >
          <Mark size={19} />
        </motion.button>
      ))}
    </div>
  );
}
