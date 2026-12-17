import type { Options as RehypeKatexOptions } from "rehype-katex";
import rehypeKatex from "rehype-katex";
import remarkMath from "remark-math";

// Invalid LaTeX must degrade to visible KaTeX error text instead of failing the
// whole message render; strict mode is silenced so Unicode prose in formulas
// does not flood the console.
const rehypeKatexOptions: Readonly<RehypeKatexOptions> = { strict: "ignore" };

export const remarkHolonMath = remarkMath;
export const rehypeHolonKatex: [typeof rehypeKatex, Readonly<RehypeKatexOptions>] = [
  rehypeKatex,
  rehypeKatexOptions,
];

// Models commonly emit `\[ ... \]` / `\( ... \)` for display and inline math,
// but remark-math only understands `$$` and `$`. A display pair must carry an
// obvious math signal so escaped citation brackets like `\[1\]` or `\[12-15\]`
// stay literal.
const DISPLAY_MATH_SIGNAL = /\\[A-Za-z]|[=^_<>]/;

function findBacktickClose(text: string, from: number, run: number): number {
  let index = from;
  while (index < text.length) {
    if (text[index] === "`") {
      let length = 0;
      while (text[index + length] === "`") length += 1;
      if (length === run) return index + length;
      index += length;
      continue;
    }
    index += 1;
  }
  return -1;
}

// Returns the index of the backslash that opens the closing delimiter.
function findCloseDelimiter(text: string, from: number, closeChar: "]" | ")"): number {
  let index = from;
  while (index < text.length) {
    if (text[index] === "\\") {
      let run = 0;
      while (text[index + run] === "\\") run += 1;
      if (run % 2 === 1 && text[index + run] === closeChar) return index + run - 1;
      index += run;
      continue;
    }
    index += 1;
  }
  return -1;
}

function convertDisplayMath(content: string): string | undefined {
  const body = content.trim();
  if (!body || body.includes("$") || /\n\s*\n/.test(content)) return undefined;
  if (!DISPLAY_MATH_SIGNAL.test(body)) return undefined;
  return `\n$$\n${body}\n$$\n`;
}

function convertInlineMath(content: string): string | undefined {
  const body = content.trim();
  if (!body || body.includes("$") || /\n\s*\n/.test(content)) return undefined;
  return `$${body}$`;
}

function convertProse(text: string): string {
  let output = "";
  let index = 0;
  while (index < text.length) {
    const char = text[index];
    if (char === "`") {
      let run = 0;
      while (text[index + run] === "`") run += 1;
      const close = findBacktickClose(text, index + run, run);
      if (close < 0) {
        output += text.slice(index, index + run);
        index += run;
        continue;
      }
      output += text.slice(index, close);
      index = close;
      continue;
    }
    if (char === "\\") {
      let run = 0;
      while (text[index + run] === "\\") run += 1;
      const next = text[index + run];
      if (run % 2 === 1 && (next === "[" || next === "(")) {
        const close = findCloseDelimiter(text, index + run + 1, next === "[" ? "]" : ")");
        if (close >= 0) {
          const content = text.slice(index + run + 1, close);
          const converted = next === "[" ? convertDisplayMath(content) : convertInlineMath(content);
          if (converted !== undefined) {
            // Keep the escaped backslash pairs that precede an odd run.
            output += text.slice(index, index + run - 1);
            output += converted;
            index = close + 2;
            continue;
          }
        }
      }
      output += text.slice(index, index + run);
      index += run;
      continue;
    }
    output += char;
    index += 1;
  }
  return output;
}

/**
 * Rewrites `\[ ... \]` / `\( ... \)` math delimiters into the `$$` / `$` forms
 * remark-math parses. Fenced code blocks and inline code spans are untouched.
 */
export function normalizeTexDelimiters(source: string): string {
  if (!source.includes("\\[") && !source.includes("\\(")) return source;
  const lines = source.split("\n");
  const output: string[] = [];
  let prose: string[] = [];
  let fence: { char: string; length: number } | undefined;
  const flush = () => {
    if (!prose.length) return;
    output.push(convertProse(prose.join("\n")));
    prose = [];
  };
  for (const line of lines) {
    if (fence) {
      output.push(line);
      const close = /^ {0,3}(`{3,}|~{3,})[ \t]*$/.exec(line);
      if (close && close[1][0] === fence.char && close[1].length >= fence.length) fence = undefined;
      continue;
    }
    const open = /^ {0,3}(`{3,}|~{3,})/.exec(line);
    if (open) {
      flush();
      fence = { char: open[1][0], length: open[1].length };
      output.push(line);
      continue;
    }
    prose.push(line);
  }
  flush();
  return output.join("\n");
}
