// Verify the actual deployment artifact, including mdorigin's code-config bundling.
import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import worker from "./dist/cloudflare/worker.mjs";
import { documentationLayout } from "../.theme/docs-layout.mjs";

const navigation = JSON.parse(await readFile(new URL("./dist/content/assets/docs-navigation.json", import.meta.url)));
const env = {
  ASSETS: {
    async fetch(request) {
      const pathname = new URL(typeof request === "string" ? request : request.url).pathname;
      try {
        return new Response(await readFile(new URL(`./dist/cloudflare/assets${pathname}`, import.meta.url)));
      } catch (error) {
        if (error.code === "ENOENT") return new Response("Not found", { status: 404 });
        throw error;
      }
    },
  },
};
async function fetchPage(route, accept = "text/html") {
  const response = await worker.fetch(new Request(`https://holon.invalid${route}`, {
    headers: { accept, "accept-language": route.startsWith("/zh-CN/") ? "zh-CN" : "en" },
  }), env, { waitUntil: (promise) => promise.catch((error) => { throw error; }) });
  assert.equal(response.status, 200, route);
  return response.text();
}

function checkGuideIndex(pages, sidebar, html, markdown) {
  const root = pages[0].href;
  const expected = [];
  let previous;
  for (const { subgroup, href } of pages.slice(1)) {
    assert.ok(subgroup, href);
    if (subgroup !== previous) expected.push(subgroup);
    expected.push(href);
    previous = subgroup;
  }
  const section = sidebar.split('<section class="docs-nav__group"')
    .find(part => part.includes(`href="${root}"`));
  const catalog = html.match(/<section class="catalog-page"[^>]*>([\s\S]*?)<\/section>/g);
  assert.equal(catalog?.length, 1, root);
  const index = markdown.match(/<!-- INDEX:START -->([\s\S]*?)<!-- INDEX:END -->/)?.[1];
  assert.ok(index, root);
  for (const fragment of [section, catalog[0]]) {
    const items = [...fragment.matchAll(/<h2>([^<]+)<\/h2>|class="docs-nav__subhead"[^>]*>([^<]+)<|href="([^"]+)"/g)]
      .map(([, heading, label, href]) => href ?? (heading ?? label).replaceAll("&amp;", "&"));
    assert.deepEqual(fragment === section ? items.slice(2) : items, expected, root);
  }
  const items = [...index.matchAll(/^## (.+)$|^- \[.*\]\(\.\/([^/]+)\.md\)$/gm)]
    .map(([, heading, slug]) => heading ?? root + slug);
  assert.deepEqual(items, expected, `Markdown guide order: ${root}`);
}

let pages = 0;
let indexes = 0;
for (const [locale, groups] of Object.entries(navigation)) {
  for (const group of groups) {
    for (const entry of group.pages) {
      assert.notEqual(entry.subgroup, "More", `No ungrouped fallback in EN nav: ${entry.href}`);
      assert.notEqual(entry.subgroup, "更多", `No ungrouped fallback in zh-CN nav: ${entry.href}`);
      assert.equal(entry.href.startsWith("/zh-CN/"), locale === "zh-CN");
      const html = await fetchPage(entry.href);
      if (locale === "zh-CN") {
        assert.ok(html.includes('<p class="site-header__title"><a href="/zh-CN/">'),
          `zh-CN brand logo stays in locale: ${entry.href}`);
      }
      assert.ok(html.includes('<div class="docs-layout'), `Document shell: ${entry.href}`);
      assert.equal((html.match(/<div class="docs-layout/g) || []).length, 1, entry.href);
      if (entry.href.endsWith("/")) {
        indexes++;
        const catalogIdx = html.indexOf('<section class="catalog-page"');
        const pagerIdx = html.indexOf('class="docs-pager"');
        assert.ok(catalogIdx > html.indexOf('id="docs-content"'),
          `Section catalog renders inside #docs-content: ${entry.href}`);
        if (pagerIdx >= 0) {
          assert.ok(catalogIdx < pagerIdx,
            `Section catalog precedes Prev/Next pager: ${entry.href}`);
        }
      }
      assert.ok(html.includes('id="docs-content" tabindex="-1"'), `Skip target: ${entry.href}`);
      const sidebar = html.match(/<details class="docs-sidebar"[\s\S]*?<\/details>/)?.[0];
      assert.ok(sidebar, `Server-rendered navigation: ${entry.href}`);
      assert.equal((sidebar.match(/aria-current="page"/g) || []).length, 1, entry.href);
      assert.ok(sidebar.includes(`href="${entry.href}" aria-current="page"`), entry.href);
      for (const [, href] of sidebar.matchAll(/href="([^"]+)"/g)) {
        assert.equal(href.startsWith("/zh-CN/"), locale === "zh-CN", href);
      }
      const toc = html.match(/<details class="docs-toc"[\s\S]*?<\/details>/)?.[0] || "";
      for (const [, id] of toc.matchAll(/href="#([^"]+)"/g)) {
        assert.ok(html.includes(`id="${id}"`), `TOC target exists: ${entry.href}#${id}`);
      }
      const markdown = await fetchPage(entry.href, "text/markdown");
      if (entry.href.endsWith("/guides/")) checkGuideIndex(group.pages, sidebar, html, markdown);
      assert.ok(!markdown.includes('class="docs-layout'), "Markdown negotiation remains unchanged");
      pages++;
    }
  }
}
assert.equal(indexes, 8, "All four bilingual section indexes use the documentation shell");
for (const route of ["/", "/zh-CN/", "/blog/", "/zh-CN/blog/", "/templates/", "/zh-CN/templates/",
  "/privacy"]) {
  assert.ok(!(await fetchPage(route)).includes('<div class="docs-layout'), route);
}
const blogIndex = await fetchPage("/blog/");
// Keep client downloads ahead of setup and feature details on both homepages.
let stable;
for (const route of ["/", "/zh-CN/"]) {
  const html = await fetchPage(route);
  const recommended = html.match(/class="home-start__boundary"[^>]*>[^<]*<a href="https:\/\/github\.com\/holon-run\/holon\/releases\/tag\/(v\d+\.\d+\.\d+)">\1<\/a>/);
  assert.ok(recommended, `Expected a stable release link with matching text: ${route}`);
  stable ??= recommended[1];
  assert.equal(recommended[1], stable, `Recommended release differs: ${route}`);
  for (const [, href] of html.matchAll(/href="([^"]+\.apk)"/g)) {
    assert.equal(href, `https://github.com/holon-run/holon/releases/download/${stable}/holon-android-${stable}.apk`,
      `Android download must match the recommended release: ${route}`);
  }
  const clients = html.indexOf('id="clients"');
  assert.ok(clients >= 0 && clients < html.indexOf('id="install"'), `Client downloads near the top: ${route}`);
  assert.ok(clients < html.indexOf("</section>", html.indexOf('class="home-hero"')), `Downloads inside hero: ${route}`);
  const downloads = html.slice(clients, html.indexOf("</section>", clients));
  assert.match(downloads, /href="https:\/\/apps\.apple\.com\/[^"]*id6819978897"/);
  assert.match(downloads, /href="https:\/\/github\.com\/holon-run\/holon\/releases\/download\/[^"]+\.apk"/);
  assert.match(downloads, /<a href="https:\/\/testflight\.apple\.com\/join\/XkTfN12S">/);
  assert.ok(downloads.indexOf("apps.apple.com") < downloads.indexOf("testflight.apple.com"),
    `App Store precedes the secondary TestFlight link: ${route}`);
  assert.ok(!downloads.includes("groups.google.com"), `No testing-group detour: ${route}`);
  assert.ok(!html.includes("groups.google.com/g/holon-pioneers/c/Cgs_KEAjdN0"), route);
}
// Compare only feature notices, not historical release references or blog posts.
async function betaNotices(locale) {
  const notices = [];
  for (const section of ["concepts", "guides", "reference"]) {
    const dir = new URL(`../${locale}${section}/`, import.meta.url);
    for (const file of await readdir(dir, { recursive: true })) {
      if (!file.endsWith(".md")) continue;
      const text = await readFile(new URL(file, dir), "utf8");
      for (const line of text.split("\n")) {
        if (!line.includes("**Beta**")) continue;
        const tag = line.match(/`(v\d+\.\d+\.\d+)-beta\.\d{8}(?:\.\d+)?`/);
        assert.ok(tag, `Include the first beta tag on the notice line: ${locale}${section}/${file}`);
        assert.ok(tag[1].localeCompare(stable, "en", { numeric: true }) > 0,
          `Review obsolete Beta notice in ${locale}${section}/${file}: ${tag[0]} vs ${stable}`);
        notices.push(`${section}/${file}: ${tag[0]}`);
      }
    }
  }
  return notices.sort();
}
assert.deepEqual(await betaNotices("zh-CN/"), await betaNotices(""), "Beta notices differ across locales");

for (const route of ["/guides/connect-ios-client", "/zh-CN/guides/connect-ios-client"]) {
  const html = await fetchPage(route);
  assert.ok(html.includes("apps.apple.com/us/app/holon-agent-remote/id6819978897"), route);
  assert.ok(html.includes("testflight.apple.com/join/XkTfN12S"), route);
}
const blogRoute = [...blogIndex.matchAll(/href="(\/blog\/[^"#?]+)"/g)]
  .map((match) => match[1]).find((href) => !href.endsWith("/") && !href.endsWith(".md"));
assert.ok(blogRoute, "Blog has at least one article");
assert.ok(!(await fetchPage(blogRoute)).includes('<div class="docs-layout'), blogRoute);
const redirect = await worker.fetch(new Request("https://holon.invalid/guides/quick-examples"),
  env, {});
assert.equal(redirect.status, 308);
assert.equal(new URL(redirect.headers.get("location"), "https://holon.invalid").pathname,
  "/getting-started/first-agent");
const alias = await fetchPage("/getting-started/first-agent");
assert.ok(alias.includes('href="/getting-started/first-agent" aria-current="page"'),
  "Aliases select navigation using the canonical page");

// Exercise headings that are rare in current content and routes without a TOC.
const plugin = documentationLayout(navigation);
const base = {
  kind: "page", sourcePath: "guides/example.md", locale: "en",
  requestPath: "/guides/example", canonicalPath: "/guides/example",
};
const rendered = plugin.renderPage({
  ...base,
  bodyHtml: '<h2 id="a">A &amp; <code>B</code></h2><h3 id="a-2">Again</h3><pre>&lt;h2 id="fake"&gt;Example&lt;/h2&gt;</pre>',
}, {}, (page) => page.bodyHtml);
assert.ok(rendered.includes('href="#a">A &amp; B</a>'));
assert.ok(rendered.includes('href="#a-2"'));
assert.ok(!rendered.includes('href="#fake"'));
assert.ok(plugin.renderPage({ ...base, bodyHtml: "<p>No headings</p>" }, {},
  (page) => page.bodyHtml).includes("docs-layout--no-toc"));
for (const locale of ["en", "zh-CN"]) {
  const prefix = locale === "en" ? "" : "zh-CN/";
  for (const name of ["README", "index"]) {
    for (const kind of ["page", "listing"]) {
      const html = plugin.renderPage({
        ...base, kind, locale, sourcePath: `${prefix}guides/${name}.md`,
        canonicalPath: `/${prefix}guides/`, bodyHtml: "<h1>Guides</h1>",
      }, {}, (page) => page.bodyHtml);
      assert.ok(html.includes("docs-layout--no-toc"), `${locale}/${name}/${kind}`);
      assert.ok(html.includes(`href="/${prefix}guides/" aria-current="page"`));
      assert.ok(!html.includes('class="docs-toc"'), "Do not invent a TOC for a flat index");
    }
  }
}
console.log(`Documentation layout verified for ${pages} bilingual pages (${indexes} indexes), Blog, aliases and Markdown.`);
