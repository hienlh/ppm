import { useSettingsStore } from "@/stores/settings-store";
import { useState, useEffect, useMemo, useRef, type ReactNode } from "react";
import { useMdContext, FILE_EXT_RE, GLOB_CHARS_RE } from "./markdown-context";
import { inlineCodePath } from "@/lib/local-path-detect";
import { LocalPathCode } from "./markdown-local-paths";
import { highlightToHtml, highlightSync, getActiveShikiTheme } from "@/theme/adapters/shiki-adapter";
import { copyToClipboard } from "@/lib/clipboard";
import { runInTerminal } from "@/lib/run-in-terminal";
import { isShellCodeBlock } from "@/lib/shell-block-detect";
import { sendToTerminalShown } from "@/lib/code-block-send-to-terminal";
import { CodeBlockRunOutput, useCodeBlockRun } from "./code-block-run-output";

/**
 * Shiki-highlighted HTML for a code block. Returns null while streaming or
 * before the async highlight resolves (caller renders raw code meanwhile).
 * Re-highlights on theme change (listens to the adapter's re-emit event).
 */
function useShikiHtml(code: string, lang: string | undefined, enabled: boolean): string | null {
  // Seed from the synchronous warm path so an already-highlightable block renders
  // at its final height on the FIRST paint — no null→async→grow reflow that jerks
  // the virtualized transcript on scroll. Falls back to the async effect when cold.
  const [html, setHtml] = useState<string | null>(() => (enabled ? highlightSync(code, lang) : null));

  useEffect(() => {
    if (!enabled) {
      setHtml(null);
      return;
    }
    let cancelled = false;
    let themeAtRequest = getActiveShikiTheme();
    const run = () => {
      themeAtRequest = getActiveShikiTheme();
      highlightToHtml(code, lang)
        .then((h) => { if (!cancelled) setHtml(h); })
        .catch(() => { if (!cancelled) setHtml(null); });
    };
    run();
    const onThemeChange = () => { void themeAtRequest; run(); };
    window.addEventListener("ppm:shiki-theme-change", onThemeChange);
    return () => {
      cancelled = true;
      window.removeEventListener("ppm:shiki-theme-change", onThemeChange);
    };
  }, [code, lang, enabled]);

  return html;
}

const MERMAID_KEYWORDS = /^(sequenceDiagram|flowchart|graph\s|classDiagram|stateDiagram|erDiagram|journey|gantt|pie|quadrantChart|requirementDiagram|gitGraph|mindmap|timeline|sankey|xychart|block-beta|packet-beta|architecture-beta|kanban)\b/;

let mermaidPromise: Promise<typeof import("mermaid")["default"]> | null = null;
function getMermaid() {
  if (!mermaidPromise) {
    mermaidPromise = import("mermaid").then((mod) => {
      // "strict": a diagram is text the AI wrote, and "loose" keeps `click … href "javascript:…"`
      // links live in the SVG, one click from running on PPM's origin. PPM wires no click handlers.
      mod.default.initialize({ startOnLoad: false, theme: "default", securityLevel: "strict", fontFamily: "ui-sans-serif, system-ui, sans-serif" });
      return mod.default;
    });
  }
  return mermaidPromise;
}

/** Extract plain text from a hast node tree */
function hastToText(node: any): string {
  if (!node) return "";
  if (node.type === "text") return node.value ?? "";
  if (node.children) return node.children.map(hastToText).join("");
  return "";
}

