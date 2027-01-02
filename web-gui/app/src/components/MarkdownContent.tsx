import ReactMarkdown, { type Components } from "react-markdown";
import { createContext, useContext, memo, useEffect, useState, useMemo, useRef, useId, type AnchorHTMLAttributes, type ImgHTMLAttributes, type ReactNode } from "react";

import { useRuntimeStore } from "../runtime/runtime-store";
import type { RuntimeCitation, WorkspaceFileLocation, ResolvedFileLocation } from "../runtime/types";
import { collectMarkdownReferences, remarkFileReferences } from "./file-references/markdown";
import { useFileIdentity, useReferences } from "./file-references/use-references";
import { filePreviewUrl, parseCodeLineFragment, type FileTarget } from "./file-references/references";
import { normalizeTexDelimiters, rehypeHolonKatex, remarkHolonMath } from "./markdown-math";
import { remarkHolonGfm } from "./remark-holon-gfm";
import { AgentMention, remarkAgentMentions } from "./agent-mentions";

interface MarkdownContentProps {
  text: string;
  citations?: RuntimeCitation[];
  compact?: boolean;
  baseFile?: ResolvedFileLocation;
  fragment?: string;
  onFragmentChange?: (fragment: string) => void;
  onOpenFile?: (target: FileTarget) => void;
}

export type WorkspaceImageRef = WorkspaceFileLocation;

export function parseWorkspaceImageRef(src: string | undefined): WorkspaceImageRef | undefined {
  if (!src?.startsWith("workspace://")) return undefined;
  const value = src.slice("workspace://".length);
  const pathStart = value.indexOf("/");
  if (pathStart <= 0) return undefined;

  const workspaceId = value.slice(0, pathStart);
  const remainder = value.slice(pathStart + 1).split("#", 1)[0];
  const queryStart = remainder.indexOf("?");
  const rawPath = queryStart >= 0 ? remainder.slice(0, queryStart) : remainder;
  if (!workspaceId || !rawPath) return undefined;

  // Opaque execution-root token from `?root=`; percent-decode leniently the
  // same way the runtime-side parser does.
  let executionRootId: string | undefined;
  if (queryStart >= 0) {
    for (const pair of remainder.slice(queryStart + 1).split("&")) {
      const eq = pair.indexOf("=");
      if (
        eq <= 0 ||
        pair.slice(0, eq) !== "root" ||
        !pair.slice(eq + 1) ||
        executionRootId !== undefined
      ) {
        return undefined;
      }
      try {
        executionRootId = decodeURIComponent(pair.slice(eq + 1));
      } catch {
        return undefined;
      }
    }
  }

  try {
    const path = rawPath
      .split("/")
      .filter(Boolean)
      .map((part) => {
        const decoded = decodeURIComponent(part);
        if (decoded === "..") throw new Error("workspace image path escapes workspace");
        return decoded;
      })
      .join("/");
    if (!path) return undefined;
    return executionRootId ? { workspaceId, path, executionRootId } : { workspaceId, path };
  } catch {
    return undefined;
  }
}

interface WorkspaceImageProps extends Omit<ImgHTMLAttributes<HTMLImageElement>, "src"> {
  workspaceId: string;
  path: string;
  executionRootId?: string;
}

