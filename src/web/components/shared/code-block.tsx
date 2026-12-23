/**
 * A chat's code block ("B · Header", ppm/286): a thin bar that names the file or language and holds
 * every action, and stays in view while a long block scrolls past. Its styles are `.code-block` in
 * `globals.css`; sizes that differ on a phone are CSS, so 400 blocks ask no media query of their own.
 */
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Check, ChevronDown, ChevronUp, Copy, FileCode, FileDiff, MoreHorizontal, Play, Terminal, TextSelect, WrapText } from "@/lib/icons";
import { BottomSheet, BottomSheetCtx, BottomSheetItem } from "@/components/ui/mobile-bottom-sheet";
import { CodeLine, reviewLanguage, useTokenLines } from "@/components/session-review/review-tokens";
import { copyToClipboard } from "@/lib/clipboard";
import { runInTerminal } from "@/lib/run-in-terminal";
import { diffRows, isDiffLang, fenceInfo, languageLabel, type DiffRow } from "@/lib/code-block-info";
import { moreLinesLabel } from "@/lib/tool-row";
import { readableColor } from "@/theme/adapters/shiki-adapter";
import { CodeBlockRunOutput, useCodeBlockRun } from "./code-block-run-output";
import { ChatTabIdContext, useMdContext } from "./markdown-context";
import { useShikiHtml } from "./use-shiki-html";

/** Lines shown before a long block folds; `globals.css` holds the matching heights. */
const CAP = { desktop: 20, phone: 14 } as const;

/**
 * What the reader chose for a block, kept outside it: the message is drawn again under another id
 * when its turn ends (and when history is read back), which mounts its blocks anew.
 */
const choices = new Map<string, { expanded: boolean; wrap: boolean }>();
const MAX_CHOICES = 100;

function useChoice(key: string, streaming: boolean) {
  const [choice, setChoice] = useState(() => choices.get(key) ?? { expanded: false, wrap: false });
  useEffect(() => {
    // The key holds the block's text: written while it streams, every delta would leave an entry
    // behind and push other blocks' choices out.
    if (streaming) return;
    choices.delete(key);
    if (!choice.expanded && !choice.wrap) return;
    choices.set(key, choice);
    if (choices.size > MAX_CHOICES) choices.delete(choices.keys().next().value!);
  }, [key, choice, streaming]);
  return [choice, setChoice] as const;
}

/** One observer for every block: it reports after layout, so reading a width in it forces none. */
let observer: ResizeObserver | null = null;
const watched = new WeakMap<Element, () => void>();
function watchSize(el: Element, onSize: () => void): () => void {
  if (typeof ResizeObserver === "undefined") return () => {};
  observer ??= new ResizeObserver((entries) => entries.forEach((e) => watched.get(e.target)?.()));
  watched.set(el, onSize);
  observer.observe(el);
  return () => {
    observer?.unobserve(el);
    watched.delete(el);
  };
}

