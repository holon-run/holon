import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("./file-references/use-references", () => ({
  useFileIdentity: () => "scope",
  useReferences: () => ({ results: new Map(), retry: () => {} }),
}));

import { MarkdownContent } from "./MarkdownContent";
import { normalizeTexDelimiters } from "./markdown-math";

describe("MarkdownContent LaTeX math", () => {
  it("renders $$ display math through KaTeX", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={"$$\n\\boxed{\\log_2 32 = 5}\n$$"} />);

    expect(html).toContain('class="katex-display"');
    expect(html).toContain('class="katex"');
    expect(html).toContain("katex-html");
  });

  it("renders $ inline math without display layout", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={"质能方程 $E = mc^2$ 成立"} />);

    expect(html).toContain('class="katex"');
    expect(html).not.toContain("katex-display");
    expect(html).toContain("成立");
  });

  it("renders backed \\[ ... \\] and \\( ... \\) delimiters as math", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"\\[ \\boxed{\\log_2 32 = 5} \\]\n\n行内 \\(a^2 + b^2 = c^2\\) 公式"} />,
    );

    expect(html).toContain('class="katex-display"');
    expect(html).toContain('class="katex"');
    expect(html).toContain("公式");
  });

  it("leaves math delimiters inside inline and fenced code alone", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"`$E = mc^2$` and `\\[ \\frac{1}{2} \\]`\n\n```\n$E = mc^2$\n\\[ \\boxed{1} \\]\n```"} />,
    );

    expect(html).not.toContain('class="katex"');
    expect(html).toContain("<code>$E = mc^2$</code>");
    expect(html).toContain("<code>\\[ \\frac{1}{2} \\]</code>");
    expect(html).toContain("<pre><code>$E = mc^2$\n\\[ \\boxed{1} \\]\n</code></pre>");
  });

  it("keeps escaped citation brackets literal instead of treating them as math", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={"结论 \\[1\\] 已给出，\\[12-15\\] 亦然。"} />);

    expect(html).not.toContain('class="katex"');
    expect(html).toContain("结论 [1] 已给出");
  });

  it("keeps rendering when KaTeX cannot parse a formula", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={"坏公式 $$\\frac{1}$$ 仍可读"} />);

    expect(html).toContain("katex-error");
    expect(html).toContain("仍可读");
  });
});

describe("normalizeTexDelimiters", () => {
  it("converts display and inline delimiters outside code", () => {
    expect(normalizeTexDelimiters("\\[ \\boxed{x = 1} \\]")).toBe("\n$$\n\\boxed{x = 1}\n$$\n");
    expect(normalizeTexDelimiters("值 \\(x + 1\\) 与 \\[1\\]")).toBe("值 $x + 1$ 与 \\[1\\]");
  });

  it("leaves code, escaped backslashes and plain text untouched", () => {
    expect(normalizeTexDelimiters("```\n\\[ x^2 \\]\n```")).toBe("```\n\\[ x^2 \\]\n```");
    expect(normalizeTexDelimiters("`\\[ x^2 \\]`")).toBe("`\\[ x^2 \\]`");
    expect(normalizeTexDelimiters("\\\\[x^2]")).toBe("\\\\[x^2]");
    expect(normalizeTexDelimiters("\\[ x \\]")).toBe("\\[ x \\]");
  });
});
