import { useCallback, useEffect, useLayoutEffect, useMemo, useSyncExternalStore } from "react";

import { createRuntimeClient } from "./client";
import { getRuntimeConnectionConfig, useRuntimeStore, type RuntimeStoreState } from "./runtime-store";
import { currentRemoteKey } from "./session-cache";
import { agentPresentationCacheKey } from "./agent-presentation-cache";
import { conversationCacheKey, resolveConversationScopeKey, useConversationScopeStore } from "./conversation-scope-store";
import {
  acquireAgentAccess, agentAccessKey, agentAccessRejection, agentAccessRevision, agentAccessSnapshot, rejectAgentAccess, retryAgentAccess,
  setAgentAccessContext, subscribeAgentAccess,
} from "./agent-access-records";
export type { AgentAccessStatus } from "./agent-access-records";

function accessContextKey(state: RuntimeStoreState) {
  const { bootstrap: { connection }, currentUser: user, currentUserLoaded, discovery } = state;
  return JSON.stringify([connection.mode, connection.baseUrl, getRuntimeConnectionConfig().token, currentUserLoaded,
    connection.authRequired, discovery?.freshness === "unauthorized", user?.authMethod, user?.userId]);
}

/** Cached history is presentation only; every route entry revalidates access. */
export function useAgentAccess(agentId: string | undefined, expectedIncarnation?: number) {
  const connection = useRuntimeStore((state) => state.bootstrap.connection);
  const user = useRuntimeStore((state) => state.currentUser);
  const userLoaded = useRuntimeStore((state) => state.currentUserLoaded);
  // Roster HTTP 401 is the live auth-rejection signal (#3808 slice 2); the
  // dormant global stream status no longer exists.
  const authRejected = useRuntimeStore((state) => state.discovery?.freshness === "unauthorized");
  const config = getRuntimeConnectionConfig();
  const client = useMemo(() => createRuntimeClient(config), [connection.mode, connection.baseUrl, config.token]);
  const contextKey = useRuntimeStore(accessContextKey);
  const identityKey = JSON.stringify([contextKey, agentId]);
  const key = agentAccessKey(JSON.stringify([identityKey, expectedIncarnation]), identityKey, expectedIncarnation);
  const remoteKey = currentRemoteKey(connection);
  useSyncExternalStore(subscribeAgentAccess, agentAccessRevision);
  const recorded = agentAccessSnapshot(key);
  const incarnation = recorded.agent?.incarnation ?? recorded.historyRead?.incarnation;
  const scopeKey = agentId && incarnation !== undefined
    ? resolveConversationScopeKey(remoteKey, agentId, user, incarnation) : "";
  const mirror = useConversationScopeStore((state) => state.scopes[scopeKey]);
  const rejectedError = mirror?.status.kind === "terminal_error" || mirror?.status.kind === "recoverable_error"
    ? mirror.status.error : undefined;
  const rejected = agentAccessRejection(rejectedError);
  // A pinned summary is enough to start read-only snapshot hydration. Waiting
  // for a warm scope here would prevent that scope from mounting after reload.
  const warm = user !== undefined && recorded.agent?.incarnation !== undefined;
  const access = rejected ? { ...recorded, status: rejected, agent: undefined, historyRead: undefined }
    : recorded.status === "available" || warm ? recorded
    : { ...recorded, status: recorded.status === "revalidating" ? "loading" as const : recorded.status, agent: undefined };
  const parent = access.parent;
  const retry = useCallback(() => retryAgentAccess(key), [key]);
  const rejectInput = useCallback((error: unknown) => rejectAgentAccess(key, error), [key]);

  useLayoutEffect(() => {
    if (rejected) rejectAgentAccess(key, rejectedError);
  }, [key, rejected, rejectedError]);

  useEffect(() => {
    setAgentAccessContext(contextKey);
    if (!agentId || !userLoaded || connection.authRequired || authRejected) return;
    return acquireAgentAccess({
      key, identityKey, agentId, expectedIncarnation, client, verifiedSubject: user !== undefined,
      scopeKey: (incarnation) => resolveConversationScopeKey(remoteKey, agentId, user, incarnation),
      cacheKey: (incarnation) => conversationCacheKey(remoteKey, user, incarnation),
      presentationCacheKey: agentPresentationCacheKey(remoteKey, user, agentId),
      rosterCacheKey: agentPresentationCacheKey(remoteKey, user),
    });
  }, [key, identityKey, contextKey, agentId, expectedIncarnation, client, remoteKey, user?.authMethod, user?.userId, userLoaded, connection.authRequired, authRejected]);

  // State admission survives transient background errors, but not route reentry.
  // Recheck the live stores even if React hasn't rendered a rejection yet.
  const management = agentId && incarnation !== undefined && access.status === "available"
    && access.agent?.id === agentId && !access.historyRead && userLoaded && !connection.authRequired && !authRejected
    ? {
      agentId, incarnation,
      isAdmitted: (state: RuntimeStoreState) => {
        const live = agentAccessSnapshot(key);
        const status = useConversationScopeStore.getState().scopes[scopeKey]?.status;
        const error = status?.kind === "terminal_error" || status?.kind === "recoverable_error" ? status.error : undefined;
        return accessContextKey(state) === contextKey && !agentAccessRejection(error)
          && live.status === "available" && live.stateReadId === recorded.stateReadId
          && live.agent?.id === agentId && live.agent.incarnation === incarnation && !live.historyRead;
      },
    } : undefined;
  return { ...access, parentTaskId: access.parentAgentId ? parent?.taskId : undefined, retry, rejectInput, management };
}
