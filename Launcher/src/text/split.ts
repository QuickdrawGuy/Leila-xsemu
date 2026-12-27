const END = /(?<=[.!?…。！？])\s+(?=[\p{Lu}\d{“(])/u;

export const sentences = (text: string) => text.split(END);

const TAIL = /^([^:]{2,60}): \{\d+\}\.?$/;

export const units = (text: string) =>
  text.trim().replace(/([.!?…])(\{\d+\})/g, "$1 $2 ").split("\n").flatMap(sentences)
    .map((s) => s.trim().replace(/^\{\d+\}\s+(?!GB|MB|FPS)(?=\p{Lu})/u, "").replace(/^\. /, ""))
    .flatMap((s) => s.split(/(?:^|\s)·(?=\s|$)/))
    .map((s) => {
      let hole = 0;
      return s.trim().replace(TAIL, "$1").replace(/:$/, "").replace(/\{\d+\}/g, () => `{${hole++}}`);
    })
    .filter((s) => /\p{L}/u.test(s.replace(/\{\d+\}/g, "")));
