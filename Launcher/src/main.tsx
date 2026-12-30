import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { api } from "./lib/api";
import { setLanguage, useLanguage } from "./text/say";
import "./styles.css";
import "./themes.css";
import "./important.css";
import "./workshop.css";

function Spoken() {
  useLanguage();
  return <App />;
}

const start = () =>
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <React.StrictMode>
      <Spoken />
    </React.StrictMode>,
  );

api.language().catch(() => "auto").then(setLanguage).then(start, start);
