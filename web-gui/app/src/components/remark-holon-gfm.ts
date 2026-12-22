import type { PhrasingContent, Root } from "mdast";
import { parse, preprocess } from "micromark";
import { gfmAutolinkLiteral } from "micromark-extension-gfm-autolink-literal";
import remarkGfm from "remark-gfm";
import type { Processor } from "unified";
import { SKIP, visit } from "unist-util-visit";

const literalAutolinkOptions = {
  extensions: [gfmAutolinkLiteral(), {
    // The first pass has already parsed inline Markdown. Scan decoded text
    // without treating literal brackets, backticks, etc. as markup again.
    disable: { null: [
      "attention", "autolink", "characterEscape", "characterReference",
      "codeText", "hardBreakEscape", "htmlText", "labelStartImage",
      "labelStartLink", "labelEnd",
    ] },
  }],
};

const cjkProseBoundary = /[（【《「『〈]|[，。；：！？、）】》」』〉“”‘’…](?=\s|[\u3400-\u9fff]|$)/u;

function splitLiteralAutolinkLabel(label: string): [string, string] {
  const boundary = label.search(cjkProseBoundary);
  return boundary < 0 ? [label, ""] : [label.slice(0, boundary), label.slice(boundary)];
}

function scanLiteralAutolinks(tree: Root) {
  visit(tree, (node, index, parent) => {
    if (node.type === "link" || node.type === "linkReference") return SKIP;
    if (node.type !== "text" || index == null || !parent || !/https?:\/\/|www\.|@/i.test(node.value)) return;

    const text = node.value;
    const events = parse(literalAutolinkOptions).text().write(preprocess()(text, undefined, true));
    const children: PhrasingContent[] = [];
    let end = 0;
    for (const [phase, token] of events) {
      if (phase !== "exit") continue;
      const { type, start, end: stop } = token;
      if (type !== "literalAutolinkHttp" && type !== "literalAutolinkWww" && type !== "literalAutolinkEmail") continue;
      if (start.offset > end) children.push({ type: "text", value: text.slice(end, start.offset) });
      const [label, trailing] = splitLiteralAutolinkLabel(text.slice(start.offset, stop.offset));
      const url = type === "literalAutolinkWww" ? `http://${label}` : type === "literalAutolinkEmail" ? `mailto:${label}` : label;
      if (label) children.push({ type: "link", url, children: [{ type: "text", value: label }] });
      if (trailing) children.push({ type: "text", value: trailing });
      end = stop.offset;
    }
    if (!children.length) return;
    if (end < text.length) children.push({ type: "text", value: text.slice(end) });
    parent.children.splice(index, 1, ...children);
    return [SKIP, index + children.length];
  });
}

export function remarkHolonGfm(this: Processor) {
  remarkGfm.call(this, { singleTilde: false });

  // Defer GFM's literal autolink tokenizer until inline delimiters are
  // resolved. Run it before GFM's built-in mdast fallback, which alone
  // misses single-label hosts and doesn't stop at Unicode whitespace.
  (this.data().micromarkExtensions ??= []).push({
    disable: { null: ["protocolAutolink", "wwwAutolink", "emailAutolink"] },
  });
  (this.data().fromMarkdownExtensions ??= []).unshift({ transforms: [scanLiteralAutolinks] });
}
