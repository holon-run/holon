// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { ConnectorCatalog } from "../../../runtime/types";
import {
  clearConnectorCatalogCache,
  CONNECTOR_CATALOG_FRESH_TTL_MS,
  CONNECTOR_CATALOG_STALE_TTL_MS,
  readCachedConnectorCatalog,
  writeCachedConnectorCatalog,
} from "./connector-catalog-cache";

const sampleCatalog: ConnectorCatalog = {
  origin: "https://holon.run",
  connectors: [
    {
      id: "billing",
      name: "Billing API",
      summary: "Invoices",
      latestVersion: "1.0.0",
      versions: [],
    },
  ],
};

beforeEach(() => {
  clearConnectorCatalogCache();
});

afterEach(() => {
  clearConnectorCatalogCache();
});

describe("connector-catalog-cache", () => {
  it("normalizes empty baseUrl and /api to the same scope key", () => {
    const now = 1_700_000_000_000;
    writeCachedConnectorCatalog("/api/", sampleCatalog, now);

    const fromEmpty = readCachedConnectorCatalog("", now + 1000);
    const fromApi = readCachedConnectorCatalog("/api", now + 1000);
    expect(fromEmpty?.catalog.origin).toBe("https://holon.run");
    expect(fromEmpty?.isFresh).toBe(true);
    expect(fromApi?.catalog.connectors).toHaveLength(1);
  });

  it("marks entries stale after fresh TTL and evicts them after stale TTL", () => {
    const base = 1_700_000_000_000;
    writeCachedConnectorCatalog("https://runtime.example", sampleCatalog, base);

    const stale = readCachedConnectorCatalog(
      "https://runtime.example",
      base + CONNECTOR_CATALOG_FRESH_TTL_MS + 1,
    );
    expect(stale).not.toBeNull();
    expect(stale?.isFresh).toBe(false);

    const expired = readCachedConnectorCatalog(
      "https://runtime.example",
      base + CONNECTOR_CATALOG_STALE_TTL_MS + 1,
    );
    expect(expired).toBeNull();
    expect(
      window.localStorage.getItem("holon.webGui.connectorCatalogCache.v1:https://runtime.example"),
    ).toBeNull();
  });

  it("ignores corrupted localStorage payloads cleanly", () => {
    window.localStorage.setItem(
      "holon.webGui.connectorCatalogCache.v1:https://runtime.example",
      "{not-valid-json",
    );
    expect(readCachedConnectorCatalog("https://runtime.example")).toBeNull();

    window.localStorage.setItem(
      "holon.webGui.connectorCatalogCache.v1:https://runtime.example",
      JSON.stringify({ fetchedAt: Date.now(), catalog: { origin: "x", connectors: "invalid" } }),
    );
    expect(readCachedConnectorCatalog("https://runtime.example")).toBeNull();
  });
});
