declare module "virtual:rows" {
  export type Found = {
    tab: string;
    card: string;
    title?: string;
    hint?: string;
    text?: string;
    choices?: string[];
    menu?: string;
    group?: string;
    extra?: string;
  };
  const rows: Found[];
  export default rows;
}
