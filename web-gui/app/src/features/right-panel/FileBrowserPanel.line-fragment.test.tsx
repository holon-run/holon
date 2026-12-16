// @vitest-environment happy-dom
import { act, type ComponentProps, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { WorkspaceDirectoryListing, WorkspaceFileContent, WorkspaceFileLocation } from "../../runtime/types";

interface MockHighlighter {
  codeToHtml: (content: string) => string;
}

const mocks = vi.hoisted(() => ({
  browse: vi.fn<(location: WorkspaceFileLocation) => Promise<WorkspaceDirectoryListing>>(),
  read: vi.fn<(location: WorkspaceFileLocation) => Promise<WorkspaceFileContent>>(),
  createHighlighter: vi.fn<() => Promise<MockHighlighter>>(),
}));

vi.mock("shiki", () => ({ createHighlighter: mocks.createHighlighter }));
vi.mock("../../runtime/runtime-store", async () => {
  const { create } = await import("zustand");
  return {
    getRuntimeConnectionConfig: () => ({ mode: "local" }),
    useRuntimeStore: create(() => ({
      browseWorkspaceDir: mocks.browse,
      readWorkspaceFile: mocks.read,
      workspaceFileUrl: () => "/file",
    })),
  };
});
vi.mock("../../runtime/client", () => ({
  createRuntimeClient: () => ({ desktopCapabilities: async () => ({ reveal_in_finder: false }) }),
  resolveRuntimeApiBase: () => "",
}));
vi.mock("../../components/ClipboardProvider", () => ({ useCopyText: () => vi.fn() }));
vi.mock("../../components/file-references/use-references", () => ({ useFileIdentity: () => "runtime-identity" }));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string, options?: { defaultValue?: string }) => options?.defaultValue ?? key }),
}));
vi.mock("./FileBrowserPopover", () => ({
  FileBrowserPopover: ({ children }: { children: ReactNode }) => <div>{children}</div>,
}));
vi.mock("../../components/MarkdownContent", () => ({
  MarkdownContent: ({ text }: { text: string }) => <p>{text}</p>,
  WorkspaceImage: () => null,
}));

const source = ["line one", "line two", "line three", "line four", "line five"].join("\n");

function fileContent(target: WorkspaceFileLocation, text: string): WorkspaceFileContent {
  return {
    ...target, executionRootId: "root-a", absolutePath: `/root/${target.path}`,
    rootKind: "worktree", kind: "file", type: "file", mimeType: "text/plain",
    size: text.length, truncated: false, content: text,
  };
}

function plainShiki(content: string): string {
  const lines = content.split("\n").map((line) => `<span class="line">${line}</span>`).join("\n");
  return `<pre class="shiki"><code>${lines}</code></pre>`;
}

describe("FileBrowserPanel code line fragments", () => {
  let Panel: typeof import("./FileBrowserPanel").FileBrowserPanel;
  let host: HTMLDivElement;
  let root: Root | null;
  let props: ComponentProps<typeof Panel>;

  beforeEach(async () => {
    vi.resetModules();
    Panel = (await import("./FileBrowserPanel")).FileBrowserPanel;
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
    mocks.createHighlighter.mockReset().mockImplementation(async () => ({ codeToHtml: plainShiki }));
    mocks.browse.mockReset().mockImplementation(async (target) => ({
      ...target, executionRootId: "root-a", absolutePath: "/root/src",
      rootKind: "worktree", kind: "directory", type: "directory",
      entries: [{ name: "sample.ts", type: "file" as const, size: source.length, mimeType: "text/plain" }],
    }));
    mocks.read.mockReset().mockImplementation(async (target) => fileContent(target, source));
    props = {
      workspaceId: "ws-a", executionRootId: "root-a", initialFilePath: "src/sample.ts",
    };
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    const mounted = root;
    root = null;
    await act(async () => mounted?.unmount());
    host.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  async function render(overrides: Partial<typeof props> = {}) {
    props = { ...props, ...overrides };
    await act(async () => root!.render(<Panel {...props} />));
  }

  function highlightedLineIndexes() {
    return [...host.querySelectorAll(".file-browser-code .shiki .line")].flatMap((line, index) =>
      line.classList.contains("file-browser-line-highlight") ? [index + 1] : []);
  }

  it("highlights and survives the async shiki swap for Lx-Ly fragments", async () => {
    let resolveHighlighter!: (highlighter: MockHighlighter) => void;
    mocks.createHighlighter.mockImplementationOnce(
      () => new Promise<MockHighlighter>((resolve) => { resolveHighlighter = resolve; }),
    );
    await render({ initialFragment: "L2-L4" });

    // The plain fallback already shows the highlight before shiki finishes.
    expect(host.querySelector(".file-browser-code .file-browser-plain")).not.toBeNull();
    expect(highlightedLineIndexes()).toEqual([2, 3, 4]);

    await act(async () => resolveHighlighter({ codeToHtml: plainShiki }));
    expect(host.querySelector(".file-browser-code pre.shiki:not(.file-browser-plain)")).not.toBeNull();
    expect(highlightedLineIndexes()).toEqual([2, 3, 4]);
  });

  it("opens the file normally when line numbers are out of range or not line syntax", async () => {
    await render({ initialFragment: "L99-L120" });
    expect(host.querySelector(".file-browser-code .shiki")).not.toBeNull();
    expect(host.textContent).toContain("line one");
    expect(highlightedLineIndexes()).toEqual([]);
    expect(host.querySelector("[role='alert']")).toBeNull();

    await render({ initialFragment: "section-heading" });
    expect(host.querySelector(".file-browser-code .shiki")).not.toBeNull();
    expect(host.textContent).toContain("line one");
    expect(highlightedLineIndexes()).toEqual([]);
  });
});
