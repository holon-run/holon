import { expect, it } from "vitest";
import { agentCompletionAt } from "./ComposerTextarea";

it.each(["me@web", "@@web", "https://example.test/@web", "`const x = @web", "```ts\n  @web",
  "~~~\n@web", "@agent:holon-web", "hello @web "])("leaves %s alone", (text) => {
  expect(agentCompletionAt(text, text.length)).toBeNull();
});

it("keeps the original UTF-16 range and ignores text after the caret", () => {
  const prefix = "👍 参考：";
  const end = prefix.length + "@界面".length;
  expect(agentCompletionAt(`${prefix}@界面，核对`, end)).toEqual({ start: prefix.length, end, query: "界面" });
});
