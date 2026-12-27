import { Languages } from "lucide-react";
import { api } from "../lib/api";
import { askedLanguage, LANGUAGES, setLanguage } from "../text/say";
import { Choice, Row } from "./SettingRow";

const CHOICES = [{ value: "auto", label: "Auto" }, ...LANGUAGES.map(([value, label]) => ({ value: value as string, label: label as string }))];

const change = (value: string) => {
  const before = askedLanguage();
  void setLanguage(value);
  api.setLanguage(value).catch(() => void setLanguage(before));
};

export function LanguageRow() {
  return (
    <Row title="Language of the launcher" hint="The language of this window. Auto uses the language of Windows." rec="Auto">
      <Choice value={askedLanguage()} onChange={change} options={CHOICES} />
    </Row>
  );
}

export function LanguageButton() {
  return (
    <label className="language-button" title="Launcher language">
      <Languages size={14} aria-hidden="true" />
      <select aria-label="Launcher language" value={askedLanguage()} onChange={(e) => change(e.target.value)}>
        {CHOICES.map((c) => <option key={c.value} value={c.value}>{c.label}</option>)}
      </select>
    </label>
  );
}
