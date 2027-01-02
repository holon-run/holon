// Keep mdorigin's links, summaries and article metadata intact in raw Markdown.
import { readFile, writeFile } from "node:fs/promises";

const root = new URL("./dist/content/", import.meta.url);
const navigation = JSON.parse(await readFile(new URL("assets/docs-navigation.json", root)));
for (const groups of Object.values(navigation)) {
  const { pages } = groups.find(group => group.pages[0].href.endsWith("/guides/"));
  const file = new URL(`${pages[0].href.slice(1)}README.md`, root);
  const text = await readFile(file, "utf8");
  const index = /<!-- INDEX:START -->([\s\S]*?)<!-- INDEX:END -->/;
  const blocks = text.match(index)[1].trim().split(/\n\s*\n/);
  const articles = new Map();
  for (const block of blocks) {
    if (block.startsWith("## ")) continue;
    const slug = block.match(/^- \[.*\]\(\.\/([^/]+)\.md\)$/m)?.[1];
    if (!slug || articles.has(slug)) throw new Error(`Unexpected guide entry: ${block}`);
    articles.set(slug, block);
  }
  const output = ["<!-- INDEX:START -->"];
  let previous;
  for (const { href, subgroup } of pages.slice(1)) {
    const slug = href.split("/").at(-1);
    if (!articles.has(slug)) throw new Error(`Guide missing from index: ${href}`);
    if (previous !== subgroup) output.push(`## ${subgroup}`);
    previous = subgroup;
    output.push(articles.get(slug));
    articles.delete(slug);
  }
  if (articles.size) throw new Error(`Unexpected guides: ${[...articles.keys()]}`);
  output.push("<!-- INDEX:END -->");
  await writeFile(file, text.replace(index, () => output.join("\n\n")));
}
