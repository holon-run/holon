const escape = (value) => String(value).replace(/[&<>"']/g,
  (char) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]);
const normalize = (value) => value.replace(/\/$/, "");

function extractTocItems(bodyHtml) {
  const headings = [...bodyHtml.matchAll(/<h([23])\b[^>]*\bid="([^"]+)"[^>]*>([\s\S]*?)<\/h\1>/g)];
  return headings.map(([, depth, id, content]) =>
    `<li class="docs-toc__level-${depth}"><a href="#${id}">${content.replace(/<[^>]*>/g, "")}</a></li>`).join("");
}

function formatIsoDate(value) {
  if (!value) return "";
  if (value instanceof Date && !Number.isNaN(value.getTime())) {
    return value.toISOString().slice(0, 10);
  }
  const text = String(value).trim();
  const match = text.match(/^\d{4}-\d{2}-\d{2}/);
  if (match) return match[0];
  const parsed = new Date(text);
  return Number.isNaN(parsed.getTime()) ? "" : parsed.toISOString().slice(0, 10);
}

function estimateReadingMinutes(html, zh) {
  const plain = html.replace(/<pre[\s\S]*?<\/pre>/g, " ").replace(/<[^>]*>/g, " ").trim();
  if (!plain) return 1;
  if (zh) {
    const chars = plain.replace(/\s+/g, "").length;
    return Math.max(1, Math.round(chars / 450));
  }
  const words = plain.split(/\s+/).filter(Boolean).length;
  return Math.max(1, Math.round(words / 220));
}

const CATALOG_SLOT = '<span data-docs-catalog-slot hidden></span>';
const CATALOG_SLOT_RE = /<span data-docs-catalog-slot\b[^>]*><\/span>/;

function renderGuidesHubHeader(zh) {
  const jumpsLabel = zh ? "文档分区快捷跳转" : "Documentation sections";
  const jumps = zh
    ? [
        { href: "/zh-CN/getting-started/", label: "开始使用", desc: "3 步跑通首个常驻 Agent" },
        { href: "/zh-CN/concepts/", label: "核心概念", desc: "运行时对象、事件唤醒与信任边界" },
        { href: "/zh-CN/reference/", label: "配置与参考", desc: "CLI、HTTP 控制面与 Schema 契约" },
      ]
    : [
        { href: "/getting-started/", label: "Getting started", desc: "Run your first always-on agent in 3 steps" },
        { href: "/concepts/", label: "Core concepts", desc: "Runtime objects, event wakes, and trust boundaries" },
        { href: "/reference/", label: "Reference", desc: "CLI syntax, HTTP control plane, and schemas" },
      ];
  const eyebrow = zh ? "热门起步工作流" : "Popular starter workflows";
  const cards = zh
    ? [
        {
          href: "/zh-CN/guides/build-code-reviewer",
          badge: "研发审阅",
          title: "搭建持续跟进 PR 的本地 Code Reviewer",
          detail: "从 code-reviewer 模板创建审阅角色，订阅 GitHub 事件并自动跟进新提交与 CI 检查。",
        },
        {
          href: "/zh-CN/guides/connect-mcp-event-sources",
          badge: "事件唤醒",
          title: "接入 MCP 事件源与工具",
          detail: "绑定 GitHub、飞书、Telegram 或邮件等官方 MCP 连接器，通过内置 Inbox 按需唤醒 Agent。",
        },
        {
          href: "/zh-CN/guides/build-agent-ecosystem-researcher",
          badge: "长期调研",
          title: "搭建跨多开源仓库的生态研究员",
          detail: "复用 research-steward 模板与多工作区机制，自动维护可溯源的长期技术知识库。",
        },
        {
          href: "/zh-CN/guides/connect-ios-client",
          badge: "移动配对",
          title: "用 iOS / Android 客户端远程协作",
          detail: "将手机客户端配对到自部署运行时，离开电脑也能审阅交付物、查看文件与下达决策。",
        },
      ]
    : [
        {
          href: "/guides/build-code-reviewer",
          badge: "Code review",
          title: "Build a local Code Reviewer that follows PRs",
          detail: "Instantiate code-reviewer, subscribe to GitHub events, and follow commits and CI checks until merge.",
        },
        {
          href: "/guides/connect-mcp-event-sources",
          badge: "Event intake",
          title: "Connect MCP event sources and tools",
          detail: "Bind official GitHub, Feishu, Telegram, or Email MCP connectors to wake agents via the built-in Inbox.",
        },
        {
          href: "/guides/build-agent-ecosystem-researcher",
          badge: "Deep research",
          title: "Build a multi-repo ecosystem researcher",
          detail: "Pair research-steward with multiple workspaces and mobile link sharing for traceable ongoing research.",
        },
        {
          href: "/guides/connect-ios-client",
          badge: "Mobile remote",
          title: "Pair the iOS / Android client with your runtime",
          detail: "Connect native mobile clients to your self-hosted daemon to inspect deliverables away from your desk.",
        },
      ];

  const jumpHtml = jumps
    .map((item) => `<a class="docs-section-jump" href="${escape(item.href)}"><strong>${escape(item.label)}</strong><span>${escape(item.desc)}</span></a>`)
    .join("");
  const cardsHtml = cards
    .map((card) => `<a class="docs-featured-card" href="${escape(card.href)}"><span class="docs-featured-card__badge">${escape(card.badge)}</span><strong class="docs-featured-card__title">${escape(card.title)}</strong><span class="docs-featured-card__detail">${escape(card.detail)}</span></a>`)
    .join("");
  const allHeading = zh ? "全部任务指南" : "All task guides";

  return `<nav class="docs-section-jumps" aria-label="${escape(jumpsLabel)}">${jumpHtml}</nav>
    <div class="docs-featured-guides">
      <p class="docs-featured-guides__eyebrow">${escape(eyebrow)}</p>
      <div class="docs-featured-guides__grid">${cardsHtml}</div>
    </div>
    <p class="docs-featured-guides__all">${escape(allHeading)}</p>`;
}

