// Generate navigation from the same frontmatter and ordering as directory indexes,
// with concise sidebar titles and logical workflow subgroups for large sections.
import { readFile, readdir, writeFile } from "node:fs/promises";
import matter from "gray-matter";

const root = new URL("./dist/content/", import.meta.url);
const sections = [
  ["getting-started", "Getting started", "开始使用"],
  ["concepts", "Core concepts", "核心概念"],
  ["guides", "Task guides", "任务指南"],
  ["reference", "Reference", "配置与参考"],
];

const SHORT_TITLES = {
  en: {
    "/getting-started/": "Overview & quickstart",
    "/concepts/": "Overview",
    "/guides/": "All guides",
    "/reference/": "Overview",
    "/guides/customize-agent": "Customize roles & permissions",
    "/guides/use-skills": "Install & verify skills",
    "/guides/work-with-workspaces": "Workspaces & Git worktrees",
    "/guides/run-always-on-local-assistant": "Always-on local AI assistant",
    "/guides/run-at-boot-systemd-launchd": "Auto-start on reboot (systemd/launchd)",
    "/guides/run-long-lived-task": "Run long-lived tasks",
    "/guides/delegate-work": "Delegate work to subagents",
    "/guides/build-agent-ecosystem-researcher": "Multi-repo ecosystem researcher",
    "/guides/build-research-steward": "Traceable research briefs",
    "/guides/build-docs-steward": "Build a Docs Steward",
    "/guides/build-code-reviewer": "Build a PR Code Reviewer",
    "/guides/organize-agent-skills-and-roles": "Isolate skills across roles",
    "/guides/run-github-task": "Solve GitHub issues & PRs",
    "/guides/connect-mcp-event-sources": "Connect MCP event sources & tools",
    "/guides/develop-agentinbox-plugin": "Build an AgentInbox plugin",
    "/guides/connect-http-connectors": "Connect HTTP API connectors",
    "/guides/connect-external-events": "Connect external webhooks",
    "/guides/connect-event-inbox": "Receive your first event",
    "/guides/schedule-agent-work": "Schedule recurring checks",
    "/guides/configure-models": "Configure & switch models",
    "/guides/run-offline-private-agent": "Offline & private environments",
    "/guides/manage-agent-memory": "Manage agent memory",
    "/guides/google-workspace-oidc-authentication": "OIDC with Google Workspace",
    "/guides/gitlab-ce-oidc-authentication": "OIDC with GitLab CE",
    "/guides/keycloak-oidc-authentication": "OIDC with Keycloak",
    "/guides/casdoor-oidc-authentication": "OIDC with Casdoor",
    "/guides/glitchtip-error-alerts": "Wake on GlitchTip alerts",
    "/guides/changedetection-webhook-setup": "Wake on web page changes",
    "/guides/searxng-websearch-provider": "Self-hosted SearXNG search",
    "/guides/host-local-apps": "Build & host Local Apps",
    "/guides/observe-agent-work": "Observe & verify progress",
    "/guides/troubleshooting": "Troubleshoot stuck tasks",
  },
  "zh-CN": {
    "/zh-CN/getting-started/": "概览与快速开始",
    "/zh-CN/concepts/": "概念总览",
    "/zh-CN/guides/": "全部指南",
    "/zh-CN/reference/": "参考总览",
    "/zh-CN/guides/create-agent": "从模板创建首个 Agent",
    "/zh-CN/guides/customize-agent": "定制角色与权限边界",
    "/zh-CN/guides/use-skills": "发现、启用与验证技能",
    "/zh-CN/guides/work-with-workspaces": "工作区与 Git Worktree",
    "/zh-CN/guides/run-always-on-local-assistant": "在电脑上运行常驻 AI 助手",
    "/zh-CN/guides/run-at-boot-systemd-launchd": "开机自启守护 (systemd/launchd)",
    "/zh-CN/guides/run-long-lived-task": "长周期任务与跨会话恢复",
    "/zh-CN/guides/delegate-work": "委派子 Agent 并验收",
    "/zh-CN/guides/build-agent-ecosystem-researcher": "多仓库生态调研员",
    "/zh-CN/guides/build-research-steward": "可溯源调研与决策简报",
    "/zh-CN/guides/build-docs-steward": "搭建本地 Docs Steward",
    "/zh-CN/guides/build-code-reviewer": "搭建持续跟进 PR 的 Reviewer",
    "/zh-CN/guides/organize-agent-skills-and-roles": "按角色隔离 Agent 技能",
    "/zh-CN/guides/run-github-task": "处理 GitHub Issue 与 PR",
    "/zh-CN/guides/connect-mcp-event-sources": "接入 MCP 事件源与工具",
    "/zh-CN/guides/develop-agentinbox-plugin": "开发 AgentInbox 插件",
    "/zh-CN/guides/connect-http-connectors": "接入 HTTP API 连接器",
    "/zh-CN/guides/connect-external-events": "配置外部 Webhook 事件",
    "/zh-CN/guides/connect-event-inbox": "接收第一个事件",
    "/zh-CN/guides/schedule-agent-work": "定时巡检与周期任务",
    "/zh-CN/guides/configure-models": "配置与切换大模型",
    "/zh-CN/guides/run-offline-private-agent": "离线与自托管私有部署",
    "/zh-CN/guides/manage-agent-memory": "管理与核验 Agent 记忆",
    "/zh-CN/guides/google-workspace-oidc-authentication": "Google Workspace OIDC",
    "/zh-CN/guides/gitlab-ce-oidc-authentication": "自托管 GitLab CE OIDC",
    "/zh-CN/guides/keycloak-oidc-authentication": "自托管 Keycloak OIDC",
    "/zh-CN/guides/casdoor-oidc-authentication": "自托管 Casdoor OIDC",
    "/zh-CN/guides/changedetection-webhook-setup": "网页变更唤醒 (changedetection)",
    "/zh-CN/guides/glitchtip-error-alerts": "错误告警唤醒 (GlitchTip)",
    "/zh-CN/guides/searxng-websearch-provider": "自托管 SearXNG 搜索后端",
    "/zh-CN/guides/host-local-apps": "搭建与托管 Local App",
    "/zh-CN/guides/observe-agent-work": "观察、追踪与验收进展",
    "/zh-CN/guides/troubleshooting": "排查卡住或无响应任务",
  },
};