/** Pre — code block wrapper with mermaid detection, Shiki highlighting, action buttons */
export function MdPre({ children, node, ...rest }: any) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const { codeActions, projectName, isStreaming, assistantContent } = useMdContext();

  const codeNode = node?.children?.[0];
  const langClass = (codeNode?.properties?.className ?? []).find((c: string) => c.startsWith("language-"));
  const lang = langClass?.replace("language-", "");
  const text = hastToText(codeNode);

  // Mermaid detection. Not for Assistant content: diagrams render with HTML labels, and an
  // `<img>` in a label would load from anywhere, so the source is shown as code instead.
  if (!assistantContent && (lang === "mermaid" || (!lang && MERMAID_KEYWORDS.test(text.trim())))) {
    return <MermaidDiagram source={text.trim()} />;
  }

  const isBash = isShellCodeBlock(lang, text);
  const canRun = !minimalMode && isBash && !!projectName && !assistantContent && !isStreaming;
  // Types the command without running it, as TS main does, streaming or not.
  const canSend = sendToTerminalShown({ lang, text, minimalMode, projectName, assistantContent: !!assistantContent });

  // Highlight once the block is done streaming; render raw code until then to
  // avoid re-highlighting on every token (and Shiki being async).
  const shikiHtml = useShikiHtml(text, lang, !isStreaming);
  const blockRun = useCodeBlockRun(projectName);
  // Stable object: React 19 re-sets innerHTML whenever this prop's identity changes, which
  // would rebuild the highlighted subtree on every re-render of the surrounding message.
  const shikiProp = useMemo(() => (shikiHtml ? { __html: shikiHtml } : null), [shikiHtml]);

  return (
    <div className="relative group">
      {shikiProp
        ? <div className="shiki-block" dangerouslySetInnerHTML={shikiProp} />
        : <pre {...rest}>{children}</pre>}
      {codeActions && (
        <div className="code-actions absolute top-1 right-1 flex gap-1">
          <ActionBtn title="Copy" icon={<CopyIcon />} activeIcon={<CheckIcon />} onClick={() => void copyToClipboard(text)} />
          {canSend && (
            <ActionBtn title="Send to terminal" icon={<SendToTerminalIcon />} onClick={() => runInTerminal(text, projectName)} />
          )}
          {canRun && (
            <>
              <ActionBtn title="Run (output below)" icon={<PlayIcon />} onClick={() => void blockRun.run(text)} />
              <ActionBtn title="Run in terminal" icon={<TerminalIcon />} onClick={() => runInTerminal(text, projectName, { execute: true })} />
            </>
          )}
        </div>
      )}
      <CodeBlockRunOutput state={blockRun.state} projectName={projectName} onStop={blockRun.stop} onClose={blockRun.close} />
    </div>
  );
}

/** `path:line` or `path:start-end` — non-greedy + $ anchor binds to the LAST :digits (safe for Windows C:\...\f.ts:10) */
const LINE_REF_RE = /^(.+?):(\d+)(?:-(\d+))?$/;

/** A bare token is a clickable file path: no spaces, no glob chars, known extension */
function isClickableFilePath(s: string): boolean {
  return !!s && !s.includes(" ") && !GLOB_CHARS_RE.test(s) && FILE_EXT_RE.test(s);
}

/** Code — inline code with file clicking (incl. file:line refs); block code passes through */
export function MdCode({ className, children, node, ...rest }: any) {
  const { openFileOrSearch } = useMdContext();

  // Block code (fenced — carries a `language-*` class): MdPre owns rendering
  // (Shiki), so just pass through here.
  if (className) return <code className={className} {...rest}>{children}</code>;

  // Inline code — resolve a clickable file target: `path`, `path:line`, or `path:start-end`
  const text = String(children ?? "").trim();
  let clickPath: string | null = null;
  let line: { start: number; end?: number } | undefined;

  const lineMatch = text.match(LINE_REF_RE);
  if (lineMatch && isClickableFilePath(lineMatch[1]!)) {
    clickPath = lineMatch[1]!;
    line = { start: Number(lineMatch[2]), end: lineMatch[3] ? Number(lineMatch[3]) : undefined };
  } else if (isClickableFilePath(text)) {
    clickPath = text;
  }

  // A path that is not a code file by its name (`D:\tiktok\story`, `~/Projects`, `src/web/`,
  // `clips/cut.mp4`): clickable once the server has checked it exists and may be shown — a folder
  // opens the file browser. A code file's name keeps the older rule above: clickable at once,
  // with the palette as the fallback, so a reference streaming in is never a dead span.
  const quoted = clickPath ? null : inlineCodePath(text);
  if (quoted) return <LocalPathCode path={quoted.path} line={quoted.line} {...rest}>{children}</LocalPathCode>;

  if (clickPath) {
    const target = clickPath;
    return (
      <code
        onClick={() => openFileOrSearch(target, line)}
        style={{ cursor: "pointer", textDecoration: "underline", textDecorationStyle: "dotted" as const }}
        {...rest}
      >
        {children}
      </code>
    );
  }

  return <code {...rest}>{children}</code>;
}

