import * as dev from "react/jsx-dev-runtime";
import { translated } from "./props";

type Make = (type: unknown, props: unknown, ...rest: unknown[]) => unknown;
const make = (dev as unknown as { jsxDEV: Make }).jsxDEV;
export { Fragment } from "react/jsx-dev-runtime";
export type { JSX } from "react";
export const jsxDEV: Make = (type, props, ...rest) => make(type, translated(type, props), ...rest);