const GUIDE_SUBGROUPS = [
  {
    en: "Create & customize agents",
    zh: "创建和定制 Agent",
    slugs: [
      "create-agent",
      "customize-agent",
      "create-agent-template",
      "use-skills",
      "write-skill",
    ],
  },
  {
    en: "Ongoing work & automation",
    zh: "持续工作与自动化",
    slugs: [
      "run-always-on-local-assistant",
      "run-long-lived-task",
      "schedule-agent-work",
      "automate-over-http",
    ],
  },
  {
    en: "Multi-agent collaboration",
    zh: "多 Agent 协作",
    slugs: [
      "delegate-work",
      "organize-agent-skills-and-roles",
    ],
  },
  {
    en: "Connectors & integrations",
    zh: "连接器与集成",
    slugs: [
      "connect-event-inbox",
      "connect-mcp-event-sources",
      "connect-http-connectors",
      "develop-agentinbox-plugin",
      "connect-external-events",
      "glitchtip-error-alerts",
      "changedetection-webhook-setup",
    ],
  },
  {
    en: "Workspaces & development",
    zh: "工作区与开发工作流",
    slugs: [
      "work-with-workspaces",
      "run-github-task",
      "build-code-reviewer",
      "build-docs-steward",
      "host-local-apps",
    ],
  },
  {
    en: "Research & web tools",
    zh: "调研与网页工具",
    slugs: [
      "build-research-steward",
      "build-agent-ecosystem-researcher",
      "use-web-tools",
      "searxng-websearch-provider",
    ],
  },
  {
    en: "Models, memory & images",
    zh: "模型、记忆与图像",
    slugs: [
      "configure-models",
      "configure-decision-subsystem",
      "manage-agent-memory",
      "generate-image",
      "inspect-image",
    ],
  },
  {
    en: "Clients & remote access",
    zh: "客户端与远程访问",
    slugs: [
      "use-web-gui",
      "use-web-gui-conversation",
      "use-web-gui-files",
      "use-web-gui-skills",
      "use-web-gui-settings",
      "use-web-gui-diagnostics",
      "use-remote-cli",
      "call-holon-from-agents",
      "connect-remote-runtime",
      "connect-ios-client",
      "connect-android-client",
    ],
  },
  {
    en: "Deployment & team access",
    zh: "部署与团队管理",
    slugs: [
      "run-at-boot-systemd-launchd",
      "run-offline-private-agent",
      "share-with-your-team",
      "configure-oidc-authentication",
      "google-workspace-oidc-authentication",
      "gitlab-ce-oidc-authentication",
      "keycloak-oidc-authentication",
      "casdoor-oidc-authentication",
    ],
  },
  {
    en: "Operations & troubleshooting",
    zh: "运维与故障排查",
    slugs: [
      "observe-agent-work",
      "troubleshooting",
      "configure-observability",
    ],
  },
];

