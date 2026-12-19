import type {
  ConnectorCatalog,
  ConnectorDetail,
  InstalledConnectorPackage,
} from "../../../runtime/types";

const STORAGE_KEY_PREFIX = "holon.webGui.connectorCatalogCache.v1:";
export const CONNECTOR_CATALOG_FRESH_TTL_MS = 10 * 60 * 1000;
export const CONNECTOR_CATALOG_STALE_TTL_MS = 24 * 60 * 60 * 1000;

export interface CachedConnectorCatalog {
  catalog: ConnectorCatalog;
  fetchedAt: number;
  isFresh: boolean;
}

interface StoredCatalogEnvelope {
  catalog: ConnectorCatalog;
  fetchedAt: number;
}

const memoryCatalogCache = new Map<string, StoredCatalogEnvelope>();
const memoryInstalledPackagesCache = new Map<string, InstalledConnectorPackage[]>();
const memoryConnectorDetailsCache = new Map<string, Record<string, ConnectorDetail>>();

function scopeKey(baseUrl?: string): string {
  const trimmed = (baseUrl?.trim() ?? "").replace(/\/+$/, "");
  if (!trimmed || trimmed === "/api") return "same-origin";
  return trimmed;
}

function storageKey(baseUrl?: string): string {
  return `${STORAGE_KEY_PREFIX}${scopeKey(baseUrl)}`;
}

function readFromStorage(baseUrl?: string): StoredCatalogEnvelope | null {
  try {
    const raw = window.localStorage.getItem(storageKey(baseUrl));
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<StoredCatalogEnvelope>;
    if (
      !parsed
      || typeof parsed.fetchedAt !== "number"
      || !parsed.catalog
      || !Array.isArray(parsed.catalog.connectors)
    ) {
      return null;
    }
    return {
      catalog: parsed.catalog,
      fetchedAt: parsed.fetchedAt,
    };
  } catch {
    return null;
  }
}

export function readCachedConnectorCatalog(
  baseUrl?: string,
  now = Date.now(),
): CachedConnectorCatalog | null {
  const key = scopeKey(baseUrl);
  const entry = memoryCatalogCache.get(key) ?? readFromStorage(baseUrl);
  if (!entry) return null;
  const age = Math.max(0, now - entry.fetchedAt);
  if (age > CONNECTOR_CATALOG_STALE_TTL_MS) {
    memoryCatalogCache.delete(key);
    try {
      window.localStorage.removeItem(storageKey(baseUrl));
    } catch {
      // Ignore storage cleanup failure when storage is blocked.
    }
    return null;
  }
  memoryCatalogCache.set(key, entry);
  return {
    catalog: entry.catalog,
    fetchedAt: entry.fetchedAt,
    isFresh: age < CONNECTOR_CATALOG_FRESH_TTL_MS,
  };
}

export function writeCachedConnectorCatalog(
  baseUrl: string | undefined,
  catalog: ConnectorCatalog,
  now = Date.now(),
): CachedConnectorCatalog {
  const key = scopeKey(baseUrl);
  const entry: StoredCatalogEnvelope = { catalog, fetchedAt: now };
  memoryCatalogCache.set(key, entry);
  try {
    window.localStorage.setItem(storageKey(baseUrl), JSON.stringify(entry));
  } catch {
    // In-memory cache still works when browser storage is unavailable or full.
  }
  return { catalog, fetchedAt: now, isFresh: true };
}

export function readCachedInstalledPackages(
  baseUrl?: string,
): InstalledConnectorPackage[] | null {
  return memoryInstalledPackagesCache.get(scopeKey(baseUrl)) ?? null;
}

export function writeCachedInstalledPackages(
  baseUrl: string | undefined,
  packages: InstalledConnectorPackage[],
): void {
  memoryInstalledPackagesCache.set(scopeKey(baseUrl), packages);
}

export function readCachedConnectorDetails(
  baseUrl?: string,
): Record<string, ConnectorDetail> | null {
  return memoryConnectorDetailsCache.get(scopeKey(baseUrl)) ?? null;
}

export function writeCachedConnectorDetails(
  baseUrl: string | undefined,
  details: Record<string, ConnectorDetail>,
): void {
  memoryConnectorDetailsCache.set(scopeKey(baseUrl), details);
}

export function clearConnectorCatalogCache(): void {
  memoryCatalogCache.clear();
  memoryInstalledPackagesCache.clear();
  memoryConnectorDetailsCache.clear();
  try {
    const keys: string[] = [];
    for (let i = 0; i < window.localStorage.length; i += 1) {
      const k = window.localStorage.key(i);
      if (k?.startsWith(STORAGE_KEY_PREFIX)) keys.push(k);
    }
    for (const k of keys) {
      window.localStorage.removeItem(k);
    }
  } catch {
    // Ignore when localStorage is unavailable.
  }
}