/** Mermaid diagram renderer with click-to-expand */
function MermaidDiagram({ source }: { source: string }) {
  const { openDiagramOverlay } = useMdContext();
  const [svg, setSvg] = useState<string | null>(null);
  // Same identity rule as the Shiki block: a fresh `{ __html }` per render re-parses the SVG.
  const svgProp = useMemo(() => (svg ? { __html: svg } : null), [svg]);

  useEffect(() => {
    let cancelled = false;
    const id = `mermaid-${Math.random().toString(36).slice(2, 9)}`;
    getMermaid()
      .then(async (m) => {
        // Validate before rendering: render() injects an error "bomb" SVG into the
        // DOM on syntax errors, which leaks orphaned nodes. parse() never touches the DOM.
        const ok = await m.parse(source, { suppressErrors: true });
        if (!ok) throw new Error("invalid mermaid syntax");
        const { svg } = await m.render(id, source);
        if (!cancelled) setSvg(svg);
      })
      .catch(() => {
        // Defensively remove any orphaned mermaid render/error node left in the DOM
        document.getElementById(id)?.remove();
        document.getElementById(`d${id}`)?.remove();
      });
    return () => {
      cancelled = true;
    };
  }, [source]);

  if (!svg || !svgProp) return <pre><code>{source}</code></pre>;

  return (
    <div
      className="mermaid-diagram group relative cursor-pointer rounded-lg border border-border bg-white dark:bg-panel-2 p-3 overflow-x-auto my-2"
      onClick={() => openDiagramOverlay(svg)}
    >
      <div dangerouslySetInnerHTML={svgProp} />
      <div className="absolute top-2 right-2 flex items-center gap-1 px-2 py-1 rounded bg-black/60 text-white text-xs can-hover:opacity-0 can-hover:group-hover:opacity-100 transition-opacity pointer-events-none">
        Click to expand
      </div>
    </div>
  );
}

/** Reusable code-block action button with optional active state */
function ActionBtn({ title, icon, activeIcon, onClick }: { title: string; icon: ReactNode; activeIcon?: ReactNode; onClick: () => void }) {
  const [active, setActive] = useState(false);
  return (
    <button
      className="flex items-center justify-center size-6 rounded bg-surface-elevated/80 hover:bg-surface-elevated text-text-secondary hover:text-text-primary transition-colors border border-border/50"
      title={title}
      onClick={() => { onClick(); if (activeIcon) { setActive(true); setTimeout(() => setActive(false), 2000); } }}
    >
      {active && activeIcon ? activeIcon : icon}
    </button>
  );
}

const CopyIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <rect width="14" height="14" x="8" y="8" rx="2" ry="2" /><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" />
  </svg>
);

const CheckIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="20 6 9 17 4 12" />
  </svg>
);

const PlayIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <polygon points="6 4 20 12 6 20 6 4" />
  </svg>
);

/** A prompt with a cursor: typed, not run (Run in terminal has the plain prompt). */
const SendToTerminalIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="4 17 10 11 4 5" /><line x1="14" y1="7" x2="14" y2="19" />
  </svg>
);

const TerminalIcon = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="4 17 10 11 4 5" /><line x1="12" y1="19" x2="20" y2="19" />
  </svg>
);