export function CodeBlock({ code, info, streaming, canRun, canSend }: {
  /** The fence's text, as Copy and Run take it. */
  code: string;
  /** What follows the opening fence. */
  info: string | undefined;
  /** This block is still being written. */
  streaming: boolean;
  canRun: boolean;
  canSend: boolean;
}) {
  const { projectName, assistantContent, openFileOrSearch } = useMdContext();
  const tabId = useContext(ChatTabIdContext);
  const shown = code.replace(/\n$/, "");
  const { lang, file } = fenceInfo(info, shown);
  const diff = isDiffLang(lang);
  const rows = useMemo(() => (diff ? diffRows(shown) : null), [diff, shown]);
  const lines = shown.split("\n").length;
  const long = lines > CAP.desktop ? "all" : lines > CAP.phone ? "phone" : undefined;

  const [{ expanded, wrap }, setChoice] = useChoice(`${tabId ?? ""}\0${info ?? ""}\0${shown}`, streaming);
  const html = useShikiHtml(shown, lang || undefined, !streaming && !diff, true);
  const htmlProp = useMemo(() => (html ? { __html: html } : null), [html]);
  const blockRun = useCodeBlockRun(projectName);
  const [sheet, setSheet] = useState(false);
  const [wide, setWide] = useState({ over: false, more: false });
  const rootRef = useRef<HTMLDivElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);

  const measure = () => {
    const pre = bodyRef.current?.querySelector("pre");
    if (!pre) return;
    const hidden = pre.scrollWidth - pre.clientWidth;
    const next = { over: hidden > 1, more: hidden - pre.scrollLeft > 2 };
    setWide((prev) => (prev.over === next.over && prev.more === next.more ? prev : next));
  };

  useEffect(() => {
    const pre = bodyRef.current?.querySelector("pre");
    return pre ? watchSize(pre, measure) : undefined;
  }, [htmlProp, diff]);

  // A folded block that is being written follows its last line.
  useLayoutEffect(() => {
    if (!long || expanded) return;
    const pre = bodyRef.current?.querySelector("pre");
    if (pre) pre.scrollTop = streaming ? pre.scrollHeight : 0;
  }, [shown, streaming, long, expanded]);

  const toggleWrap = () => setChoice((c) => ({ ...c, wrap: !c.wrap }));
  const toggleExpanded = () => {
    if (expanded && (rootRef.current?.getBoundingClientRect().top ?? 0) < 0) rootRef.current?.scrollIntoView?.({ block: "start" });
    setChoice((c) => ({ ...c, expanded: !c.expanded }));
  };
  const run = () => void blockRun.run(code);
  const runInTab = () => runInTerminal(code, projectName, { execute: true });
  const send = () => runInTerminal(code, projectName);

  const [copied, setCopied] = useState(false);
  const copy = () => {
    void copyToClipboard(code);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  // A block with terminal actions keeps Run and Copy on a phone's bar; the rest go behind "···".
  const many = canRun || canSend;
  const canWrap = wide.over || wrap;
  const NameIcon = diff ? FileDiff : canRun || canSend ? Terminal : lang ? FileCode : TextSelect;
  const added = rows?.filter((r) => r.kind === "add").length ?? 0;
  const removed = rows?.filter((r) => r.kind === "del").length ?? 0;

  return (
    <div
      ref={rootRef}
      className="code-block"
      data-code-block=""
      data-long={long}
      data-expanded={expanded || undefined}
      data-wrap={wrap || undefined}
      data-more={(wide.more && !wrap) || undefined}
      data-streaming={streaming || undefined}
    >
      <div className="code-block-bar">
        <NameIcon className="size-[15px] shrink-0" />
        {file && !assistantContent && projectName
          ? <button type="button" className="code-block-file" title={`Open ${file}`} onClick={() => openFileOrSearch(file)}>{file}</button>
          : <span className={file ? "code-block-file" : "code-block-lang"}>{file ?? languageLabel(lang)}</span>}
        {streaming && <span className="code-block-live" aria-hidden />}
        {diff && <span className="code-block-count"><span data-add="">+{added}</span> <span data-del="">−{removed}</span></span>}
        <div className="code-block-acts">
          {canRun && (
            <button type="button" className="code-block-btn code-block-run" title="Run (output below)" aria-label="Run (output below)" onClick={run}>
              <Play className="size-[15px]" /><span>Run</span>
            </button>
          )}
          {canRun && <Act label="Run in terminal" second onClick={runInTab}><Terminal /></Act>}
          {canSend && <Act label="Send to terminal" second onClick={send}><SendIcon /></Act>}
          {canWrap && <Act label="Wrap long lines" second={many} pressed={wrap} onClick={toggleWrap}><WrapText /></Act>}
          <Act label="Copy" onClick={copy}>{copied ? <Check /> : <Copy />}</Act>
          {many && <Act label="More actions" overflow onClick={() => setSheet(true)}><MoreHorizontal /></Act>}
        </div>
      </div>

      <div ref={bodyRef} className="code-block-body" onScrollCapture={measure}>
        {rows
          ? <DiffBody rows={rows} lang={file && !streaming ? reviewLanguage(file) : undefined} />
          : htmlProp
            ? <div className="shiki-block" dangerouslySetInnerHTML={htmlProp} />
            : <pre><code>{shown}</code></pre>}
      </div>

      {long && (
        <button type="button" className={`code-block-more ${long === "phone" ? "md:!hidden" : ""}`} aria-expanded={expanded} onClick={toggleExpanded}>
          {expanded ? <ChevronUp className="size-[15px]" /> : <ChevronDown className="size-[15px]" />}
          {expanded ? "Show less" : wrap ? "Show all" : (
            <>
              <span className="max-md:hidden">Show {moreLinesLabel(Math.max(0, lines - CAP.desktop))}</span>
              <span className="md:hidden">Show {moreLinesLabel(lines - CAP.phone)}</span>
            </>
          )}
        </button>
      )}

      <CodeBlockRunOutput state={blockRun.state} projectName={projectName} onStop={blockRun.stop} onClose={blockRun.close} />

      {sheet && (
        <BottomSheetCtx.Provider value={{ open: sheet, setOpen: setSheet }}>
          <BottomSheet open onClose={() => setSheet(false)} className="px-2">
            <BottomSheetItem onClick={copy}><Copy />Copy</BottomSheetItem>
            {canRun && <BottomSheetItem onClick={run}><Play />Run (output below)</BottomSheetItem>}
            {canRun && <BottomSheetItem onClick={runInTab}><Terminal />Run in terminal</BottomSheetItem>}
            {canSend && <BottomSheetItem onClick={send}><SendIcon />Send to terminal</BottomSheetItem>}
            {canWrap && <BottomSheetItem onClick={toggleWrap}><WrapText />{wrap ? "Do not wrap lines" : "Wrap long lines"}</BottomSheetItem>}
          </BottomSheet>
        </BottomSheetCtx.Provider>
      )}
    </div>
  );
}

