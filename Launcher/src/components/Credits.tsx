import { Dialog } from "./Dialog";
import { SocialLinks } from "./SocialLinks";
import xess from "../licenses/xess.txt?raw";
import xessThirdParty from "../licenses/xess-third-party.txt?raw";

const licences: [string, string][] = [
  ["Intel licence", xess],
  ["Third-party programs in XeSS", xessThirdParty],
];

const team: [string, string][] = [
  ["Founder", "tshado"],
  ["Developers", "miz, ysaak, ribbon"],
];

export function Credits({ onClose }: { onClose: () => void }) {
  return (
    <Dialog title="Credits" onClose={onClose}>
      <div className="dialog-body">
        <div>
          <span className="kicker">Leila v2.4</span>
          <h3 style={{ fontSize: 26, fontWeight: 650, letterSpacing: -0.8, marginTop: 8 }}>
            tshado<span className="accent">.</span>
          </h3>
        </div>
        <div style={{ width: "100%" }}>
          {team.map(([role, names]) => (
            <div className="build-row" key={role}>
              <div>
                <strong>{role}</strong>
                <small>{names}</small>
              </div>
            </div>
          ))}
          <div className="build-row">
            <div>
              <strong>Built on Base L.</strong>
            </div>
          </div>
        </div>
        <div className="credit-licences">
          <strong>Intel XeSS</strong>
          <p className="muted">Leila comes with Intel's XeSS files, unchanged. They are Intel's and stay under Intel's licence.</p>
          {licences.map(([name, text]) => (
            <details key={name}>
              <summary>{name}</summary>
              <pre tabIndex={0}>{text}</pre>
            </details>
          ))}
        </div>
        <SocialLinks />
        <p className="muted about-fineprint">
          Leila does not provide the game or any of its files. All trademarks belong to their owners. Leila is not affiliated with, endorsed by or connected to the makers of the game. Leila is free software under the GNU General Public License version 3.
        </p>
      </div>
    </Dialog>
  );
}
