import { Dialog } from "./Dialog";
import { SocialLinks } from "./SocialLinks";

export function Credits({ onClose }: { onClose: () => void }) {
  return (
    <Dialog title="Credits" onClose={onClose}>
      <div className="dialog-body">
        <div>
          <span className="kicker">MADE BY</span>
          <h3 style={{ fontSize: 26, fontWeight: 650, letterSpacing: -0.8, marginTop: 8 }}>
            tshado<span className="accent">.</span>
          </h3>
          <p className="muted">Leila is my own work built on top of several public repositories. It is updated often.</p>
        </div>
        <div className="build-row" style={{ width: "100%" }}>
          <div>
            <strong>The V engine</strong>
            <small>The engine Leila runs on.</small>
          </div>
        </div>
        <SocialLinks />
        <p className="muted about-fineprint">
          Leila does not provide the game or any of its files. Rockstar Games and Take-Two Interactive are the registered owners of Grand Theft Auto and all related marks. Leila is not affiliated with, endorsed by or connected to them. Leila is free software under the GNU General Public License version 3.
        </p>
      </div>
    </Dialog>
  );
}