export function WorkspaceImage({
  workspaceId,
  path,
  executionRootId,
  alt,
  ...props
}: WorkspaceImageProps) {
  const fetchWorkspaceFileBlob = useRuntimeStore((s) => s.fetchWorkspaceFileBlob);
  const scope = useFileIdentity();
  const identity = JSON.stringify([scope, workspaceId, executionRootId, path]);
  const [loaded, setLoaded] = useState<{ identity: string; url: string }>();
  const objectUrl = loaded?.identity === identity ? loaded.url : undefined;
  const [attempt, setAttempt] = useState(0);
  const [failure, setFailure] = useState<{ identity: string; message: string }>();
  const error = failure?.identity === identity ? failure.message : undefined;

  useEffect(() => {
    let cancelled = false;
    let createdUrl: string | undefined;
    setLoaded(undefined);
    setFailure(undefined);

    void fetchWorkspaceFileBlob({ workspaceId, path, executionRootId })
      .then((blob) => {
        const nextUrl = URL.createObjectURL(blob);
        if (cancelled) {
          URL.revokeObjectURL(nextUrl);
          return;
        }
        createdUrl = nextUrl;
        setLoaded({ identity, url: nextUrl });
      })
      .catch((err) => {
        if (!cancelled) setFailure({ identity, message: err instanceof Error ? err.message : String(err) });
      });

    return () => {
      cancelled = true;
      if (createdUrl) URL.revokeObjectURL(createdUrl);
    };
  }, [fetchWorkspaceFileBlob, workspaceId, path, executionRootId, identity, attempt]);

  if (error) {
    return (
      <span className="workspace-image-error" title={error}>
        {alt ?? path}: {error} <button type="button" onClick={(event) => { event.preventDefault(); event.stopPropagation(); setAttempt((value) => value + 1); }}>Retry</button>
      </span>
    );
  }
  if (!objectUrl) {
    return <span className="workspace-image-loading">{alt ?? path} — Loading image…</span>;
  }
  return (
    <span className="workspace-image-frame">
      <img
        {...props}
        src={objectUrl}
        alt={alt ?? path}
        onError={() => setFailure({ identity, message: "Image could not be decoded" })}
      />
    </span>
  );
}

export function stripOpenAiCitationSentinels(text: string): string {
  const start = "\uE200cite\uE202";
  let visible = "";
  let remaining = text;
  while (true) {
    const markerStart = remaining.indexOf(start);
    if (markerStart < 0) break;
    visible += remaining.slice(0, markerStart);
    const markerBody = remaining.slice(markerStart + start.length);
    const markerEnd = markerBody.indexOf("\uE201");
    if (markerEnd >= 0) {
      remaining = markerBody.slice(markerEnd + 1);
      continue;
    }
    const tokenEnd = markerBody.search(/\s|[^A-Za-z0-9_,.:\-\uE202]/);
    remaining = tokenEnd < 0 ? "" : markerBody.slice(tokenEnd);
  }
  return `${visible}${remaining}`.replace(/[\uE200\uE201\uE202]/g, "");
}

export function safeCitation(citation: RuntimeCitation): RuntimeCitation | undefined {
  try {
    const parsed = new URL(citation.url);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return undefined;
    const title = citation.title?.trim();
    return { url: parsed.toString(), title: title || parsed.hostname || parsed.toString() };
  } catch {
    return undefined;
  }
}

type RenderReference = (key: string, children: ReactNode, image?: boolean, alt?: string, linkProps?: AnchorHTMLAttributes<HTMLAnchorElement>, imageProps?: ImgHTMLAttributes<HTMLImageElement>) => ReactNode;
const MarkdownReferenceContext = createContext<RenderReference | undefined>(undefined);

// Keep element types stable while resolver results and callbacks change.
// Inline component definitions remount loaded images on every preview render.
const markdownComponents: Components = {
  a: function MarkdownLink({ children, href, node, ...props }) {
    const renderReference = useContext(MarkdownReferenceContext);
    const candidate = node?.properties["data-agent-mention"];
    if (typeof candidate === "string") return <AgentMention candidate={candidate} />;
    const key = node?.properties["data-file-reference"];
    if (typeof key === "string" && renderReference) return renderReference(key, children, false, undefined, props);
    return <a {...props} href={href} rel="noopener noreferrer" target="_blank">{children}</a>;
  },
  img: function MarkdownImage({ src, alt, node, ...props }) {
    const renderReference = useContext(MarkdownReferenceContext);
    const key = node?.properties["data-file-reference"];
    if (typeof key === "string" && renderReference) return renderReference(key, alt || "Image", true, alt, undefined, props);
    return src ? <img {...props} src={src} alt={alt ?? ""} /> : <span>{alt || "Image"} — Unsupported image URL</span>;
  },
};

