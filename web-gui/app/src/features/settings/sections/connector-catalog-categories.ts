import officialCategoriesData from "../../../../../../connectors/categories.json";
import type { ConnectorCatalogEntry } from "../../../runtime/types";

interface OfficialCategoryItem {
  slug: string;
  labels: {
    en: string;
    "zh-CN": string;
  };
}

interface OfficialCategoriesRegistry {
  schema: number;
  categories: OfficialCategoryItem[];
  defaults: Record<string, string[]>;
}

const registry = officialCategoriesData as OfficialCategoriesRegistry;

const categoryOrder = new Map<string, number>(
  registry.categories.map((item, index) => [item.slug, index]),
);

const labelsBySlug = new Map<string, { en: string; "zh-CN": string }>(
  registry.categories.map((item) => [item.slug, item.labels]),
);

const defaultsById = new Map<string, readonly string[]>(
  Object.entries(registry.defaults),
);

const OFFICIAL_ORIGIN_HOST = "holon.run";

/**
 * True only for the official built-in catalog origin (`https://holon.run`).
 * Third-party origins never inherit official default categories by colliding id.
 */
export function isOfficialCatalogOrigin(origin?: string | null): boolean {
  if (!origin) return false;
  try {
    const parsed = new URL(origin.trim());
    return (
      parsed.protocol === "https:"
      && parsed.hostname.toLowerCase() === OFFICIAL_ORIGIN_HOST
      && (parsed.port === "" || parsed.port === "443")
      && (parsed.pathname === "" || parsed.pathname === "/")
      && !parsed.username
      && !parsed.password
      && !parsed.search
      && !parsed.hash
    );
  } catch {
    return false;
  }
}

/**
 * Display-only effective categories for a catalog entry:
 * 1. Explicit `entry.categories` from server/index always takes precedence.
 * 2. When missing and the catalog comes from the official origin, fall back to
 *    the bundled `connectors/categories.json` defaults map (supports older
 *    servers and older local caches without mutating cached raw data).
 * 3. Otherwise uncategorized (`[]`).
 */
export function resolveEntryCategories(
  entry: Pick<ConnectorCatalogEntry, "id" | "categories">,
  origin?: string | null,
): readonly string[] {
  if (Array.isArray(entry.categories) && entry.categories.length > 0) {
    return entry.categories;
  }
  if (isOfficialCatalogOrigin(origin)) {
    return defaultsById.get(entry.id) ?? [];
  }
  return [];
}

/**
 * Format a category slug for display using the bundled vocabulary labels.
 * Unknown valid future slugs render as their raw slug text.
 */
export function formatCategoryLabel(slug: string, language?: string): string {
  const labels = labelsBySlug.get(slug);
  if (!labels) return slug;
  const isZh = (language ?? "").toLowerCase().startsWith("zh");
  return isZh ? labels["zh-CN"] : labels.en;
}

/**
 * Collect distinct effective categories present across `entries`, ordered by
 * the official vocabulary first and lexicographically for unknown future slugs.
 */
export function collectAvailableCategories(
  entries: readonly Pick<ConnectorCatalogEntry, "id" | "categories">[],
  origin?: string | null,
): string[] {
  const present = new Set<string>();
  for (const entry of entries) {
    for (const slug of resolveEntryCategories(entry, origin)) {
      present.add(slug);
    }
  }
  return [...present].sort((left, right) => {
    const leftIdx = categoryOrder.get(left);
    const rightIdx = categoryOrder.get(right);
    if (leftIdx !== undefined && rightIdx !== undefined) return leftIdx - rightIdx;
    if (leftIdx !== undefined) return -1;
    if (rightIdx !== undefined) return 1;
    return left.localeCompare(right);
  });
}
