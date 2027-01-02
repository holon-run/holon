import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { MarkdownReference } from "./file-references/markdown";

vi.mock("./file-references/use-references", () => ({
  useFileIdentity: () => "scope",
  useReferences: (references: Map<string, MarkdownReference>) => ({
    results: new Map(
      [...references.keys()].map((key) => [
        key,
        {
          status: "unresolved" as const,
          reason: "ambiguous_root",
          message: "multiple equally specific execution roots contain the path",
        },
      ]),
    ),
    retry: () => {},
  }),
}));

import { MarkdownContent } from "./MarkdownContent";
import { AgentMentionContext } from "./agent-mentions";

describe("conversation agent mentions", () => {
  const render = (text: string) => renderToStaticMarkup(
    <AgentMentionContext.Provider value={{ ids: new Set(["holon-web", "Build_2.bot"]) }}>
      <MarkdownContent text={text} />
    </AgentMentionContext.Provider>,
  );

  it("links visible IDs in prose while preserving punctuation and formatting", () => {
    const html = render("请问@agent:holon-web，**@agent:Build_2.bot** or @agent:holon-web.");
    expect(html).toContain('请问<a href="/agents/holon-web/conversation">@agent:holon-web</a>，');
    expect(html).toContain('<strong><a href="/agents/Build_2.bot/conversation">@agent:Build_2.bot</a></strong>');
    expect(html).toContain("@agent:holon-web</a>.</p>");
  });

  it("leaves unknown IDs, embedded tokens, code and existing links alone", () => {
    const html = render([
      "@agent:holon-web-old me@agent:holon-web @@agent:holon-web /@agent:holon-web @agent:holon-web/path",
      "`@agent:holon-web` [**@agent:holon-web**](https://example.org)",
      "```\n@agent:holon-web\n```",
    ].join("\n\n"));
    expect(html).not.toContain("/agents/");
    expect(html).toContain('href="https://example.org"');
    expect(html).toContain("<code>@agent:holon-web</code>");
    expect(html).toContain("@agent:holon-web-old");
  });
});

