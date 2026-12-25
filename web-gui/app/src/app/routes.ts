import type { RouteKey } from "../runtime/types";

export interface BrowserRoute {
  route: RouteKey;
  agentId?: string;
  skillId?: string;
  templateId?: string;
  eventSeq?: number;
  sourceRef?: string;
  runtimeId?: string;
  fromAgentId?: string;
}

export function searchQueryForLocation(location: Pick<Location, "search">): Record<string, string | undefined> {
  const params = new URLSearchParams(location.search);
  return {
    q: params.get("q") ?? undefined,
    scope: params.get("scope") === "all" ? "all" : undefined,
  };
}

function eventSeqFromSearch(search: string): number | undefined {
  const raw = new URLSearchParams(search).get("event_seq");
  if (!raw) return undefined;
  const eventSeq = Number(raw);
  return Number.isInteger(eventSeq) && eventSeq > 0 ? eventSeq : undefined;
}

/** Exact route matching; the dashboard fallback is not a registered URL. */
export function matchBrowserRoute(location: Pick<Location, "pathname" | "search">): BrowserRoute | undefined {
  const path = location.pathname.replace(/\/+$/, "") || "/";

  if (path === "/") return { route: "dashboard" };
  if (path === "/device") return { route: "device" };
  if (path === "/files") return { route: "files" };
  if (path === "/search") return { route: "search" };
  if (path === "/skills") return { route: "skills" };
  const agentSkillMatch = path.match(/^\/agents\/([^/]+)\/skills\/([^/]+)$/);
  if (agentSkillMatch) {
    return {
      route: "skillDetail",
      agentId: safeDecodeURIComponent(agentSkillMatch[1]),
      skillId: safeDecodeURIComponent(agentSkillMatch[2]),
    };
  }
  const skillMatch = path.match(/^\/skills\/([^/]+)$/);
  if (skillMatch) {
    return {
      route: "skillDetail",
      skillId: safeDecodeURIComponent(skillMatch[1]),
    };
  }
  if (path === "/templates") return { route: "templates" };
  const templateMatch = path.match(/^\/templates\/([^/]+)$/);
  if (templateMatch) {
    return {
      route: "templateDetail",
      templateId: safeDecodeURIComponent(templateMatch[1]),
    };
  }
  if (path === "/connector-catalog") return { route: "connectorCatalog" };
  if (path === "/settings") return { route: "settings" };

  const agentMatch = path.match(/^\/agents\/([^/]+)(?:\/conversation)?$/);
  if (agentMatch) {
    return {
      route: "agent",
      agentId: safeDecodeURIComponent(agentMatch[1]),
      eventSeq: eventSeqFromSearch(location.search),
      sourceRef: new URLSearchParams(location.search).get("source_ref") || undefined,
      runtimeId: new URLSearchParams(location.search).get("runtime_id") || undefined,
      fromAgentId: new URLSearchParams(location.search).get("from") || undefined,
    };
  }

  return undefined;
}

/** True when only the browser default activation (modified click / middle click) should run. */
export function isPlainLeftClick(event: Pick<MouseEvent, "defaultPrevented" | "button" | "metaKey" | "ctrlKey" | "shiftKey" | "altKey">): boolean {
  return !event.defaultPrevented && event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey;
}

export function routeFromLocation(location: Pick<Location, "pathname" | "search">): BrowserRoute {
  return matchBrowserRoute(location) ?? { route: "dashboard" };
}

export function pathForRoute(route: RouteKey, agentId?: string, templateId?: string, query?: Record<string, string | number | undefined>, skillAgentId?: string): string {
  const queryString = query ? new URLSearchParams(Object.entries(query).flatMap(([key, value]) => (value == null ? [] : [[key, String(value)]]))).toString() : "";
  if (route === "device") return "/device";
  if (route === "files") return `/files${queryString ? `?${queryString}` : ""}`;
  if (route === "search") return `/search${queryString ? `?${queryString}` : ""}`;
  if (route === "skills") return "/skills";
  if (route === "skillDetail" && agentId) {
    return skillAgentId
      ? `/agents/${encodeURIComponent(skillAgentId)}/skills/${encodeURIComponent(agentId)}`
      : `/skills/${encodeURIComponent(agentId)}`;
  }
  if (route === "templates") return "/templates";
  if (route === "templateDetail" && templateId) return `/templates/${encodeURIComponent(templateId)}`;
  if (route === "connectorCatalog") return "/connector-catalog";
  if (route === "settings") return `/settings${queryString ? `?${queryString}` : ""}`;
  if (route === "agent" && agentId) return `/agents/${encodeURIComponent(agentId)}/conversation${queryString ? `?${queryString}` : ""}`;
  return "/";
}

export function pushBrowserRoute(route: RouteKey, agentId?: string, templateId?: string, query?: Record<string, string | number | undefined>, skillAgentId?: string): void {
  const nextPath = pathForRoute(route, agentId, templateId, query, skillAgentId);
  if (`${window.location.pathname}${window.location.search}` === nextPath) return;
  window.history.pushState(null, "", nextPath);
}

export function replaceBrowserRoute(route: RouteKey, agentId?: string, templateId?: string, query?: Record<string, string | number | undefined>, skillAgentId?: string): void {
  const nextPath = pathForRoute(route, agentId, templateId, query, skillAgentId);
  if (`${window.location.pathname}${window.location.search}` === nextPath) return;
  window.history.replaceState(null, "", nextPath);
}

function safeDecodeURIComponent(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}
