import { open } from "./text/dialog";
import { FolderSearch, X } from "lucide-react";
import { AnimatePresence, motion, MotionConfig } from "motion/react";
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { Backdrop } from "./components/Backdrop";
import { ButtonEffects } from "./components/ButtonEffects";
import { Credits } from "./components/Credits";
import { PcPicker } from "./components/PcPicker";
import { Dialog, Problem } from "./components/Dialog";
import { Prerequisites } from "./components/Prerequisites";
import { ReportDialog } from "./components/ReportDialog";
import { SearchBar } from "./components/SearchBar";
import { Screen, SideRail } from "./components/SideRail";
import { TitleBar } from "./components/TitleBar";
import { versionName } from "./lib/version";
import { api, Bring, Check, InstallCheck, onMode, onProgress, onStatus, Options, Pc, Progress, Report, Status, Theme, View, Wish } from "./lib/api";
import { Fixes } from "./screens/Fixes";
import { Help } from "./screens/Help";
import { Library } from "./screens/Library";
import { FirstWish } from "./components/FirstWish";
import { Play } from "./screens/Play";
import { Settings } from "./screens/Settings";
import type { EnhancementChange } from "./lib/api";
import type { Target } from "./lib/issues";
import { Jump, useJump } from "./lib/reveal";

const Controls = lazy(() => import("./screens/Controls"));
const Workshop = lazy(() => import("./screens/Workshop"));

