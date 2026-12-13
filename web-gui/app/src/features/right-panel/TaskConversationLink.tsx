import { useTranslation } from "react-i18next";

import { isPlainLeftClick } from "../../app/routes";
import { StatusBadge } from "../../components/ui/StatusChip";
import { useRuntimeStore } from "../../runtime/runtime-store";
import { taskConversationPath } from "../../runtime/task-target";
import type { OperatorAttention, TaskSummary, TaskTargetRef } from "../../runtime/types";

interface ResolvedAgentPresentation {
  name?: string;
  posture?: string;
  operatorAttention?: OperatorAttention | null;
}

function useResolvedTargetAgent(agentId: string | undefined): ResolvedAgentPresentation | undefined {
  const live = useRuntimeStore((state) => {
    if (!agentId) return undefined;
    return (
      state.bootstrap.agents.find((agent) => agent.id === agentId)
      ?? state.sessionsByAgentId[agentId]?.detail?.agent
    );
  });
  const folded = useRuntimeStore((state) => {
    if (!agentId || live) return undefined;
    for (const group of Object.values(state.foldedSubagentsByRootId)) {
      const item = group.items.find((entry) => entry.agentId === agentId);
      if (item) return item;
    }
    return undefined;
  });
  if (live) {
    return {
      name: live.name,
      posture: live.posture,
      operatorAttention: live.operatorAttention ?? null,
    };
  }
  if (folded) {
    return {
      name: folded.name,
      posture: folded.posture,
      operatorAttention: null,
    };
  }
  return undefined;
}

function attentionLabelKey(kind: OperatorAttention["kind"]): string {
  switch (kind) {
    case "waiting_for_operator":
      return "app.attentionWaitingForOperator";
    case "blocked":
      return "app.attentionBlocked";
    case "cleanup_required":
      return "app.attentionCleanupRequired";
    case "deletion_needs_attention":
      return "app.attentionDeletionNeedsAttention";
  }
}

export function TaskConversationLink({ task, target = task.target, fromAgentId, onOpenConversation }: {
  task: TaskSummary;
  target?: TaskTargetRef | null;
  fromAgentId?: string;
  onOpenConversation?: (target: TaskTargetRef) => void;
}) {
  const { t } = useTranslation();
  const resolved = useResolvedTargetAgent(target?.agent_id);
  if (!target) return null;
  const href = taskConversationPath(target, fromAgentId);
  const label = target.kind === "child_agent" ? t("inspector.childAgent") : t("inspector.targetAgent");
  const displayName = resolved?.name?.trim();
  const attention = resolved?.operatorAttention;
  const showPosture = !attention && resolved?.posture && resolved.posture !== "unknown" && resolved.posture !== "idle";

  const identityNode = displayName ? (
    <strong className="task-conversation-name" title={target.agent_id}>
      {displayName}
    </strong>
  ) : (
    <code>{target.agent_id}</code>
  );

  const statusNode = attention ? (
    <span className={`needs-you-badge tone-${attention.kind === "blocked" || attention.kind === "deletion_needs_attention" ? "danger" : "attention"}`}>
      {t(attentionLabelKey(attention.kind))}
    </span>
  ) : showPosture ? (
    <StatusBadge className="state-chip" kind="task" value={resolved.posture!} />
  ) : null;

  if (!href) {
    return (
      <p className="inspector-muted task-conversation">
        {label}: {identityNode}
        {statusNode ? <>{" "}{statusNode}</> : null}
        {" · "}{t("inspector.unknownTargetIdentity")}
      </p>
    );
  }
  return (
    <p className="inspector-muted task-conversation">
      {label}: {identityNode}
      {statusNode ? <>{" "}{statusNode}</> : null}
      {" "}
      <a
        className="task-conversation-open"
        href={href}
        aria-label={t("inspector.openAgentConversation")}
        onClick={(event) => {
          if (!onOpenConversation || !isPlainLeftClick(event)) return;
          event.preventDefault();
          onOpenConversation(target);
        }}
      >
        {t("inspector.openConversation")}
      </a>
    </p>
  );
}