/** A prompt with a cursor: typed, not run. The icon set draws one glyph for both of its terminals. */
const SendIcon = () => (
  <svg className="size-[15px]" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
    <polyline points="4 17 10 11 4 5" /><line x1="14" y1="7" x2="14" y2="19" />
  </svg>
);

function Act({ label, second, overflow, pressed, onClick, children }: {
  label: string;
  /** Hidden on a phone, where "···" holds it. */
  second?: boolean;
  /** The "···" itself: a phone only. */
  overflow?: boolean;
  pressed?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      className={`code-block-btn ${second ? "max-md:!hidden" : ""} ${overflow ? "md:!hidden" : ""}`}
      title={label}
      aria-label={label}
      aria-pressed={pressed}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

/** A diff's lines, each side coloured as the Review tab colours it when a header names the file. */
function DiffBody({ rows, lang }: { rows: DiffRow[]; lang: string | undefined }) {
  const side = (kind: "add" | "del") => rows.filter((r) => r.kind === "same" || r.kind === kind).map((r) => r.text).join("\n");
  const [before, after] = useTokenLines([side("del"), side("add")], lang);
  let old = 0;
  let now = 0;
  return (
    <pre tabIndex={0}>
      <code>
        {rows.map((row, i) => {
          let tokens = null;
          if (row.kind === "del") tokens = before?.[old++];
          else if (row.kind === "add") tokens = after?.[now++];
          else if (row.kind === "same") { tokens = after?.[now++]; old++; }
          return (
            <span key={i} className="code-line" data-diff-line={row.kind}>
              <CodeLine text={row.text} tokens={lang ? tokens?.map((t) => ({ ...t, color: readableColor(t.color) })) : null} span={null} spanClass="" />
              {"\n"}
            </span>
          );
        })}
      </code>
    </pre>
  );
}
