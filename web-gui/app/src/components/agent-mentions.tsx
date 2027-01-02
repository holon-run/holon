import type { Link, Root, Text } from "mdast";
import { createContext, useContext } from "react";
import { SKIP, visit } from "unist-util-visit";
import { isPlainLeftClick, pathForRoute } from "../app/routes";

export const AgentMentionContext = createContext<{
  ids: ReadonlySet<string>;
  onOpenAgent?: (id: string) => void;
} | null>(null);

// Match the composer's start boundaries and the runtime's ASCII agent IDs.
const mention = /(?<=^|[\s([{，。！？：、（\p{Script=Han}])@agent:([A-Za-z0-9_.-]+)(?![A-Za-z0-9_.@/-])/gu;

export function remarkAgentMentions() {
  return (tree: Root) => {
    visit(tree, (node, index, parent) => {
      if (node.type === "link" || node.type === "linkReference") return SKIP;
      if (node.type !== "text" || index == null || !parent || !node.value.includes("@agent:")) return;
      const parts: (Text | Link)[] = [];
      let start = 0;
      for (const match of node.value.matchAll(mention)) {
        if (match.index > start) parts.push({ type: "text", value: node.value.slice(start, match.index) });
        parts.push({
          type: "link", url: "", children: [{ type: "text", value: match[0] }],
          data: { hProperties: { "data-agent-mention": match[1] } },
        });
        start = match.index + match[0].length;
      }
      if (!start) return;
      if (start < node.value.length) parts.push({ type: "text", value: node.value.slice(start) });
      parent.children.splice(index, 1, ...parts);
      return [SKIP, index + parts.length];
    });
  };
}

export function AgentMention({ candidate }: { candidate: string }) {
  const context = useContext(AgentMentionContext);
  // Prefer an exact ID, then allow sentence-ending periods.
  const id = context?.ids.has(candidate) ? candidate : candidate.replace(/\.+$/, "");
  if (!context?.ids.has(id)) return `@agent:${candidate}`;
  return (
    <>
      <a href={pathForRoute("agent", id)} onClick={(event) => {
        if (!context.onOpenAgent || !isPlainLeftClick(event)) return;
        event.preventDefault();
        context.onOpenAgent(id);
      }}>@agent:{id}</a>
      {candidate.slice(id.length)}
    </>
  );
}