const REFERENCE_SUBGROUPS = [
  {
    en: "CLI & configuration",
    zh: "CLI 与配置",
    slugs: new Set([
      "cli",
      "cli-agents",
      "cli-tasks",
      "cli-workspace",
      "cli-connectors",
      "cli-runtime",
      "cli-models",
      "cli-contract-inventory",
      "cli-stability-policy",
      "cli-exit-codes",
      "configuration",
      "configuration-models",
      "configuration-credentials",
      "configuration-security",
      "configuration-connectors",
      "configuration-runtime",
      "configuration-agents",
      "tui",
    ]),
  },
  {
    en: "Control plane & schemas",
    zh: "控制平面与契约清单",
    slugs: new Set([
      "http-control-plane",
      "http-control-plane-agents",
      "http-control-plane-messages",
      "http-control-plane-tasks",
      "http-control-plane-inbox",
      "http-control-plane-connectors",
      "http-control-plane-workspace",
      "http-control-plane-runtime",
      "api-contract-inventory",
      "model-tool-schema-inventory",
      "runtime-status-enum-inventory",
      "full-status-deprecation",
    ]),
  },
  {
    en: "Runtime & built-in tools",
    zh: "运行时对象与内置工具",
    slugs: new Set([
      "workspaces",
      "agent-templates",
      "skills",
      "work-items",
      "events-and-timers",
      "local-apps",
      "models",
      "web-tools",
      "view-image",
      "image-generation",
      "observability",
    ]),
  },
];

function resolveSubgroup(section, slug, locale) {
  const table = section === "guides" ? GUIDE_SUBGROUPS : section === "reference" ? REFERENCE_SUBGROUPS : null;
  if (!table || !slug) return { subgroup: undefined, subgroupOrder: 0 };
  const idx = table.findIndex((g) => section === "guides" ? g.slugs.includes(slug) : g.slugs.has(slug));
  if (idx === -1) return { subgroup: locale === "zh-CN" ? "更多" : "More", subgroupOrder: 99 };
  return { subgroup: locale === "zh-CN" ? table[idx].zh : table[idx].en, subgroupOrder: idx + 1 };
}

const guideOrder = GUIDE_SUBGROUPS.flatMap(group => group.slugs);
const navigation = {};
for (const locale of ["en", "zh-CN"]) {
  const prefix = locale === "en" ? "" : "zh-CN/";
  navigation[locale] = [];
  for (const [section, en, zh] of sections) {
    const directory = `${prefix}${section}/`;
    const pages = [];
    for (const name of await readdir(new URL(directory, root))) {
      if (!name.endsWith(".md")) continue;
      const { data } = matter(await readFile(new URL(directory + name, root), "utf8"));
      if (data.draft) continue;
      if (typeof data.title !== "string" || !data.title.trim()) {
        throw new Error(`${directory}${name}: navigation needs a title`);
      }
      const overview = name === "README.md";
      const slug = overview ? "" : name.slice(0, -3);
      const href = `/${directory}${slug}`;
      const navTitle = (typeof data.navTitle === "string" && data.navTitle.trim())
        || SHORT_TITLES[locale]?.[href]
        || data.title.trim();
      const { subgroup, subgroupOrder } = overview
        ? { subgroup: undefined, subgroupOrder: 0 }
        : resolveSubgroup(section, slug, locale);
      pages.push({
        title: navTitle,
        href,
        subgroup,
        subgroupOrder,
        order: section === "guides" ? guideOrder.indexOf(slug)
          : typeof data.order === "number" ? data.order : Number.MAX_SAFE_INTEGER,
        overview,
      });
    }
    if (section === "guides") {
      const remaining = new Set(pages.filter(p => !p.overview).map(p => p.href));
      for (const slug of guideOrder) {
        if (!remaining.delete(`/${directory}${slug}`)) {
          throw new Error(`${directory}${slug}: missing guide or duplicate grouping`);
        }
      }
      if (remaining.size) throw new Error(`Ungrouped guides: ${[...remaining].join(", ")}`);
    }
    pages.sort((a, b) => Number(b.overview) - Number(a.overview)
      || a.subgroupOrder - b.subgroupOrder
      || a.order - b.order
      || a.title.localeCompare(b.title, locale));
    navigation[locale].push({
      label: locale === "en" ? en : zh,
      pages: pages.map(({ title, href, subgroup }) => (subgroup ? { title, href, subgroup } : { title, href })),
    });
  }
}
await writeFile(new URL("assets/docs-navigation.json", root), JSON.stringify(navigation));
console.log("Built documentation navigation for en and zh-CN.");