function MarkdownContentView({ text, citations, compact = false, baseFile, fragment, onFragmentChange, onOpenFile }: MarkdownContentProps) {
  const baseKey = JSON.stringify(baseFile);
  const base = useMemo(() => baseFile, [baseKey]);
  const visibleText = useMemo(() => normalizeTexDelimiters(stripOpenAiCitationSentinels(text)), [text]);
  const references = useMemo(() => collectMarkdownReferences(visibleText, base), [visibleText, base]);
  const { results } = useReferences(references);
  const prefix = `${useId()}-`;
  const container = useRef<HTMLDivElement>(null);
  const [fragmentError, setFragmentError] = useState<string>();
  const scrollToFragment = (name: string) => {
    const heading = [...(container.current?.querySelectorAll<HTMLElement>("[data-heading-slug]") ?? [])].find((node) => node.dataset.headingSlug === name);
    if (heading) { heading.scrollIntoView({ block: "start" }); setFragmentError(undefined); }
    else setFragmentError(`Section “${name}” was not found in this document`);
  };
  useEffect(() => {
    setFragmentError(undefined);
    if (fragment && !parseCodeLineFragment(fragment)) scrollToFragment(fragment);
  }, [fragment, visibleText, baseKey]);
  const openFile = onOpenFile ?? ((target: FileTarget) => {
    const store = useRuntimeStore.getState();
    store.openResolvedFile(store.selectedAgentId, target);
  });
  const renderReference: RenderReference = (key, children, image = false, alt, linkProps, imageProps) => {
    const reference = references.get(key);
    const entry = reference?.value;
    if (!entry) return children;
    if (entry.kind === "anchor") return <a {...linkProps} href={`#${prefix}${entry.fragment}`} onClick={(event) => { event.preventDefault(); scrollToFragment(entry.fragment); onFragmentChange?.(entry.fragment); }}>{children}</a>;
    if (entry.kind === "web") return children;
    const result = results.get(key);
    if (entry.kind === "error") return <span title={entry.message}>{reference?.raw}</span>;
    if (result?.status === "unresolved") {
      // Non-workspace host paths (e.g. /Applications/Docker.app) degrade quietly
      // without exposing internal resolver reason codes in user-facing tooltips.
      if (result.reason === "invalid_reference") {
        return <span className="file-reference-unresolved" title={result.message || result.reason}>{reference?.raw}</span>;
      }
      const detail = result.reason && result.reason !== result.message ? `${result.reason}: ${result.message}` : result.message;
      return <span className="file-reference-unresolved" title={detail}>{reference?.raw}</span>;
    }
    if (entry.kind !== "file" || result?.status !== "resolved") return <span className="file-reference-pending" title="Resolving file…">{children}</span>;
    const target = { ...result.location, fragment: entry.fragment };
    if (image) return <WorkspaceImage {...imageProps} workspaceId={target.workspaceId} executionRootId={target.executionRootId} path={target.path} alt={alt} />;
    return <a {...linkProps} href={filePreviewUrl(target, target.fragment)} onClick={(event) => {
      if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
      event.preventDefault(); openFile(target);
    }}>{children}</a>;
  };
  const safeCitations = Array.from(
    new Map(
      (citations ?? [])
        .map(safeCitation)
        .filter((citation): citation is RuntimeCitation => Boolean(citation))
        .map((citation) => [citation.url, citation]),
    ).values(),
  );
  return (
    <div ref={container} className={`markdown-content${compact ? " compact" : ""}`}>
      {fragmentError ? <p role="status" className="inspector-muted">{fragmentError}</p> : null}
      <MarkdownReferenceContext.Provider value={renderReference}>
        <ReactMarkdown
          remarkPlugins={[remarkHolonGfm, [remarkFileReferences, { base, prefix }], remarkHolonMath,
            ...(visibleText.includes("@agent:") ? [remarkAgentMentions] : [])]}
          rehypePlugins={[rehypeHolonKatex]}
          components={markdownComponents}
        >
          {visibleText}
        </ReactMarkdown>
      </MarkdownReferenceContext.Provider>
      {safeCitations.length > 0 ? (
        <section className="markdown-sources" aria-label="Sources">
          <strong>Sources</strong>
          <ol>
            {safeCitations.map((citation) => (
              <li key={citation.url}>
                <a href={citation.url} rel="noreferrer noopener" target="_blank">
                  {citation.title}
                </a>
              </li>
            ))}
          </ol>
        </section>
      ) : null}
    </div>
  );
}

export const MarkdownContent = memo(MarkdownContentView);