describe("MarkdownContent GFM formatting", () => {
  it.each([
    "latency dropped from 1.5~2.5s to 0.4~0.6s after cache warmup (~4s)",
    "耗时 20~50ms，启动 8.8~9.3s，约 ~4s",
    "~plain text~",
  ])("preserves single tildes in %s", (text) => {
    const html = renderToStaticMarkup(<MarkdownContent text={text} />);

    expect(html).toContain(`<p>${text}</p>`);
    expect(html).not.toContain("<del>");
  });

  it("keeps explicit double-tilde strikethrough alongside numeric ranges", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"~~old~~ now 1.5~2.5s (~4s)"} />,
    );

    expect(html).toContain("<p><del>old</del> now 1.5~2.5s (~4s)</p>");
  });

  it("preserves tilde literals in inline and fenced code", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"`~literal~ ~~literal~~`\n\n```\n1.5~2.5s ~~literal~~\n```"} />,
    );

    expect(html).toContain("<code>~literal~ ~~literal~~</code>");
    expect(html).toContain("<pre><code>1.5~2.5s ~~literal~~\n</code></pre>");
    expect(html).not.toContain("<del>");
  });

  it("keeps GFM tables, task lists and autolinks", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"| latency |\n| --- |\n| 20~50ms |\n\n- [x] checked\n\nhttps://example.com"} />,
    );

    expect(html).toContain("<table>");
    expect(html).toContain("<td>20~50ms</td>");
    expect(html).toContain('type="checkbox"');
    expect(html).toContain('checked=""');
    expect(html).toContain('href="https://example.com"');
  });

  it.each([["（", "）"], ["(", ")"]])("keeps the bare issue URL inside bold before %s", (open, close) => {
    const url = "https://github.com/holon-run/holon/issues/5036";
    const html = renderToStaticMarkup(
      <MarkdownContent text={`- Issue：**${url}**${open}labels: \`bug\`, \`agent:human-led\`${close}`} />,
    );

    expect(html.match(/<strong><a\b[^>]*\shref="([^"]*)"[^>]*>([^<]*)<\/a><\/strong>/)?.slice(1)).toEqual([url, url]);
    expect(html).toContain(`</strong>${open}labels: <code>bug</code>, <code>agent:human-led</code>${close}`);
  });

  it("preserves explicit links and bare links with common URL punctuation", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"[**https://example.com/label**](https://example.com/中文) <https://example.com/explicit>\n\n(https://example.com/中文_(part).md*detail)."} />,
    );

    expect(html).toMatch(/href="https:\/\/example\.com\/%E4%B8%AD%E6%96%87"[^>]*><strong>https:\/\/example\.com\/label<\/strong><\/a>/);
    expect(html).toContain('href="https://example.com/explicit"');
    expect(html).toContain('href="https://example.com/%E4%B8%AD%E6%96%87_(part).md*detail"');
    expect(html).toContain("中文_(part).md*detail</a>).");
  });

  it("keeps www and email autolinks but leaves URLs in code alone", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"**www.example.com** **me@example.com** `curl https://example.com/code`\n\n```\nhttps://example.com/fenced\n```"} />,
    );

    expect(html).toContain('<strong><a href="http://www.example.com"');
    expect(html).toContain('<strong><a href="mailto:me@example.com"');
    expect(html).toContain("<code>curl https://example.com/code</code>");
    expect(html).toContain("<pre><code>https://example.com/fenced\n</code></pre>");
  });

  it("stops bare web links before CJK punctuation and following prose", () => {
    const url = "https://github.com/holon-run/uxc/pull/518";
    const html = renderToStaticMarkup(
      <MarkdownContent text={`1. 你 review 一下 ${url}， 没有问题就合并\n2. grpc 的支持我们要废弃，可以先做清理。`} />,
    );

    expect(html).toContain(`href="${url}"`);
    expect(html).not.toContain(`href="${url}，`);
    expect(html).toContain(`${url}</a>， 没有问题就合并`);
    expect(html).toContain("grpc 的支持我们要废弃，可以先做清理。");
  });

  it("stops bare web links before an opening CJK punctuation mark", () => {
    const url = "https://github.com/holon-run/holon/pull/5756";
    const html = renderToStaticMarkup(
      <MarkdownContent text={`${url}（OPEN、MERGEABLE）`} />,
    );

    expect(html).toContain(`href="${url}"`);
    expect(html).not.toContain(`href="${url}%EF%BC%88`);
    expect(html).toContain(`${url}</a>（OPEN、MERGEABLE）`);
  });

  it("preserves localhost links and stops at non-breaking spaces", () => {
    const url = "http://localhost:3000/api";
    const html = renderToStaticMarkup(
      <MarkdownContent text={`${url}\u00a0local; **${url}**; https://example.com/path\u00a0remote`} />,
    );

    expect(html).toContain(`href="${url}"`);
    expect(html).toContain(`${url}</a>\u00a0local`);
    expect(html).toContain(`<strong><a href="${url}"`);
    expect(html).toContain('href="https://example.com/path"');
    expect(html).toContain("https://example.com/path</a>\u00a0remote");
  });
});

