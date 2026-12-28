import { art } from "../lib/art";
import { ArrowUpRight, FolderCog, FolderOpen, FolderPlus, HardDrive, ListChecks, MoreHorizontal, Play, Plus, Users } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useState } from "react";
import poster from "../assets/card-art.jpg";
import { GlowCard } from "../components/GlowCard";
import { SocialLinks } from "../components/SocialLinks";
import { Status, View } from "../lib/api";
import { versionName } from "../lib/version";

const cover = art.cover;

export function Library({
  view,
  status,
  onPlay,
  onAddBuild,
  onDirectory,
  onPrerequisites,
  onCredits,
  onOpen,
}: {
  view: View;
  status: Status;
  onPlay: () => void;
  onAddBuild: () => void;
  onDirectory: () => void;
  onPrerequisites: () => void;
  onCredits: () => void;
  onOpen: (which: string) => void;
}) {
  const hasBuild = Boolean(view.config.gameDir);
  const busy = status.state === "running" || status.state === "preparing";
  const name = view.config.gameDir?.split(/[\\/]/).filter(Boolean).pop() ?? "";
  const [menu, setMenu] = useState(false);
  const act = (f: () => void) => {
    setMenu(false);
    f();
  };

  useEffect(() => {
    if (!menu) return;
    const close = (e: MouseEvent) => {
      if (!(e.target as Element).closest(".shelf-menu-anchor")) setMenu(false);
    };
    document.addEventListener("mousedown", close);
    return () => document.removeEventListener("mousedown", close);
  }, [menu]);

  return (
    <div className="page library-page">

      <div className="library-shelf" data-row="build" tabIndex={-1}>
        {hasBuild ? (
          <GlowCard className="shelf-item" beam>
            <div className="shelf-item-inner">
              <button className="shelf-art" aria-label="Launch build" disabled={busy || !view.engineBundled} onClick={onPlay}>
                {cover ? <img src={cover} alt="" /> : <img className="shelf-art-poster" src={poster} alt="" />}
                <span className="shelf-art-shade" />
                {status.state === "running" ? (
                  <span className="shelf-art-state">
                    <span className="launch-dot" /> Running
                  </span>
                ) : status.state === "preparing" ? (
                  <span className="shelf-art-state">
                    <span className="launch-spinner" /> Getting ready
                  </span>
                ) : (
                  <span className="shelf-art-play">
                    <Play size={20} fill="currentColor" />
                  </span>
                )}
              </button>
              <div className="shelf-info">
                <div className="shelf-title">
                  <h3 title={view.config.gameDir ?? undefined}>{name}</h3>
                  <p title={view.config.gameDir ?? undefined}>{view.config.gameDir}</p>
                </div>
                <div className="shelf-rule" />
                <ul className="shelf-facts">
                  <li>
                    <i className={view.engineBundled ? "ok" : "warn"} /> <span>Status</span> <b>{view.engineBundled ? "Build added" : "Engine missing"}</b>
                  </li>
                  <li>
                    <i /> <span>Executable</span> <b>game_scarlett_master.exe</b>
                  </li>
                  <li>
                    <i className="ok" /> <span>Version</span> <b>{versionName(view.appVersion)}</b>
                  </li>
                </ul>
                <div className="shelf-foot">
                  <div className="shelf-menu-anchor">
                    <button className={`shelf-dots ${menu ? "open" : ""}`} onClick={() => setMenu(!menu)} aria-label="Build actions">
                      <MoreHorizontal size={16} />
                    </button>
                    <AnimatePresence>
                      {menu && (
                        <motion.div className="shelf-menu" initial={{ opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: 6 }} transition={{ duration: 0.12 }}>
                          <p>{name}</p>
                          <button onClick={() => act(() => onOpen("build"))}>
                            Open folder <FolderOpen size={13} />
                          </button>
                          <button disabled={busy} onClick={() => act(onAddBuild)}>
                            Change build <FolderPlus size={13} />
                          </button>
                          <button onClick={() => act(onPrerequisites)}>
                            Check this PC <ListChecks size={13} />
                          </button>
                        </motion.div>
                      )}
                    </AnimatePresence>
                  </div>
                </div>
              </div>
            </div>
          </GlowCard>
        ) : (
          <GlowCard className="shelf-item shelf-empty" beam onClick={onAddBuild}>
            <div className="shelf-empty-inner">
              <span className="shelf-plus">
                <Plus size={22} />
              </span>
              <h3>Add your build</h3>
              <p>Pick the folder with game_scarlett_master.exe.</p>
            </div>
          </GlowCard>
        )}
      </div>

      <div className="library-grid">
        <section className="library-tile" data-row="Install directory" tabIndex={-1}>
          <HardDrive size={19} />
          <h3>Install directory</h3>
          <p>Where Leila keeps its files, saves and logs. You can move them or use a folder you already have.</p>
          <small title={view.config.installDir}>{view.config.installDir}</small>
          <div className="library-tile-actions">
            <button className="secondary-button" disabled={busy} onClick={onDirectory}>
              <FolderCog size={15} /> Change
            </button>
            <button className="settings-link-inline" onClick={() => onOpen("install")}>
              Open <ArrowUpRight size={13} />
            </button>
          </div>
        </section>

        <section className="library-tile" data-row="Prerequisites" tabIndex={-1}>
          <ListChecks size={19} />
          <h3>Prerequisites</h3>
          <p>Checks runtime, memory and storage.</p>
          <div className="library-tile-actions">
            <button className="secondary-button" onClick={onPrerequisites}>
              <ListChecks size={15} /> Check this PC
            </button>
          </div>
        </section>

        <section className="library-tile" data-row="Community" tabIndex={-1}>
          <Users size={19} />
          <h3>Community</h3>
          <p>News, help and bug reports.</p>
          <SocialLinks />
          <div className="library-tile-actions">
            <button className="settings-link-inline" onClick={onCredits}>
              Credits <ArrowUpRight size={13} />
            </button>
          </div>
        </section>
      </div>

      <p className="muted about-fineprint library-fineprint">
        Leila does not provide the game or any of its files. All trademarks belong to their owners. Leila is not affiliated with, endorsed by or connected to the makers of the game.
      </p>
    </div>
  );
}