export default function App() {
  const [selectedTheme, setTheme] = useState<Theme>();
  const [view, setView] = useState<View | null>(null);
  const [report, setReport] = useState<Report | null>(null);
  const [screen, showScreen] = useState<Screen>("play");
  const [jump, setJump] = useState<Jump>({ tab: "preset", row: "" });
  const setScreen = (next: Screen, tab = "preset", row = "", pad = false) => {
    setJump({ tab, row, pad });
    showScreen(next);
  };
  useJump(jump, screen);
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
  const [pickPc, setPickPc] = useState(false);
  const [addBuild, setAddBuild] = useState(false);
  const [buildError, setBuildError] = useState("");
  const [preflight, setPreflight] = useState<{ checks: Check[] } | null>(null);
  const [prereqs, setPrereqs] = useState(false);
  const [tips, setTips] = useState(0);
  const [credits, setCredits] = useState(false);
  const [reporting, setReporting] = useState(false);
  const [closing, setClosing] = useState<"stop" | "close" | null>(null);
  const [ending, setEnding] = useState(false);
  const [asking, setAsking] = useState<"question" | "waiting" | null>(null);
  const [copyText, setCopyText] = useState("");
  const [notice, setNotice] = useState("");
  const [problem, setProblem] = useState("");
  const [moveTo, setMoveTo] = useState<InstallCheck | null>(null);
  const [moving, setMoving] = useState(false);
  const [importing, setImporting] = useState(false);
  const saving = useRef(Promise.resolve());
  const flush = useCallback(() => saving.current, []);
  const [enhancing, setEnhancing] = useState(false);
  const revision = useRef(0);

  const theme = selectedTheme ?? view?.config.theme ?? "dark";
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);
  const changeTheme = (next: Theme) => {
    setTheme(next);
    api.setTheme(next).catch((e) => {
      setTheme(theme);
      setProblem(String(e));
    });
  };

  const refresh = useCallback(() => {
    const before = revision.current;
    return api.state().then((next) => setView((now) => (now && before !== revision.current ? { ...next, config: { ...next.config, options: now.config.options } } : next)));
  }, []);

  const workshopChanged = useCallback(() => {
    revision.current++;
    saving.current = saving.current.catch(() => {}).then(refresh).catch(() => {});
  }, [refresh]);

  const countTips = useCallback((checks: Check[]) => setTips(checks.filter(c => !c.ok && !c.required && !["dlss", "ram-advice"].includes(c.id)).length), []);
  useEffect(() => {
    if (!prereqs) api.prerequisites().then(countTips).catch(() => {});
  }, [prereqs, countTips, view?.config.gameDir, view?.config.installDir]);

  useEffect(() => {
    let heard = false;
    const hear = (s: Status) => {
        heard = true;
        if (s.code === "permission") {
          setAsking("question");
          setStatus({ state: "preparing", message: "Waiting for your answer" });
          setProgress({ stage: "check", label: "One question first", detail: "", current: 0, total: 0 });
          return;
        }
        setStatus(s);
        if (s.state === "idle" || s.state === "error") {
          setProgress(null);
          refresh();
          api.report().then(setReport);
        }
    };
    api.state().then((next) => {
      setView(next);
      if (next.status && next.status.state !== "idle" && !heard) hear(next.status);
    });
    api.report().then(setReport);
    const offs = [
      onProgress(setProgress),
      onMode((mode) => setView((v) => v && { ...v, mode })),
      onStatus(hear),
    ];
    const block = (e: MouseEvent) => e.preventDefault();
    document.addEventListener("contextmenu", block, true);
    return () => {
      offs.forEach((p) => p.then((off) => off()));
      document.removeEventListener("contextmenu", block, true);
    };
  }, [refresh]);

  useEffect(() => {
    api.removeOlder().then((count) => {
      if (count) setNotice(`Older versions of Leila moved to the Recycle Bin: ${count}`);
    }).catch(() => {});
  }, []);

  useEffect(() => {
    if (!notice) return;
    const t = window.setTimeout(() => setNotice(""), Math.max(3500, notice.length * 70));
    return () => window.clearTimeout(t);
  }, [notice]);

  const changeOptions = (options: Options) => {
    if (!view) return;
    setView({ ...view, config: { ...view.config, options } });
    const ticket = ++revision.current;
    saving.current = saving.current.catch(() => {}).then(async () => {
      if (ticket !== revision.current) return;
      const saved = await api.saveOptions(options);
      if (ticket === revision.current) setView(saved);
    });
    saving.current.catch((e) => {
      if (ticket === revision.current) {
        setProblem(`Could not save settings. ${String(e)}`);
        saving.current = api.state().then(saved => {
          if (ticket === revision.current) setView(saved);
        });
      }
    });
  };

  const changeEnhancement = (action: EnhancementChange) => {
    setEnhancing(true);
    saving.current = saving.current.then(() => api.changeEnhancement(action)).then(setView)
      .finally(() => setEnhancing(false));
    saving.current.catch((e) => {
      setProblem(String(e));
      saving.current = refresh();
    });
  };

  const pickBuild = async () => {
    setBuildError("");
    const dir = await open({ directory: true, title: "Choose the folder with the game files and the exe" });
    if (typeof dir !== "string") return;
    try {
      const [next, found] = await api.setGameDir(dir);
      setView(next);
      setAddBuild(false);
      setNotice(found ? `The game is in ${found}, so Leila uses that folder.` : "Build added. You're ready to launch.");
    } catch (e) {
      setBuildError(String(e));
    }
  };

  const pickDirectory = async () => {
    const dir = await open({ directory: true, title: "Where should Leila keep its files and saves?" });
    if (typeof dir !== "string") return;
    try {
      setMoveTo(await api.checkInstallDir(dir));
    } catch (e) {
      setProblem(String(e));
    }
  };

  const changeInstall = async (bring: Bring) => {
    if (!moveTo) return;
    setProblem("");
    setMoving(true);
    try {
      const [v, { left, spare }] = await api.setInstallDir(moveTo.dir, bring, moveTo.official);
      setView(v);
      setMoveTo(null);
      setNotice([
        `Leila now uses ${v.config.installDir}.`,
        bring === "copy" && `Your saves were copied. The old folder ${view?.config.installDir} was not changed.`,
        bring === "add" && `Your newer saves were added. The old folder ${view?.config.installDir} was not changed.`,
        bring === "use" && moveTo.hasSaves && `It uses the saves in that folder. The old folder ${view?.config.installDir} was not changed.`,
        spare && `A spare copy of your saves is in ${spare}.`,
        left.length && `Remove ${left.join(", ")} from the old folder yourself if you no longer need them.`,
      ].filter(Boolean).join(" "));
    } catch (e) {
      setProblem(String(e));
    } finally {
      setMoving(false);
      setProgress(null);
    }
  };

  const changeLogs = async (pick: boolean) => {
    const dir = pick ? await open({ directory: true, title: "Where should Leila write its logs?" }) : null;
    if (pick && typeof dir !== "string") return;
    try {
      const v = await api.setLogsDir(dir);
      setView(v);
      setNotice(`Logs now go to ${v.logsDir}`);
    } catch (e) {
      setProblem(String(e));
    }
  };

  const importOfficial = async (accept: boolean) => {
    setImporting(true);
    try {
      const message = await api.importOfficial(accept);
      if (message) setNotice(message);
    } catch (e) {
      setProblem(String(e));
    } finally {
      setImporting(false);
      void refresh();
    }
  };

  const presetApplied = (options: Options) => {
    revision.current++;
    setView((v) => v && { ...v, config: { ...v.config, options } });
    saving.current = refresh().catch(() => {});
  };

  const prepare = async () => {
    setScreen("play");
    setStatus({ state: "preparing", message: "Checking this PC" });
    setProgress({ stage: "check", label: "Checking this PC", detail: "", current: 0, total: 0 });
    try {
      await saving.current;
      const checks = await api.prerequisites();
      countTips(checks);
      if (checks.some(c => !c.ok && c.required)) {
        setPreflight({ checks });
        return;
      }
      await start();
    } catch (e) {
      setProgress(null);
      setStatus({ state: "error", message: String(e) });
    }
  };

  const dismissCheck = () => {
    setPreflight(null);
    setProgress(null);
    setStatus({ state: "idle", message: "Ready" });
    void refresh();
  };

  const start = async () => {
    setPreflight(null);
    setStatus({ state: "preparing", message: "Getting ready" });
    setProgress({ stage: "start", label: "Getting ready", detail: "", current: 0, total: 0 });
    try {
      await api.launch();
    } catch (e) {
      setProgress(null);
      setStatus({ state: "error", message: String(e) });
    }
  };

  const cancelStart = () => {
    setProgress((p) => p && { ...p, label: "Cancelling", detail: "" });
    void api.stop().catch(() => {});
  };

  const answerPermission = async (allow: boolean) => {
    setAsking("waiting");
    try {
      await (allow ? api.raiseShaderHeap() : api.skipShaderHeap());
    } catch {
      await api.skipShaderHeap().catch(() => {});
    }
    setAsking(null);
    await start();
  };

  const closeGame = async () => {
    setEnding(true);
    try {
      if (closing === "stop") await api.stop();
      else {
        await api.closeGame();
        setStatus({ state: "idle", message: "Ready" });
        void refresh();
      }
    } catch (e) {
      setProblem(String(e));
    } finally {
      setEnding(false);
      setClosing(null);
    }
  };
  useEffect(() => {
    if (closing === "stop" && status.state !== "running") setClosing(null);
  }, [closing, status.state]);

  const diagnostics = async () => {
    if (!view) return;
    const { config: { options: o }, mode } = view;
    const spec = report?.specs;
    const lines = [
      `${versionName(view.appVersion)} · engine ${view.engineBuild || view.engineVersion || "missing"}`,
      spec?.os, spec?.cpu,
      `${spec?.gpu?.name ?? "Unknown GPU"} · ${spec?.gpu?.vramMb ?? "?"} MB VRAM${spec?.gpu?.sharedMb ? ` · ${spec?.gpu?.sharedMb} MB shared` : ""} · ${spec?.ramMb ?? "?"} MB RAM`,
      `${view.presets?.current ?? o.preset} · ${o.console} · ${o.resolution} · RT moving ${o.graphics.levels?.rt_dynamic_shadows ?? o.rtShadows} · textures ${o.textureAuto ? "auto" : o.textureNear ? "near" : -o.textureDetail}`,
      `${mode.up} ${o.dlss} · FG ${mode.times ? mode.kind + " " + mode.times + "x" : "off"}`,
      status.state === "error" && status.message,
    ];
    let text = lines.filter(Boolean).join("\n");
    for (const path of [view.config.gameDir, view.config.installDir]) {
      if (path) text = text.replaceAll(path, "[folder]");
    }
    try {
      await navigator.clipboard.writeText(text);
      setNotice("Diagnostics copied. Review before sharing.");
    } catch {
      setCopyText(text);
    }
  };

  const openFolder = (which: string) => void api.openFolder(which).catch(e => setProblem(String(e)));

  const go = (target: Target) => {
    switch (target.to) {
      case "fix": return setScreen("fixes", undefined, target.id);
      case "settings": return setScreen("settings", target.tab, target.row);
      case "help": return setScreen("help", undefined, target.topic);
      case "play":
      case "library":
      case "workshop": return setScreen(target.to, undefined, target.row);
      case "controls": return setScreen("controls", undefined, target.row, target.pad);
      case "fixes": return setScreen("fixes");
      case "theme": return setJump({ ...jump, row: "Launcher theme" });
      case "credits": return setCredits(true);
      case "check": return setPrereqs(true);
      case "report": return setReporting(true);
      case "driver": return void api.fix("driver").catch(e => setProblem(String(e)));
    }
  };

  const resetFixes = async () => {
    try {
      await saving.current;
      changeOptions(await api.resetFixes());
      await saving.current;
      setNotice("All fixes reset to recommended settings");
    } catch (e) {
      setProblem(String(e));
    }
  };

  const answerWish = async (wish: Wish | null) => {
    setProblem("");
    try {
      await saving.current;
      const next = await api.firstWish(wish);
      revision.current++;
      setView(next);
    } catch (e) {
      setProblem(String(e));
    }
  };

  const applyComputer = async (choice: Pc | null) => {
    await saving.current;
    const updated = await api.applyPc(choice);
    setView(updated);
    if (choice) {
      setNotice("Suggested settings applied. You can change any of them.");
    }
  };

  const resetOptions = async () => {
    try {
      await saving.current;
      presetApplied(await api.presetsReset());
      await saving.current;
      setNotice("Options reset for this PC. If you had made your own, they are kept as My settings under Preset.");
    } catch (e) {
      setProblem(String(e));
    }
  };

  return (
    <MotionConfig reducedMotion="user">
      <Problem.Provider value={{ text: problem, close: () => setProblem("") }}>
      <div className="relative flex h-screen select-none flex-col overflow-hidden text-[var(--fg)]">
        <Backdrop theme={theme} still={status.state === "running" || !focused} />
        <ButtonEffects />
        <TitleBar theme={theme} onTheme={changeTheme} title={view?.testBuild ? view.title : versionName(view?.appVersion)}>
          {view && <SearchBar view={view} report={report} onGo={go} />}
        </TitleBar>
        <div className="relative z-10 flex min-h-0 flex-1">
          <SideRail winter={theme === "winter"} screen={screen} navigate={(next) => setScreen(next)} version={view?.appVersion} />
          <main className="relative flex-1 overflow-hidden" inert={enhancing}>
            <AnimatePresence mode="wait">
              <motion.div key={screen} initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.25, ease: "easeInOut" }} data-screen={screen} className="screen-stage">
                {view &&
                  (screen === "play" ? (
                    <Play
                      view={view}
                      report={report}
                      onOptions={changeOptions}
                      onPresetApplied={presetApplied}
                      onRated={(next) => { revision.current++; setView(next); }}
                      flush={flush}
                      status={status}
                      progress={progress}
                      tips={tips}
                      onLibrary={() => setScreen("library")}
                      onSettings={() => setScreen("settings")}
                      onCustom={() => setScreen("settings", "display")}
                      onPrerequisites={() => setPrereqs(true)}
                      onFixes={() => setScreen("fixes")}
                      onGo={go}
                      onLaunch={() => void prepare()}
                      onStop={() => status.state === "running" ? setClosing("stop") : cancelStart()}
                      onClose={() => setClosing("close")}
                      onLogs={() => openFolder("logs")}
                      onCopy={() => void diagnostics()}
                    />
                  ) : screen === "controls" ? (
                    <Suspense fallback={<p className="page muted">Loading controls…</p>}>
                      <Controls key={view.config.installDir} jump={jump} keyboardEnabled={view.config.options.mouseKeyboard}
                        locked={status.state === "running" || status.state === "preparing"} />
                    </Suspense>
                  ) : screen === "fixes" ? (
                    <Fixes
                      view={view}
                      report={report}
                      locked={status.state === "running" || status.state === "preparing"}
                      onChange={changeOptions}
                      onReset={() => void resetFixes()}
                    />
                  ) : screen === "help" ? (
                    <Help onOpen={() => openFolder("logs")} onCopy={() => void diagnostics()} onCheck={() => setPrereqs(true)} onReport={() => setReporting(true)} />
                  ) : screen === "workshop" ? (
                    <Suspense fallback={<p className="page muted">Loading the Workshop…</p>}>
                      <Workshop jump={jump} locked={status.state === "running" || status.state === "preparing"} onNotice={setNotice} onProblem={setProblem} flush={flush} onChanged={workshopChanged}
                        told={view.config.dismissed.includes("workshop-own-file")}
                        onTold={() => setView((v) => v && { ...v, config: { ...v.config, dismissed: [...v.config.dismissed, "workshop-own-file"] } })} />
                    </Suspense>
                  ) : screen === "library" ? (
                    <Library
                      view={view}
                      status={status}
                      onPlay={() => {
                        setScreen("play");
                        void prepare();
                      }}
                      onAddBuild={() => setAddBuild(true)}
                      onDirectory={() => void pickDirectory()}
                      onPrerequisites={() => setPrereqs(true)}
                      onCredits={() => setCredits(true)}
                      onOpen={openFolder}
                      onNotice={setNotice}
                      onProblem={setProblem}
                    />
                  ) : (
                    <Settings
                      jump={jump}
                      onShow={(tab, row) => setScreen("settings", tab, row)}
                      view={view}
                      onEnhance={changeEnhancement}
                      report={report}
                      onChange={changeOptions}
                      onPresetApplied={presetApplied}
                      onPickPc={() => setPickPc(true)}
                      onResetPc={focus => {
                        const pc = view.config.myPc;
                        if (pc) void applyComputer({ ...pc, focus: focus ?? pc.focus }).catch(e => setProblem(String(e)));
                      }}
                      onReset={() => void resetOptions()}
                      flush={flush}
                      locked={status.state === "running" || status.state === "preparing"}
                      onCopy={() => void diagnostics()}
                      onReport={() => setReporting(true)}
                      onOpen={openFolder}
                      onCredits={() => setCredits(true)}
                      onDirectory={() => void pickDirectory()}
                      onLogsDir={(pick) => void changeLogs(pick)}
                    />
                  ))}
              </motion.div>
            </AnimatePresence>
          </main>
        </div>

        {view?.config.askWish && !(view.config.offerImport && view.importFrom) && <FirstWish onAnswer={answerWish} />}

        {view && !view.config.askWish && (pickPc || view.config.showPicker) && !(view.config.offerImport && view.importFrom) && (
          <PcPicker saved={view.config.myPc} first={view.config.showPicker} onApply={applyComputer} onClose={() => setPickPc(false)} />
        )}

        {addBuild && (
          <Dialog title="Add your build" onClose={() => setAddBuild(false)}>
            <div className="dialog-body">
              <p>Pick the folder with game_scarlett_master.exe.</p>
              <div className="folder-guide">{"Your game folder /   <- select this folder\n  game_scarlett_master.exe\n  the rest of the game's files"}</div>
              <p className="muted">Leila does not provide any game files.</p>
              {buildError && <p className="inline-notice error">{buildError}</p>}
              <button className="primary-button" onClick={() => void pickBuild()}>
                <FolderSearch size={15} /> Choose folder
              </button>
            </div>
          </Dialog>
        )}

        {copyText && (
          <Dialog title="Copy diagnostics" onClose={() => setCopyText("")}>
            <div className="dialog-body">
              <p>Clipboard access is unavailable. Select the text and press Ctrl+C.</p>
              <textarea className="copy-text" aria-label="Diagnostics" readOnly rows={8} onFocus={e => e.target.select()} value={copyText} />
            </div>
          </Dialog>
        )}
        {preflight && (
          <Prerequisites progress={progress} onClose={dismissCheck} initial={preflight.checks}
            nextLabel="Launch"
            onContinue={() => void start()} />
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
        {asking && (
          <Dialog title="Windows will ask for permission" onClose={() => { if (asking === "question") { setAsking(null); dismissCheck(); } }}>
            <div className="dialog-body">
              <p>Leila can give shaders more room on your NVIDIA card, which helps avoid crashes. Windows asks once, in its own window. If you say No, the game still starts.</p>
              {asking === "waiting" && <p className="inline-notice">Look for the Windows question. It may be behind this window or on the taskbar.</p>}
              <div className="check-actions">
                <button className="primary-button" disabled={asking === "waiting"} onClick={() => void answerPermission(true)}>{asking === "waiting" ? "Waiting..." : "Continue"}</button>
                <button className="secondary-button" disabled={asking === "waiting"} onClick={() => void answerPermission(false)}>Play without it</button>
              </div>
            </div>
          </Dialog>
        )}
        {closing && (
          <Dialog title="Close the game?" onClose={() => !ending && setClosing(null)}>
            <div className="dialog-body">
              <p>Anything you did not save in the game is lost.</p>
              <div className="check-actions">
                <button className="primary-button" disabled={ending} onClick={() => void closeGame()}>{ending ? "Closing..." : "Close the game"}</button>
                <button className="secondary-button" disabled={ending} onClick={() => setClosing(null)}>Go back</button>
              </div>
            </div>
          </Dialog>
        )}
        {reporting && <ReportDialog onClose={() => setReporting(false)} />}
        {credits && <Credits onClose={() => setCredits(false)} />}
        {moveTo && (
          <Dialog title="Change install folder" onClose={() => !moving && setMoveTo(null)}>
            <div className="dialog-body">
              <p>New folder:</p>
              <div className="folder-guide">{moveTo.dir}</div>
              {moveTo.cloud && (
                <p className="inline-notice">This folder is inside OneDrive, which can lock or remove files while you play. A folder outside it is safer.</p>
              )}
              {moveTo.official && (
                <p className="inline-notice error">
                  This is your official Leila install. This build would share its saves, and it will not unpack its engine over the official one. Continue only if you mean it.
                </p>
              )}
              {moveTo.hasSaves || moveTo.official ? (
                <>
                  {moveTo.hasSaves && <p>This folder already has saves.</p>}
                  <button className="primary-button" disabled={moving} onClick={() => void changeInstall("use")}>{moveTo.hasSaves ? "Use the saves in that folder" : "Use this folder"}</button>
                  <p className="muted">Nothing is copied. Your saves in {view?.config.installDir} stay there.</p>
                  {moveTo.hasSaves && moveTo.hasData && !moveTo.official && (
                    <>
                      <button className="secondary-button" disabled={moving} onClick={() => void changeInstall("add")}>Add my newer saves</button>
                      <p className="muted">Where both folders have the same save, the newer one replaces the older one. An autosave from a new game can replace an older autosave. Leila makes a backup of that folder's saves first.</p>
                    </>
                  )}
                </>
              ) : moveTo.hasData ? (
                <>
                  <p>Move brings Leila's files, your saves and logs from {view?.config.installDir}. A spare copy of your saves stays there. You can also copy only your saves and game settings. The old folder then stays as it is.</p>
                  <button className="primary-button" disabled={moving} onClick={() => void changeInstall("move")}>{moving ? "Moving..." : "Move my install here"}</button>
                  <button className="secondary-button" disabled={moving} onClick={() => void changeInstall("copy")}>Copy only my saves</button>
                </>
              ) : (
                <button className="primary-button" disabled={moving} onClick={() => void changeInstall("use")}>Use this folder</button>
              )}
              {moving && (
                <div className="launch-progress" style={{ maxWidth: "100%" }} role="status">
                  <div><span>Keep Leila open until this is done.</span><span>{progress?.stage === "move" ? progress.detail : ""}</span></div>
                  <div className={`launch-track ${progress?.stage === "move" && progress.total > 0 ? "" : "indeterminate"}`}>
                    <div className="launch-fill" style={progress?.stage === "move" && progress.total > 0 ? { width: `${progress.current / progress.total * 100}%` } : undefined} />
                  </div>
                </div>
              )}
              <button className="secondary-button" disabled={moving} onClick={() => setMoveTo(null)}>Cancel</button>
            </div>
          </Dialog>
        )}
        {view?.config.offerImport && view.importFrom && (
          <Dialog title="Bring your saves and settings" onClose={() => void importOfficial(false)}>
            <div className="dialog-body">
              <p>This version keeps its own folders. It found your earlier Leila install at:</p>
              <div className="folder-guide">{view.importFrom}</div>
              <p className="muted">Leila copies your saves, game settings and launcher options. The earlier install is only read, never changed.</p>
              <button className="primary-button" disabled={importing} onClick={() => void importOfficial(true)}>{importing ? "Copying..." : "Import saves and settings"}</button>
              <button className="secondary-button" disabled={importing} onClick={() => void importOfficial(false)}>Start without them</button>
            </div>
          </Dialog>
        )}

        <div className="fixed bottom-6 left-1/2 z-50 flex max-w-[90%] -translate-x-1/2 flex-col items-center gap-2 text-[12px]">
          <AnimatePresence>
            {notice && (
              <motion.div key="notice" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: 10 }}
                role="status" className="panel px-4 py-2.5">
                {notice}
              </motion.div>
            )}
            {problem && (
              <motion.div key="problem" initial={{ opacity: 0, y: 10 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: 10 }}
                role="alert" className="panel notice-problem flex items-center gap-3 py-2 pl-4 pr-2">
                <span>{problem}</span>
                <button className="icon-button" aria-label="Close message" onClick={() => setProblem("")}><X size={15} /></button>
              </motion.div>
            )}
          </AnimatePresence>
        </div>
      </div>
      </Problem.Provider>
    </MotionConfig>
  );
}