describe("MarkdownContent resolve degradation", () => {
  it("preserves invalid App targets as inline code without resolving them", () => {
    for (const path of ["/apps/a/b/%2e%2e/x", "/apps/a/b/%ZZ", "/apps/a/b/../x", "/apps/a/b\\x"]) {
      const html = renderToStaticMarkup(<MarkdownContent text={`\`${path}\``} />);
      expect(html).toContain(`<code>${path}</code>`);
      expect(html).not.toContain("<a");
      expect(html).not.toContain("file-reference");
    }
  });

  it("renders App links without a resolver result, preserving hrefs, titles and code", () => {
    const app = "/apps/tuptup-agent-dev/voice-audition-20261019/";
    const html = renderToStaticMarkup(<MarkdownContent text={[
      `[试听](${app}?mode=demo#part "direct")`,
      `[再次][app]\n\n[app]: ${app} "reference"`,
      `正文：${app}，结束。`,
      `\`${app}\`\n\n\`\`\`\n${app}\n\`\`\``,
      "[GUI](/files?workspace=ws&root=opaque%3Aone&path=x)",
      "[remote](//example.org/path) ![asset](/apps/a/b/asset.png)",
    ].join("\n\n")} />);
    expect(html).toContain(`title="direct" href="${app}?mode=demo#part"`);
    expect(html).toContain(`title="reference" href="${app}"`);
    expect(html).toContain(`href="${app}" rel="noopener noreferrer" target="_blank">${app}</a>，结束。`);
    expect(html).toContain(`<code>${app}</code>`);
    expect(html).toContain(`<pre><code>${app}\n</code></pre>`);
    expect(html).toContain('href="/files?workspace=ws&amp;root=opaque%3Aone&amp;path=x"');
    expect(html).toContain('href="//example.org/path"');
    expect(html).toContain('src="/apps/a/b/asset.png"');
    expect(html).not.toContain("file-reference-");
    expect(html).not.toContain("<iframe");
  });

  it("only autolinks whole bare App paths, retaining balanced parentheses and punctuation", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={
      "(/apps/a/b/clip(1).mp3?q=x#part)。 /apps/a/b。 /apps/a/b!\n\n" +
      "prefix/apps/a/b /tmp/apps/a/b /apps/a /apps-evil/a/b\n\n" +
      "[**/apps/a/b**](https://example.org) [**`/apps/a/b`**](https://example.org)"
    } />);
    expect(html).toContain('href="/apps/a/b/clip(1).mp3?q=x#part"');
    expect(html.match(/href="\/apps\/a\/b"/g)).toHaveLength(2);
    expect(html.match(/<a /g)).toHaveLength(5);
    expect(html).toContain("prefix/apps/a/b /tmp/apps/a/b /apps/a /apps-evil/a/b");
    expect(html).not.toContain('href="#"');
  });

  it("autolinks bare host file paths with boundaries and file-like endings only", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={
      "见 /home/jolestar/reports/raw-history-vs-explicit-memory-2026-11-16.md 这个路径。\n\n" +
      "/api/agents/list、/agents/holon-web、//example.org/x.md、prefix/home/a.md、/home/u/notes 均不链接。"
    } />);
    expect(html.match(/file-reference-unresolved/g)).toHaveLength(1);
    expect(html).toContain("raw-history-vs-explicit-memory-2026-11-16.md");
    expect(html).toContain("/api/agents/list、/agents/holon-web、//example.org/x.md、prefix/home/a.md、/home/u/notes 均不链接。");
    expect(html).not.toContain('href="#');
  });

  it("autolinks explicit file: URLs in prose, including directories", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={
      "记录在 file:///data/holon-home/.holon/agents/holon-ops 目录下。\n\n" +
      "file:///data/holon-home/notes.md，路径file:///data/broken.md 与 /data/holon-home/dir 均不链接。\n\n" +
      "FILE:///data/holon-home/notes.md 与 classifyReference 的大小写不敏感一致。"
    } />);
    expect(html.match(/file-reference-unresolved/g)).toHaveLength(3);
    expect(html).toContain(">file:///data/holon-home/.holon/agents/holon-ops</span>");
    expect(html).toContain(">file:///data/holon-home/notes.md</span>");
    expect(html).toContain(">FILE:///data/holon-home/notes.md</span>");
    expect(html).toContain("路径file:///data/broken.md 与 /data/holon-home/dir 均不链接。");
    expect(html).not.toContain('href="#"');
  });

  it("never emits executable or confused App hrefs while retaining host file degradation", () => {
    const html = renderToStaticMarkup(<MarkdownContent text={
      "[js](javascript:alert(1)) [data](data:text/html,hello) " +
      "[confused](/apps/a/b/%2e%2e/c) [file](file:///apps/a/b) [host](/tmp/a.md)"
    } />);
    expect(html).not.toMatch(/href="(?:javascript:|data:|\/apps\/)/i);
    expect(html.match(/file-reference-unresolved/g)).toHaveLength(2);
  });

  it("keeps collection and rendering aligned for bare workspace URIs with single tildes", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text="see workspace://ws/a~b and 1~2s" />,
    );

    expect(html).toContain("workspace://ws/a~b");
    expect(html).toContain("file-reference-unresolved");
    expect(html).not.toContain("<del>");
  });

  it("renders the raw reference text without an error state or retry when resolution fails", () => {
    const html = renderToStaticMarkup(
      <MarkdownContent text={"See `/tmp/repo/ambiguous/file.rs` for details."} />,
    );

    expect(html).toContain("/tmp/repo/ambiguous/file.rs");
    expect(html).toContain("file-reference-unresolved");
    expect(html).toContain("ambiguous_root: multiple equally specific execution roots contain the path");
    expect(html).not.toContain("<button");
    expect(html).not.toContain("<small");
  });
});
