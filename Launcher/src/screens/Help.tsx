import { CheckCheck, ChevronDown, Copy, FolderOpen, Search } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { reveal } from "../lib/reveal";

const faq: [title: string, answer: string, id?: string][] = [
  ["Can my PC run Leila?",
    "Press Check this PC. An SSD, 32 GB of memory and a recent DirectX 12 graphics card are best. 16 GB of memory can work. Settings → Preset & your PC suggests a preset for your PC."],
  ["How do I add my game?",
    "In Library, choose Add your build and pick the folder with game_scarlett_master.exe. An SSD with 30–40 GB free works best. Leila does not provide any game files."],
  ["How do I update Leila?",
    "The version shows at the bottom of the left rail. A new version keeps its own files and never touches an older one, and your saves come with you. News is under Library → Community."],
  ["Which preset should I pick?",
    "Quality shows the world of the Series S and suits most cards with 8 GB of video memory or more. Quality Light looks close to it and leaves 8 GB cards more room, and there are presets for 6 GB and 4 GB cards. For more speed try Balanced, Performance or Max FPS. Maximum is only for the strongest PCs. Each preset says what it is best for and what it gives up. Leila marks the one it suggests for your PC, but the choice is yours. Undo brings back your previous setup."],
  ["How do I turn on DLSS, FSR or frame generation?",
    "Open Settings → Upscaling & frame generation. Auto picks DLSS on NVIDIA RTX cards and FSR on others. Frame generation adds in-between frames for smoother motion. Controls still react at the normal speed. On a new setup it starts on with Quality Light and off with Quality."],
  ["How do I turn on anisotropic filtering (16x)?",
    "Open Settings → Graphics and find Anisotropic filtering under Textures. 16x keeps roads, pavements and walls sharp farther away and costs a little speed. The Maximum preset already uses it. If you change it, Leila shows your preset as Custom."],
  ["Where are my saves? How do I move my progress?",
    "Settings → Share and back up shows where your saves are. Close the game first. Find saves on this PC lists other installs it can copy from, or you can pick a ZIP or folder. Your saves are backed up before every import and every start."],
  ["How do I use a controller or change keys?",
    "In Settings → Input & controller, turn off Mouse and keyboard to play with a controller only, and choose which button pictures to show. Open Controls in the left rail to change any key or button."],
  ["Why is loading long or stuttery at first?",
    "Leila gets the game's effects ready as you play. Long loading and stutter are normal the first time and get better as you play. It can happen again after you update Leila or your graphics driver, or after you turn on some fixes. If it stays, try a lighter preset and keep the game on an SSD.", "first-start"],
  ["Why are textures missing, white or flickering?",
    "Try a lighter preset, then restart. Make sure the game is on an SSD with free space. For coloured edges near water, look in Fixes."],
  ["What if the game will not start, crashes or shows a black screen?",
    "Update your graphics driver, then press Check this PC and fix anything it finds. Check the page file and free space on your drives. Copy diagnostics and look them over before sharing them."],
  ["How do I change the page file?",
    "The page file is space on your drive that Windows uses when memory is full. The game needs it. Press Check this PC, then Open settings next to Page file. Choose Advanced, then Change. Turn off the automatic setting, choose Custom size, enter 24576 in both boxes, press Set, then OK. Restart Windows after."],
  ["What does Windows error 225 mean?",
    "Windows security blocked a file. Look in Protection history and only use downloads from the official release page. Keep protection on.", "blocked"],
  ["Is Linux supported?",
    "Leila is made for Windows. Other systems may work but are not supported."],
];

export function Help({ topic, onOpen, onCopy, onCheck }: { topic: string; onOpen: () => void; onCopy: () => void; onCheck: () => void }) {
  const [query, setQuery] = useState("");
  const spotted = useRef<HTMLDetailsElement>(null);
  useEffect(() => reveal(spotted.current), [topic]);
  const matches = faq.filter(([title, answer]) => `${title} ${answer}`.toLowerCase().includes(query.trim().toLowerCase()));
  return (
    <div className="page help-page">
      <section className="panel help-intro">
        <h1>Help & diagnostics</h1>
        <div className="check-actions">
          <button className="secondary-button" onClick={onCheck}><CheckCheck size={16} /> Check this PC</button>
          <button className="secondary-button" onClick={onOpen}><FolderOpen size={16} /> Open logs</button>
          <button className="primary-button" onClick={onCopy}><Copy size={16} /> Copy diagnostics</button>
        </div>
        <p className="muted">Copies your hardware, Leila version, settings and the latest error so you can share them. Nothing is sent.</p>
      </section>
      <section className="panel questions">
        <label><Search size={16} /><input type="search" aria-label="Search help" placeholder="Search setup, presets, saves…" value={query} onChange={e => setQuery(e.target.value)} /><span>{matches.length} {matches.length === 1 ? "topic" : "topics"}</span></label>
        {!matches.length && <p>No matching topics. Try “preset”, “controller” or “saves”.</p>}
        {matches.map(([title, answer, id]) => <details key={title} ref={id && id === topic ? spotted : undefined} open={!!id && id === topic} tabIndex={-1}>
          <summary>{title}<ChevronDown size={16} /></summary>
          <p>{answer}</p>
        </details>)}
      </section>
    </div>
  );
}
