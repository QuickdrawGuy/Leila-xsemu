import { jsx as plain, jsxs as plains } from "react/jsx-runtime";
import { translated } from "./props";

export { Fragment } from "react/jsx-runtime";
export type { JSX } from "react";
export const jsx: typeof plain = (type, props, key) => plain(type, translated(type, props), key);
export const jsxs: typeof plains = (type, props, key) => plains(type, translated(type, props), key);