// mdorigin extracts article cards but drops headings inside a managed index.
function renderGuideCatalog(pages, entries, label) {
  const cards = new Map(entries.map(entry => [entry.href.split("/").at(-1), entry]));
  const groups = new Map();
  for (const { href, subgroup } of pages.slice(1)) {
    const card = cards.get(href.split("/").at(-1));
    if (!card) throw new Error(`Missing guide card: ${href}`);
    if (!groups.has(subgroup)) groups.set(subgroup, []);
    groups.get(subgroup).push(`<a class="catalog-item" href="${escape(href)}"><strong class="catalog-item__title">${escape(card.title)}</strong>${
      card.detail ? `<span class="catalog-item__detail">${escape(card.detail)}</span>` : ""
    }</a>`);
  }
  return `<section class="catalog-page" aria-label="${escape(label)}">${[...groups].map(([title, items]) =>
    `<h2>${escape(title)}</h2><div class="catalog-list">${items.join("")}</div>`
  ).join("")}</section>`;
}

export function documentationLayout(navigation) {
  return {
    name: "holon-documentation-layout",
    renderPage(page, _context, next) {
      const source = page.sourcePath.replace(/^\/?(?:zh-CN\/)?/, "");
      const zh = page.locale === "zh-CN";

      // The searchable connector directory already links to every detail page.
      if (source === "connectors/README.md") {
        return next({ ...page, listingEntries: [] });
      }

      // Dedicated reading shell for individual Blog articles (not /blog/ index).
      if (page.kind === "page" && /^blog\/(?!README\.md)[^/]+\.md$/i.test(source)) {
        const items = extractTocItems(page.bodyHtml);
        const tocLabel = zh ? "本文提纲" : "On this page";
        const backHref = zh ? "/zh-CN/blog/" : "/blog/";
        const backLabel = zh ? "← 全部文章" : "← All articles";
        const published = formatIsoDate(page.date ?? page.meta?.date);
        const minutes = estimateReadingMinutes(page.bodyHtml, zh);
        const readTime = zh ? `约 ${minutes} 分钟阅读` : `${minutes} min read`;
        const mdChip = page.alternateMarkdownPath
          ? `<a class="docs-md-chip" href="${escape(page.alternateMarkdownPath)}">${zh ? "Markdown 原文" : "View Markdown"}</a>`
          : "";
        const toc = items
          ? `<aside class="blog-article-toc"><details class="docs-toc" open><summary>${tocLabel}</summary><nav aria-label="${tocLabel}"><ul>${items}</ul></nav></details></aside>`
          : "";
        return next({
          ...page,
          bodyHtml: `<div class="blog-article-layout${toc ? "" : " blog-article-layout--no-toc"}">
            <div class="blog-article-main">
              <div class="blog-article-topbar">
                <a class="blog-article-back" href="${backHref}">${backLabel}</a>
                <div class="blog-article-meta">
                  ${published ? `<time datetime="${escape(published)}">${escape(published)}</time><span>·</span>` : ""}
                  <span>${readTime}</span>
                  ${mdChip}
                </div>
              </div>
              <div class="blog-article-body">${page.bodyHtml}</div>
            </div>
            ${toc}
          </div><script src="/assets/docs-layout.js" defer></script>`,
        });
      }

      // Keep section indexes and details in the documentation shell, using canonical sources.
      if (!/^(getting-started|concepts|guides|reference)\/.+\.md$/.test(source)) {
        return next(page);
      }
      const labels = zh
        ? {
            docs: "文档导航",
            menu: "浏览文档",
            toc: "本页提纲",
            skip: "跳到正文",
            home: "首页",
            md: "Markdown 原文",
            prev: "上一篇",
            next: "下一篇",
            pager: "文档翻页",
          }
        : {
            docs: "Documentation",
            menu: "Browse docs",
            toc: "On this page",
            skip: "Skip to content",
            home: "Home",
            md: "View Markdown",
            prev: "Previous",
            next: "Next",
            pager: "Documentation pagination",
          };
      const current = normalize(page.canonicalPath || page.requestPath);
      const groups = navigation[zh ? "zh-CN" : "en"];
      const sidebar = groups.map((group, groupIndex) => {
        const isCurrentGroup = group.pages.some((entry) => normalize(entry.href) === current);
        let lastSubgroup = null;
        const listHtml = group.pages.map((entry) => {
          let subhead = "";
          if (entry.subgroup && entry.subgroup !== lastSubgroup) {
            lastSubgroup = entry.subgroup;
            subhead = `<li class="docs-nav__subhead" role="presentation">${escape(entry.subgroup)}</li>`;
          }
          const isCurrent = normalize(entry.href) === current;
          return `${subhead}<li><a href="${escape(entry.href)}"${isCurrent ? ' aria-current="page"' : ""}>${escape(entry.title)}</a></li>`;
        }).join("");
        return `<section class="docs-nav__group" data-group-active="${isCurrentGroup || groupIndex === 0 ? "true" : "false"}">
        <h2>${escape(group.label)}</h2><ul>${listHtml}</ul></section>`;
      }).join("");

      const items = extractTocItems(page.bodyHtml);
      const toc = items ? `<details class="docs-toc" open>
        <summary>${labels.toc}</summary><nav aria-label="${labels.toc}"><ul>${items}</ul></nav>
        </details>` : "";

      // Render breadcrumbs, Markdown chip, and Prev/Next pagination on real site requests.
      let topbar = "";
      let pager = "";
      if (page.alternateMarkdownPath) {
        const flat = groups.flatMap((group) =>
          group.pages.map((entry) => ({ ...entry, groupLabel: group.label, sectionHref: group.pages[0]?.href }))
        );
        const idx = flat.findIndex((entry) => normalize(entry.href) === current);
        const activeEntry = idx >= 0 ? flat[idx] : null;
        const homeHref = zh ? "/zh-CN/" : "/";
        const crumbs = activeEntry
          ? `<nav class="docs-breadcrumbs" aria-label="Breadcrumb"><a href="${homeHref}">${labels.home}</a><span aria-hidden="true">/</span>${
              normalize(activeEntry.sectionHref || "") !== current
                ? `<a href="${escape(activeEntry.sectionHref)}">${escape(activeEntry.groupLabel)}</a>`
                : `<span>${escape(activeEntry.groupLabel)}</span>`
            }${activeEntry.subgroup ? `<span aria-hidden="true">/</span><span>${escape(activeEntry.subgroup)}</span>` : ""}</nav>`
          : "";
        topbar = `<div class="docs-content__topbar">${crumbs}<a class="docs-md-chip" href="${escape(page.alternateMarkdownPath)}">${labels.md}</a></div>`;

        if (idx >= 0) {
          const prev = idx > 0 ? flat[idx - 1] : null;
          const nextEntry = idx < flat.length - 1 ? flat[idx + 1] : null;
          if (prev || nextEntry) {
            pager = `<nav class="docs-pager" aria-label="${labels.pager}">
              ${prev ? `<a class="docs-pager__link docs-pager__link--prev" href="${escape(prev.href)}"><small>← ${labels.prev}</small><strong>${escape(prev.title)}</strong></a>` : "<span></span>"}
              ${nextEntry ? `<a class="docs-pager__link docs-pager__link--next" href="${escape(nextEntry.href)}"><small>${labels.next} →</small><strong>${escape(nextEntry.title)}</strong></a>` : "<span></span>"}
            </nav>`;
          }
        }
      }

      const featuredHub = source === "guides/README.md" && page.alternateMarkdownPath
        ? renderGuidesHubHeader(zh)
        : "";
      const guides = source === "guides/README.md" && page.listingEntries?.length
        ? groups.find(group => group.pages[0].href.endsWith("/guides/"))
        : null;
      const catalog = guides
        ? renderGuideCatalog(guides.pages, page.listingEntries, guides.label)
        : CATALOG_SLOT;

      return next({
        ...page,
        ...(guides ? { listingEntries: [] } : {}),
        bodyHtml: `<div class="docs-layout${toc ? "" : " docs-layout--no-toc"}">
          <a class="docs-skip" href="#docs-content">${labels.skip}</a>
          <details class="docs-sidebar" open>
            <summary>${labels.menu}</summary><nav aria-label="${labels.docs}">${sidebar}</nav>
          </details>
          ${toc}
          <div class="docs-content" id="docs-content" tabindex="-1">${topbar}${page.bodyHtml}${featuredHub}${catalog}${pager}</div>
        </div><script src="/assets/docs-layout.js" defer></script>`,
      });
    },
    transformHtml(html) {
      if (!CATALOG_SLOT_RE.test(html)) return html;
      const catalogMatch = html.match(/<section class="catalog-page"(?=[\s>])[\s\S]*?<\/section>/);
      if (!catalogMatch) {
        return html.replace(CATALOG_SLOT_RE, "");
      }
      const catalogHtml = catalogMatch[0];
      return html.replace(catalogHtml, "").replace(CATALOG_SLOT_RE, () => catalogHtml);
    },
  };
}
