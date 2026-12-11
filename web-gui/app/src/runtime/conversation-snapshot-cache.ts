import {
  decodeConversationSummaryResponse,
} from "@holon/conversation-sdk";

import type {
  ConversationSnapshotCache,
  ConversationSnapshotCacheEntry,
} from "@holon/conversation-sdk";

import {
  cacheClearConversationScope,
  SNAPSHOT_CACHE_READ_TIMEOUT_MS,
  SNAPSHOT_CACHE_SCHEMA_VERSION,
  cacheGetConversationSnapshot,
  cachePutConversationSnapshot,
} from "./idb-cache";

const traceHydration = import.meta.env.DEV || import.meta.env.MODE === "e2e";

function measure(stage: string, start: number, outcome: string): void {
  performance.measure(`holon:conversation-cache:${stage}`, { start, detail: { outcome } });
}

// Timer drift distinguishes event loop stalls from time waiting on storage.
// Keep these local DevTools/CI timings free of scope identifiers or payloads.
function sampleEventLoop(): () => void {
  const intervalMs = 100;
  let deadline = performance.now() + intervalMs;
  const recordDrift = () => {
    const now = performance.now();
    if (now - deadline >= 50) measure("event-loop-delay", deadline, "late");
    deadline = now + intervalMs;
  };
  const timer = setInterval(recordDrift, intervalMs);
  return () => { clearInterval(timer); recordDrift(); };
}

/**
 * IndexedDB-backed stale-while-revalidate cache of the most recent bootstrap
 * snapshot for one remote+agent scope. A cached snapshot renders instantly
 * on open while the controller revalidates against the server (fresh
 * snapshot, or a 304 confirmed by the cached ETag).
 */
export function createConversationSnapshotCache(
  remoteKey: string,
  agentId: string,
): ConversationSnapshotCache {
  let revoked = false;
  return {
    loadTimeoutMs: SNAPSHOT_CACHE_READ_TIMEOUT_MS,
    async load() {
      if (revoked) return null;
      const start = traceHydration ? performance.now() : 0;
      const stopProbe = traceHydration ? sampleEventLoop() : undefined;
      let outcome = "miss";
      try {
        const entry = await cacheGetConversationSnapshot(remoteKey, agentId, traceHydration ? measure : undefined);
        if (revoked || entry?.schemaVersion !== SNAPSHOT_CACHE_SCHEMA_VERSION) return null;
        const decodeStart = traceHydration ? performance.now() : 0;
        try {
          const summary = decodeConversationSummaryResponse(entry.summary);
          outcome = "hit";
          return { etag: entry.etag, summary };
        } catch {
          outcome = "invalid";
          return null;
        } finally {
          if (traceHydration) measure("decode", decodeStart, outcome);
        }
      } finally {
        stopProbe?.();
        if (traceHydration) measure("read", start, outcome);
      }
    },
    async store(input: ConversationSnapshotCacheEntry) {
      if (revoked) return;
      await cachePutConversationSnapshot({
        remoteKey,
        agentId,
        schemaVersion: SNAPSHOT_CACHE_SCHEMA_VERSION,
        etag: input.etag,
        summary: input.summary,
        cachedAt: Date.now(),
      });
    },
    async clear() {
      revoked = true;
      await cacheClearConversationScope(remoteKey, agentId);
    },
  };
}
