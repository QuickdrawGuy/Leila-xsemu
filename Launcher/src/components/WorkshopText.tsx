import { Line, parts } from "../lib/workshop";
import { askedLanguage, language, say } from "../text/say";

export function Said({ text, with: values = [] }: Line) {
  return parts(say(text)).map((part, i) => {
    if (typeof part === "string") return <span key={i} translate="no">{part}</span>;
    const value = values[part];
    if (value === undefined) return null;
    return <b key={i} translate="no">{typeof value === "string" ? value : say(value.say)}</b>;
  });
}

const locale = () => (askedLanguage() === "auto" ? undefined : language());

export const day = (date: string) => {
  const [y, m, d] = date.split("-").map(Number);
  return y && m && d ? new Date(y, m - 1, d).toLocaleDateString(locale(), { dateStyle: "medium" }) : "";
};

export const moment = (secs: number) => new Date(secs * 1000).toLocaleString(locale(), { dateStyle: "medium", timeStyle: "short" });
