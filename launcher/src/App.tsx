import { open } from "@tauri-apps/plugin-dialog";
import { FolderSearch } from "lucide-react";
import { AnimatePresence, motion, MotionConfig } from "motion/react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Backdrop } from "./components/Backdrop";
import { ButtonEffects } from "./components/ButtonEffects";
import { Credits } from "./components/Credits";
import { Dialog } from "./components/Dialog";
import { Prerequisites } from "./components/Prerequisites";
import { Screen, SideRail } from "./components/SideRail";
import { TitleBar } from "./components/TitleBar";
import { api, onProgress, onStatus, Options, Progress, Report, Status, View } from "./lib/api";
import { Library } from "./screens/Library";
import { Play } from "./screens/Play";
import { Settings } from "./screens/Settings";

export default function App() {
  const [view, setView] = useState<View | null>(null);
  const [report, setReport] = useState<Report | null>(null);
  const [screen, setScreen] = useState<Screen>("play");
  const [status, setStatus] = useState<Status>({ state: "idle", message: "Ready" });
  const [focused, setFocused] = useState(() => document.hasFocus());
  useEffect(() => {
    const on = () => setFocused(true);
    const off = () => setFocused(false);
    window.addEventListener("focus", on);
    window.addEventListener("blur", off);
    return () => {
      window.removeEventListener("focus", on);
      window.removeEventListener("blur", off);
    };
  }, []);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [addBuild, setAddBuild] = useState(false);
  const [buildError, setBuildError] = useState("");
  const [prereqs, setPrereqs] = useState(false);
  const [credits, setCredits] = useState(false);
  const [notice, setNotice] = useState("");
  const saveTimer = useRef<number | undefined>(undefined);

  const refresh = useCallback(() => api.state().then(setView), []);

  useEffect(() => {
    refresh();
    api.report().then(setReport);
    const offs = [
      onProgress(setProgress),
      onStatus((s) => {
        setStatus(s);
        if (s.state === "idle" || s.state === "error") {
          setProgress(null);
          refresh();
        }
      }),
    ];
    const block = (e: MouseEvent) => e.preventDefault();
    document.addEventListener("contextmenu", block, true);
    return () => {
      offs.forEach((p) => p.then((off) => off()));
      document.removeEventListener("contextmenu", block, true);
    };
  }, [refresh]);

  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(""), 3500);
    return () => window.clearTimeout(t);
  }, [notice]);

  const changeOptions = (options: Options) => {
    if (!view) return;
    setView({ ...view, config: { ...view.config, options } });
    window.clearTimeout(saveTimer.current);
    saveTimer.current = window.setTimeout(() => {
      api.saveOptions(options).then(setView).catch((e) => setNotice(String(e)));
    }, 350);
  };

  const pickBuild = async () => {
    setBuildError("");
    const dir = await open({ directory: true, title: "Choose the folder with the game files and the exe" });
    if (typeof dir !== "string") return;
    try {
      setView(await api.setGameDir(dir));
      setAddBuild(false);
      setNotice("Build added. You're ready to launch.");
    } catch (e) {
      setBuildError(String(e));
    }
  };

  const pickDirectory = async () => {
    const dir = await open({ directory: true, title: "Where should Leila keep the engine, shaders and game data?" });
    if (typeof dir !== "string") return;
    try {
      const v = await api.setInstallDir(dir);
      setView(v);
      setNotice(`Leila now installs to ${v.config.installDir}`);
    } catch (e) {
      setNotice(String(e));
    }
  };

  const [starterAsk, setStarterAsk] = useState<null | "launch" | "build">(null);

  const answerStarter = async (yes: boolean) => {
    const then = starterAsk;
    setStarterAsk(null);
    if (!view) return;
    window.clearTimeout(saveTimer.current);
    setView(await api.saveOptions({ ...view.config.options, starterPipelines: yes }));
    if (then === "launch") void startLaunch();
    if (then === "build") void startBuild();
  };

  const launch = async () => {
    if (view && view.config.options.starterPipelines == null) return setStarterAsk("launch");
    await startLaunch();
  };

  const buildShaders = async () => {
    if (view && view.config.options.starterPipelines == null) return setStarterAsk("build");
    await startBuild();
  };

  const startLaunch = async () => {
    setStatus({ state: "preparing", message: "Getting ready" });
    setProgress({ stage: "start", label: "Getting ready", detail: "", current: 0, total: 0 });
    try {
      await api.launch();
    } catch (e) {
      setStatus({ state: "error", message: String(e) });
    }
  };

  const startBuild = async () => {
    setStatus({ state: "preparing", message: "Building shaders" });
    setProgress({ stage: "start", label: "Building shaders", detail: "", current: 0, total: 0 });
    try {
      await api.buildShaders();
    } catch (e) {
      setStatus({ state: "error", message: String(e) });
    }
  };

  const applyPreset = async (name: string) => {
    if (!view) return;
    const graphics = await api.preset(name);
    const o = view.config.options;
    const max = name === "max" ? { console: "series-s", dlss: o.dlss === "off" ? "off" : "ultraperformance", frameGen: "off", rayTracing: false, waterLight: false } : o.dlss === "ultraperformance" ? { dlss: "performance" } : {};
    changeOptions({ ...o, preset: name, graphics, ...max });
  };

  const applyRecommended = async () => {
    changeOptions(await api.recommended());
    setNotice("Suggested settings applied");
  };

  return (
    <MotionConfig reducedMotion="never">
      <div className="relative flex h-screen select-none flex-col overflow-hidden text-[var(--fg)]">
        <Backdrop still={status.state === "running" || !focused} />
        <ButtonEffects />
        <TitleBar />
        <div className="relative z-10 flex min-h-0 flex-1">
          <SideRail screen={screen} navigate={setScreen} version={view?.appVersion} />
          <main className="relative flex-1 overflow-hidden">
            <AnimatePresence mode="wait">
              <motion.div key={screen} initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.25, ease: "easeInOut" }} className="screen-stage">
                {view &&
                  (screen === "play" ? (
                    <Play
                      view={view}
                      report={report}
                      onOptions={changeOptions}
                      onPreset={(n) => void applyPreset(n)}
                      status={status}
                      progress={progress}
                      onLibrary={() => setScreen("library")}
                      onSettings={() => setScreen("settings")}
                      onPrerequisites={() => setPrereqs(true)}
                      onLaunch={() => void launch()}
                      onBuildShaders={() => void buildShaders()}
                      onStop={() => void api.stop()}
                    />
                  ) : screen === "library" ? (
                    <Library
                      view={view}
                      status={status}
                      onPlay={() => {
                        setScreen("play");
                        void launch();
                      }}
                      onAddBuild={() => setAddBuild(true)}
                      onDirectory={() => void pickDirectory()}
                      onPrerequisites={() => setPrereqs(true)}
                      onCredits={() => setCredits(true)}
                      onOpen={(w) => void api.openFolder(w).catch((e) => setNotice(String(e)))}
                    />
                  ) : (
                    <Settings
                      view={view}
                      report={report}
                      onChange={changeOptions}
                      onPreset={(n) => void applyPreset(n)}
                      onRecommended={() => void applyRecommended()}
                      onPreloadAgain={() => void api.preloadAgain().then(setView).then(() => setNotice("Shaders will be preloaded on the next launch"))}
                      onOpen={(w) => void api.openFolder(w).catch((e) => setNotice(String(e)))}
                      onCredits={() => setCredits(true)}
                    />
                  ))}
              </motion.div>
            </AnimatePresence>
          </main>
        </div>

        {addBuild && (
          <Dialog title="Add your build" onClose={() => setAddBuild(false)}>
            <div className="dialog-body">
              <p>Pick the folder with game_scarlett_master.exe.</p>
              <div className="folder-guide">{"Your game folder /   <- select this folder\n  game_scarlett_master.exe\n  the rest of the game's files"}</div>
              <p className="muted">Leila does not include the game. Use your own copy.</p>
              {buildError && <p className="inline-notice error">{buildError}</p>}
              <button className="primary-button" onClick={() => void pickBuild()}>
                <FolderSearch size={15} /> Choose folder
              </button>
            </div>
          </Dialog>
        )}

        {prereqs && (
          <Prerequisites
            progress={progress}
            onClose={() => {
              setPrereqs(false);
              refresh();
            }}
          />
        )}
        {credits && <Credits onClose={() => setCredits(false)} />}
        {starterAsk && (
          <Dialog title="Build pipelines ahead?" onClose={() => setStarterAsk(null)}>
            <div className="dialog-body">
              <p>
                Without this, your first game session builds what the game needs as you play: stutters, missing objects and grey textures
                until the next launch.
              </p>
              <p>
                Leila comes with a list of the pipelines the game uses while it loads and while you play. With it, they are built before your
                first session, so the first one plays like the second. The list holds names and settings only, no game files: the shaders come
                from your own copy.
              </p>
              <p className="muted">The first preload takes about 10 to 15 minutes longer, once. You can change this in Settings, Engine.</p>
              <div className="flex gap-2">
                <button className="primary-button" onClick={() => void answerStarter(true)}>
                  Yes, build them
                </button>
                <button className="secondary-button" onClick={() => void answerStarter(false)}>
                  No thanks
                </button>
              </div>
            </div>
          </Dialog>
        )}

        <AnimatePresence>
          {notice && (
            <motion.div
              initial={{ opacity: 0, y: 10 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: 10 }}
              className="panel fixed bottom-6 left-1/2 z-50 -translate-x-1/2 px-4 py-2.5 text-[12px]"
            >
              {notice}
            </motion.div>
          )}
        </AnimatePresence>
      </div>
    </MotionConfig>
  );
}
