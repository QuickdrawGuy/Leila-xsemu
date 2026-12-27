import list from "./menu-rows.json";

export type MenuRow = { key: string; card: string; title: string; hint: string; choices: { value: string; label: string }[]; needs?: string; usual: { value: string; label: string } };

type Raw = { key: string; card: string; title: string; hint: string; choices: string[][]; needs?: string };

export const MENU_ROWS: MenuRow[] = (list as Raw[]).map((r) => {
  const choices = r.choices.map(([value, label]) => ({ value, label }));
  const counted = choices.every((c) => /^\d+%?$/.test(c.label)) || choices.every((c) => /^\d+$/.test(c.value));
  const amount = (c: { value: string; label: string }) => Number.parseFloat(/^\d+$/.test(c.value) ? c.value : c.label);
  return { ...r, usual: choices[0], choices: counted ? [...choices].sort((a, b) => amount(a) - amount(b)) : choices };
});
