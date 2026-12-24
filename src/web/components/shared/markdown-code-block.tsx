import { useSettingsStore } from "@/stores/settings-store";
import { useState, useEffect, useMemo, type ReactNode } from "react";
import { useMdContext, FILE_EXT_RE, GLOB_CHARS_RE } from "./markdown-context";
import { inlineCodePath } from "@/lib/local-path-detect";
import { LocalPathCode } from "./markdown-local-paths";
import { isShellCodeBlock } from "@/lib/shell-block-detect";
import { sendToTerminalShown } from "@/lib/code-block-send-to-terminal";
import { fenceClosed } from "@/lib/code-block-info";
import { CodeBlock } from "./code-block";
import { useShikiHtml } from "./use-shiki-html";
import { themedSource } from "@/lib/mermaid-chat-theme";
import { THEME_CHANGE_EVENT } from "@/theme/apply-theme";
import { GitBranch, Maximize2 } from "@/lib/icons";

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

/**
 * Pre: the one place a fenced block's drawing is chosen. A Mermaid diagram, the chat's block with
 * its header bar (wherever code actions are on), or the plain block every other Markdown view draws.
 */
export function MdPre({ children, node, ...rest }: any) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const { codeActions, projectName, isStreaming, assistantContent, source } = useMdContext();

  const codeNode = node?.children?.[0];
  const langClass = (codeNode?.properties?.className ?? []).find((c: string) => c.startsWith("language-"));
  const lang = langClass?.replace("language-", "");
  const text = hastToText(codeNode);

  // Mermaid detection. Not for Assistant content: diagrams render with HTML labels, and an
  // `<img>` in a label would load from anywhere, so the source is shown as code instead.
  if (!assistantContent && (lang === "mermaid" || (!lang && MERMAID_KEYWORDS.test(text.trim())))) {
    return <MermaidDiagram source={text.trim()} />;
  }

  if (!codeActions) {
    return <PlainCodeBlock text={text} lang={lang} streaming={isStreaming} preProps={rest}>{children}</PlainCodeBlock>;
  }

  const isBash = isShellCodeBlock(lang, text);
  const canRun = !minimalMode && isBash && !!projectName && !assistantContent && !isStreaming;
  // Types the command without running it, as TS main does, streaming or not.
  const canSend = sendToTerminalShown({ lang, text, minimalMode, projectName, assistantContent: !!assistantContent });

  // Only a block still being written waits for its colours: one with its closing fence, or with
  // anything after it, is done however long the rest of the reply takes.
  const start = node?.position?.start?.offset;
  const end = node?.position?.end?.offset;
  const streaming = isStreaming && !(typeof start === "number" && typeof end === "number"
    && (fenceClosed(source.slice(start, end)) || end < source.trimEnd().length));

  return <CodeBlock code={text} info={lang} streaming={streaming} canRun={canRun} canSend={canSend} />;
}

/** Outside a chat's code actions: highlighted once the text is no longer streaming. */
function PlainCodeBlock({ text, lang, streaming, preProps, children }: {
  text: string; lang: string | undefined; streaming: boolean; preProps: object; children: ReactNode;
}) {
  const shikiHtml = useShikiHtml(text, lang, !streaming);
  // Stable object: React 19 re-sets innerHTML whenever this prop's identity changes, which
  // would rebuild the highlighted subtree on every re-render of the surrounding message.
  const shikiProp = useMemo(() => (shikiHtml ? { __html: shikiHtml } : null), [shikiHtml]);

  return (
    <div className="relative group">
      {shikiProp
        ? <div className="shiki-block" dangerouslySetInnerHTML={shikiProp} />
        : <pre {...preProps}>{children}</pre>}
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
  const { openDiagramOverlay, chat } = useMdContext();
  const [drawn, setDrawn] = useState<{ svg: string; themed: boolean } | null>(null);
  const svg = drawn?.svg;
  const [themeRound, setThemeRound] = useState(0);
  useEffect(() => {
    if (!chat) return;
    const redraw = () => setThemeRound((n) => n + 1);
    window.addEventListener(THEME_CHANGE_EVENT, redraw);
    return () => window.removeEventListener(THEME_CHANGE_EVENT, redraw);
  }, [chat]);
  // Same identity rule as the Shiki block: a fresh `{ __html }` per render re-parses the SVG.
  const svgProp = useMemo(() => (svg ? { __html: svg } : null), [svg]);

  useEffect(() => {
    let cancelled = false;
    const id = `mermaid-${Math.random().toString(36).slice(2, 9)}`;
    getMermaid()
      .then(async (m) => {
        // Validate before rendering: render() injects an error "bomb" SVG into the
        // DOM on syntax errors, which leaks orphaned nodes. parse() never touches the DOM.
        const drawing = chat ? themedSource(source) : { source, themed: false };
        const ok = await m.parse(drawing.source, { suppressErrors: true });
        if (!ok) throw new Error("invalid mermaid syntax");
        const { svg } = await m.render(id, drawing.source);
        if (!cancelled) setDrawn({ svg, themed: drawing.themed });
      })
      .catch(() => {
        // Defensively remove any orphaned mermaid render/error node left in the DOM
        document.getElementById(id)?.remove();
        document.getElementById(`d${id}`)?.remove();
      });
    return () => {
      cancelled = true;
    };
  }, [source, chat, themeRound]);

  if (!svg || !svgProp) return <pre><code>{source}</code></pre>;
  const expand = () => openDiagramOverlay(svg, drawn.themed);

  if (chat) {
    return (
      <div className="md-frame mermaid-diagram">
        <div className="md-frame-bar">
          <GitBranch className="size-[15px]" />
          <span>Diagram</span>
          <button type="button" className="md-frame-act" onClick={expand}>
            <Maximize2 className="size-[15px]" />
            Expand
          </button>
        </div>
        <div className={`md-frame-body ${drawn.themed ? "" : "bg-white"}`} onClick={expand} dangerouslySetInnerHTML={svgProp} />
      </div>
    );
  }

  return (
    <div
      className="mermaid-diagram group relative cursor-pointer rounded-lg border border-border bg-white dark:bg-panel-2 p-3 overflow-x-auto my-2"
      onClick={expand}
    >
      <div dangerouslySetInnerHTML={svgProp} />
      <div className="absolute top-2 right-2 flex items-center gap-1 px-2 py-1 rounded bg-black/60 text-white text-xs can-hover:opacity-0 can-hover:group-hover:opacity-100 transition-opacity pointer-events-none">
        Click to expand
      </div>
    </div>
  );
}
