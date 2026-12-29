import { useEffect, useState, useCallback, useRef, useMemo, memo, lazy, Suspense, useId } from "react";
import { useKeptScroll } from "@/hooks/use-kept-scroll";
import { firstReveal, getView, setView } from "@/lib/tab-view-memory";
import Editor, { type Monaco, type OnMount } from "@monaco-editor/react";
import type * as MonacoType from "monaco-editor";
import { api, projectUrl } from "@/lib/api-client";
import { useShallow } from "zustand/react/shallow";
import { useTabStore } from "@/stores/tab-store";
import { usePanelStore } from "@/stores/panel-store";
import { emitOnboardingEvidence } from "@/lib/onboarding/onboarding-types";
import { MarkdownPreview } from "./markdown-preview";
import { useSettingsStore } from "@/stores/settings-store";
import { basename } from "@/lib/utils";
import { useMonacoTheme } from "@/lib/use-monaco-theme";
import { prepareMonacoTheme } from "@/theme/adapters/monaco-adapter";
import { useInlineBlame } from "@/hooks/use-inline-blame";
import { useGutterChanges } from "@/hooks/use-gutter-changes";
import { applyBuiltinTypeScript } from "@/lib/lsp/monaco-builtin-typescript";
import { useIsMobile, isMobileDevice } from "@/hooks/use-is-mobile";
import { useIsTouchOnly } from "@/hooks/use-is-touch-only";
import type { EditorLspState } from "./editor-language-service";
import { EDITOR_FONT_FAMILY, EDITOR_FONT_LIGATURES, EDITOR_FONT_SIZE } from "@/lib/editor-font";
import { LspStatus } from "./lsp-status";
import { Loader2, FileWarning, Play, Database, ExternalLink, X, GripHorizontal, ShieldCheck, ShieldOff } from "@/lib/icons";
import { EditorBreadcrumb } from "./editor-breadcrumb";
import { EditorToolbar } from "./editor-toolbar";
import { HtmlPreview } from "./html-preview";
import { HtmlPreviewToolbar } from "./html-preview-toolbar";
import { EditorLanguagePicker } from "./editor-language-picker";
import { SaveAsDialog } from "./save-as-dialog";
import { EditorMobileToolbar } from "./editor-mobile-toolbar";
import { EditorSelectionContext } from "./editor-selection-context";
import { EditorFixWithAi } from "./editor-fix-with-ai";
import { createSqlCompletionProvider, type SchemaInfo } from "../database/sql-completion-provider";
import { getStatementAtCursor, splitSqlStatementsWithLines } from "../../../shared/split-sql-statements";
import { dialectNameOf, type DialectName } from "../../../shared/db-types";
import { useConnections, type Connection } from "../database/use-connections";
import { GlideDataGrid } from "../database/glide-data-grid";
import type { GridColumnSchema } from "../database/glide-grid-types";
import type { DbQueryResult } from "../database/use-database";
import { openQueryTab } from "../database/explorer/open-db-tabs";
import { queryResultRecords, type QueryRunResponse } from "../../../shared/db-grid";
// Single source of truth: the explorer decides whether a double-click can open a file at
// all from these very sets, so they must not be redeclared here.
import { AUDIO_EXTS, IMAGE_EXTS, SQLITE_EXTS, VIDEO_EXTS } from "@/components/os-explorer/can-open-in-ppm";
import { onHostResize } from "@/components/floating-window/pip/pip-resize-signal";
import { DOTENV_LANGUAGE_ID, isDotenvFile, registerDotenvLanguage } from "@/lib/monaco-dotenv-language";
import { reserveLightbulbGutter } from "@/lib/monaco-lightbulb-gutter";
import { useTabLiveContent } from "@/lib/assistant-ui/tab-live-content";
import { applyEditorSelection, clearEditor, parseSelectionTarget, setEditorUnsaved, setFocusedEditor } from "@/lib/open-editors-registry";

// Only mounted while the language-server setting is on, which is what keeps
// the LSP client, the Monaco providers and the conversions out of the chunk
// that opening a file pulls in. Static-importing anything from that module —
// even a constant — would put it back.
const EditorLanguageService = lazy(() =>
  import("./editor-language-service").then((m) => ({ default: m.EditorLanguageService }))
);
const CsvPreview = lazy(() => import("./csv-preview").then((m) => ({ default: m.CsvPreview })));
const ImagePreview = lazy(() => import("./image-preview").then((m) => ({ default: m.ImagePreview })));
const PdfPreview = lazy(() => import("./pdf-preview").then((m) => ({ default: m.PdfPreview })));
const VideoPreview = lazy(() => import("./video-preview").then((m) => ({ default: m.VideoPreview })));
const AudioPreview = lazy(() => import("./audio-preview").then((m) => ({ default: m.AudioPreview })));
const DocxPreview = lazy(() => import("./docx-preview").then((m) => ({ default: m.DocxPreview })));
const XlsxPreview = lazy(() => import("./xlsx-preview").then((m) => ({ default: m.XlsxPreview })));

function getFileExt(filename: string): string {
  return filename.split(".").pop()?.toLowerCase() ?? "";
}

function getMonacoLanguage(filename: string): string {
  const ext = getFileExt(filename);
  const map: Record<string, string> = {
    js: "javascript", jsx: "javascript",
    ts: "typescript", tsx: "typescript",
    py: "python", html: "html",
    css: "css", scss: "scss",
    json: "json", md: "markdown", mdx: "markdown",
    yaml: "yaml", yml: "yaml",
    sh: "shell", bash: "shell",
    sql: "sql",
  };
  // The extension answers first, so `.env.example.md` stays markdown; an env
  // file's suffix is not an extension at all (`.env.test.example`), which is
  // why the name has to be tested as a whole.
  return map[ext] ?? (isDotenvFile(filename) ? DOTENV_LANGUAGE_ID : "plaintext");
}

interface CodeEditorProps {
  metadata?: Record<string, unknown>;
  tabId?: string;
}

export const CodeEditor = memo(function CodeEditor({ metadata, tabId }: CodeEditorProps) {
  const minimalMode = useSettingsStore((s) => s.minimalMode);
  const filePath = metadata?.filePath as string | undefined;
  const projectName = metadata?.projectName as string | undefined;
  // Inline content mode: read-only Monaco with pre-loaded content (e.g. cell viewer)
  const inlineContent = metadata?.inlineContent as string | undefined;
  const inlineLanguage = metadata?.inlineLanguage as string | undefined;
  const [content, setContent] = useState<string | null>(inlineContent ?? null);
  const [encoding, setEncoding] = useState<string>("utf-8");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [loadedFile, setLoadedFile] = useState<string | null>(null);
  const activeTabId = useTabStore((s) => s.activeTabId);
  const [onboardingRefresh, setOnboardingRefresh] = useState(0);
  useEffect(() => {
    const refresh = () => setOnboardingRefresh((n) => n + 1);
    window.addEventListener("ppm:onboarding-refresh", refresh);
    return () => window.removeEventListener("ppm:onboarding-refresh", refresh);
  }, []);
  const [unsaved, setUnsaved] = useState(false);
  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latestContentRef = useRef<string>("");
  // The text as typed, and whether it is saved, for the PPM Assistant to read and to know a close loses work.
  useTabLiveContent(tabId, () => ({ kind: "editor", dirty: unsaved, text: latestContentRef.current }));
  const editorRef = useRef<MonacoType.editor.IStandaloneCodeEditor | null>(null);
  // Mirrors editorRef as state, so hooks that must react to the editor existing
  // (inline blame) re-run on mount instead of reading a ref that is still null.
  // `Monaco` rather than `typeof MonacoType`: the bare `monaco-editor` types declare
  // `languages.typescript` as a deprecated stub, and the TypeScript defaults this reaches for
  // are only on the type that includes the language contributions.
  const [mounted, setMounted] = useState<{
    editor: MonacoType.editor.IStandaloneCodeEditor;
    monaco: Monaco;
  } | null>(null);
  const { tabs, updateTab } = useTabStore(useShallow((s) => ({ tabs: s.tabs, updateTab: s.updateTab })));
  const { wordWrap, toggleWordWrap, mobileWordWrap, toggleMobileWordWrap } = useSettingsStore(
    useShallow((s) => ({
      wordWrap: s.wordWrap, toggleWordWrap: s.toggleWordWrap,
      mobileWordWrap: s.mobileWordWrap, toggleMobileWordWrap: s.toggleMobileWordWrap,
    })),
  );
  const inlineBlame = useSettingsStore((s) => s.inlineBlame) && !minimalMode;
  const toggleInlineBlame = useSettingsStore((s) => s.toggleInlineBlame);
  const lspEnabled = useSettingsStore((s) => s.lspEnabled) && !minimalMode;
  const setLspEnabled = useSettingsStore((s) => s.setLspEnabled);
  // The viewport breakpoint, not the `isMobile` further down: that one is
  // `ontouchstart`, which is also true of a touch-screen laptop with every
  // reason to run a language server and enough width to read unwrapped code.
  const isPhone = useIsMobile();
  const isTouchOnly = useIsTouchOnly();
  // A phone's wrap state is its own pref. The toggle for `wordWrap` lives in
  // the desktop-only breadcrumb bar, so a phone had no way to reach it and
  // defaulted to off — the one shape of this setting a narrow screen cannot use.
  const wrapOn = isPhone ? mobileWordWrap : wordWrap;
  const toggleWrap = isPhone ? toggleMobileWordWrap : toggleWordWrap;
  const monacoTheme = useMonacoTheme();

  const isUntitled = metadata?.isUntitled === true;
  const savedContent = metadata?.unsavedContent as string | undefined;
  const [showSaveAs, setShowSaveAs] = useState(false);

  const ownTab = tabs.find((t) => t.id === tabId);
  const ext = filePath ? getFileExt(filePath) : "";
  const isImage = IMAGE_EXTS.has(ext);
  const isPdf = ext === "pdf";
  const isDocx = ext === "docx";
  const isXlsx = ext === "xlsx" || ext === "xlsm";
  const isVideo = VIDEO_EXTS.has(ext);
  const isAudio = AUDIO_EXTS.has(ext);
  const isSqlite = SQLITE_EXTS.has(ext);
  const isMarkdown = ext === "md" || ext === "mdx";
  const isHtml = !minimalMode && (ext === "html" || ext === "htm") && !isUntitled && inlineContent == null;
  // The AI's open_file with a line asks for the code; any other open lands on the preview.
  const aiView = metadata?.aiView as "code" | "preview" | undefined;
  const [htmlMode, setHtmlMode] = useState<"edit" | "preview">(aiView === "code" ? "edit" : "preview");
  const [htmlRevision, setHtmlRevision] = useState(0);
  const [htmlCodeOpened, setHtmlCodeOpened] = useState(aiView === "code");
  const htmlPreviewVisible = isHtml && htmlMode === "preview";
  const isCsv = ext === "csv";
  // Explicit language override (from language picker / New DB Query); falls back to file extension.
  const langOverride = metadata?.language as string | undefined;
  const effectiveLanguage = inlineLanguage ?? langOverride ?? getMonacoLanguage(filePath ?? "");
  const isSql = !minimalMode && effectiveLanguage === "sql";
  const [mdMode, setMdMode] = useState<"edit" | "preview">(aiView === "code" ? "edit" : "preview");
  const [csvMode, setCsvMode] = useState<"table" | "raw">("table");
  // Markdown and CSV drop one side on Code⇄Preview, so each side remembers where it was.
  const keptFile = `${projectName}:${filePath}`;
  const mdScrollRef = useKeptScroll(tabId, `md\n${keptFile}`, ".markdown-content");
  const csvScrollRef = useKeptScroll(tabId, `csv\n${keptFile}`, "[data-kept-scroller]");
  const keptCode = tabId && filePath && (isMarkdown || isCsv) ? { tabId, file: keptFile } : null;
  const keptCodeRef = useRef(keptCode);
  keptCodeRef.current = keptCode;

  // Every open_file / open_preview call on a tab that is already open switches it to the view
  // the tool asked for, and a preview loads the page again (`open-ai-tab.ts`). The stamp the
  // tab was mounted with is already honoured by the initial state above.
  const aiOpenAt = metadata?.aiOpenAt as number | undefined;
  const seenAiOpenAt = useRef(aiOpenAt);
  useEffect(() => {
    if (aiOpenAt === undefined || aiOpenAt === seenAiOpenAt.current) return;
    seenAiOpenAt.current = aiOpenAt;
    if (aiView === "code") {
      setHtmlCodeOpened(true);
      setHtmlMode("edit");
      setMdMode("edit");
    } else if (aiView === "preview") {
      setHtmlMode("preview");
      setMdMode("preview");
      setHtmlRevision((value) => value + 1);
    }
  }, [aiOpenAt, aiView]);

  // SQL file: connection picker + autocomplete + run in DB viewer
  const { connections, cachedTables, refreshTables, updateConnection } = useConnections(!minimalMode);
  // Persist selected connection per file (by path), or per tab for untitled files.
  const sqlConnStorageKey = filePath ? `ppm:sql-conn:${filePath}` : tabId ? `ppm:sql-conn:tab:${tabId}` : null;
  const [sqlConnId, setSqlConnId] = useState<number | null>(() => {
    if (!sqlConnStorageKey) return null;
    const stored = localStorage.getItem(sqlConnStorageKey);
    return stored ? Number(stored) : null;
  });
  const monacoInstanceRef = useRef<typeof MonacoType | null>(null);

  const selectedSqlConn = useMemo(() => connections.find((c) => c.id === sqlConnId) ?? null, [connections, sqlConnId]);
  // Where statements end depends on the engine (MySQL: backticks, # comments, DELIMITER). A ref,
  // because the Run action and the lens provider are registered once and outlive a connection change.
  const sqlDialectRef = useRef<DialectName>("postgres");
  sqlDialectRef.current = selectedSqlConn ? dialectNameOf(selectedSqlConn.type) : "postgres";

  // Beautify for inline content (must be before early returns to maintain hook order)
  const canBeautifyInline = inlineContent != null && (inlineLanguage === "json" || inlineLanguage === "xml");
  const [isBeautified, setIsBeautified] = useState(false);
  const handleBeautifyInline = useCallback(() => {
    if (!inlineContent) return;
    if (isBeautified) {
      setContent(inlineContent);
      setIsBeautified(false);
    } else {
      const trimmed = inlineContent.trimStart();
      if (inlineLanguage === "json") {
        try { setContent(JSON.stringify(JSON.parse(trimmed), null, 2)); setIsBeautified(true); } catch { /* not valid */ }
      } else if (inlineLanguage === "xml") {
        let indent = 0;
        const formatted = trimmed.replace(/(>)(<)(\/*)/g, "$1\n$2$3")
          .split("\n")
          .map((line) => {
            const l = line.trim();
            if (l.startsWith("</")) indent = Math.max(0, indent - 1);
            const padded = "  ".repeat(indent) + l;
            if (l.startsWith("<") && !l.startsWith("</") && !l.endsWith("/>") && !l.includes("</")) indent++;
            return padded;
          })
          .join("\n");
        setContent(formatted);
        setIsBeautified(true);
      }
    }
  }, [inlineContent, inlineLanguage, isBeautified]);

  // Persist selected connection per file
  const handleSqlConnChange = useCallback((connId: number) => {
    setSqlConnId(connId);
    if (sqlConnStorageKey) localStorage.setItem(sqlConnStorageKey, String(connId));
    // Refresh tables for autocomplete
    refreshTables(connId).catch(() => {});
  }, [sqlConnStorageKey, refreshTables]);

  // Override the editor's Monaco language (persisted to tab metadata).
  const handleLanguageChange = useCallback((language: string) => {
    if (tabId) updateTab(tabId, { metadata: { ...metadata, language } });
  }, [tabId, metadata, updateTab]);

  // Build SchemaInfo for .sql file autocomplete
  const sqlSchemaInfo = useMemo<SchemaInfo | undefined>(() => {
    if (!isSql || !sqlConnId) return undefined;
    const tables = (cachedTables.get(sqlConnId) ?? []).map((t) => ({ name: t.tableName, schema: t.schemaName }));
    if (tables.length === 0) return undefined;
    return {
      tables,
      getColumns: async (table: string, schema?: string) => {
        return api.get<{ name: string; type: string }[]>(
          `/api/db/connections/${sqlConnId}/schema?table=${encodeURIComponent(table)}${schema ? `&schema=${encodeURIComponent(schema)}` : ""}`,
        );
      },
    };
  }, [isSql, sqlConnId, cachedTables]);

  // Register/dispose completion provider when connection changes. Not from onMount: the library
  // calls it with the first render's props, so a schema that arrived first was never registered.
  useEffect(() => {
    if (!mounted || !sqlSchemaInfo) return;
    const completion = mounted.monaco.languages.registerCompletionItemProvider(
      "sql",
      createSqlCompletionProvider(mounted.monaco, sqlSchemaInfo, () => sqlDialectRef.current, mounted.editor),
    );
    return () => completion.dispose();
  }, [mounted, sqlSchemaInfo]);

  // Run SQL inline — execute query and show results in bottom panel
  const [sqlResult, setSqlResult] = useState<DbQueryResult | null>(null);
  const [sqlError, setSqlError] = useState<string | null>(null);
  const [sqlLoading, setSqlLoading] = useState(false);
  const [sqlResultSql, setSqlResultSql] = useState<string>("");
  const runSqlInViewer = useCallback(async (sqlText: string) => {
    if (!selectedSqlConn) return;
    setSqlLoading(true);
    setSqlError(null);
    setSqlResultSql(sqlText);
    try {
      const result = await api.post<QueryRunResponse>(`/api/db/connections/${selectedSqlConn.id}/query`, { sql: sqlText });
      setSqlResult(queryResultRecords(result));
    } catch (e) {
      setSqlError((e as Error).message);
      setSqlResult(null);
    } finally {
      setSqlLoading(false);
    }
  }, [selectedSqlConn]);
  // The SQL goes on in a Query tab of its own; it is not run again there, since it just was here.
  const openSqlResultInTab = useCallback(() => {
    if (!selectedSqlConn || !sqlResultSql) return;
    openQueryTab({
      target: { kind: "connection", connectionId: selectedSqlConn.id },
      connectionName: selectedSqlConn.name, dbType: selectedSqlConn.type, connectionColor: selectedSqlConn.color,
    }, sqlResultSql);
  }, [selectedSqlConn, sqlResultSql]);

  const handleRunInDbViewer = useCallback(() => {
    if (!editorRef.current || !selectedSqlConn) return;
    const editor = editorRef.current;
    const selection = editor.getSelection();
    const sqlText = selection && !selection.isEmpty()
      ? editor.getModel()?.getValueInRange(selection) ?? editor.getValue()
      : editor.getValue();
    runSqlInViewer(sqlText);
  }, [selectedSqlConn, runSqlInViewer]);

  // Touch device detection for mobile toolbar
  const isMobile = typeof window !== "undefined" && "ontouchstart" in window;

  // Track visual viewport so toolbar stays above mobile keyboard
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [mobileHeight, setMobileHeight] = useState<number | null>(null);
  useEffect(() => {
    if (!isMobile) return;
    const vv = window.visualViewport;
    if (!vv) return;
    const handle = () => {
      const el = containerRef.current;
      if (!el) return;
      // Calculate available height = viewport height - element's top offset from viewport
      const top = el.getBoundingClientRect().top;
      setMobileHeight(vv.height - Math.max(0, top));
    };
    vv.addEventListener("resize", handle);
    vv.addEventListener("scroll", handle);
    return () => {
      vv.removeEventListener("resize", handle);
      vv.removeEventListener("scroll", handle);
    };
  }, [isMobile]);

  // Host-driven resize (picture-in-picture): `automaticLayout` never fires for
  // a size driven by another document, and after the return the editor keeps
  // the PiP size until it is told to lay out again.
  // Re-runs on loading/error because the container only exists once the file rendered.
  useEffect(() => onHostResize(containerRef.current, () => editorRef.current?.layout()), [loading, error]);

  // CodeLens: inline Run buttons between SQL statements
  const codeLensDisposable = useRef<MonacoType.IDisposable[]>([]);
  const runSqlRef = useRef(runSqlInViewer);
  runSqlRef.current = runSqlInViewer;

  // Cleanup CodeLens providers on unmount to prevent duplicate "Run" buttons
  useEffect(() => {
    return () => {
      codeLensDisposable.current.forEach((d) => d.dispose());
      codeLensDisposable.current = [];
    };
  }, []);

  // Redirect .db files to sqlite viewer by changing tab type
  useEffect(() => {
    if (!minimalMode && isSqlite && tabId) updateTab(tabId, { type: "sqlite" });
  }, [minimalMode, isSqlite, tabId, updateTab]);

  // Detect external (absolute) file path — not relative to project
  const isExternalFile = filePath ? /^(\/|[A-Za-z]:[/\\])/.test(filePath) : false;

  useEffect(() => {
    if (!projectName || !filePath || !tabId || activeTabId !== tabId || loading || error || !mounted ||
      loadedFile !== `${projectName}:${filePath}` || inlineContent != null || isUntitled || isSqlite || encoding === "base64" ||
      htmlPreviewVisible || isImage || isPdf || isDocx || isXlsx || isVideo || isAudio || (isMarkdown && mdMode === "preview") || (isCsv && csvMode === "table")) return;
    const node = mounted.editor.getDomNode();
    const visible = !!node?.isConnected && !!node.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true });
    if (visible) emitOnboardingEvidence({ type: "file-ready", projectName, tabId, visible,
      isRunDocument: /^(readme(?:\..*)?|package\.json)$/i.test(basename(filePath)) });
  }, [onboardingRefresh, projectName, filePath, tabId, activeTabId, loading, error, mounted, loadedFile, inlineContent, isUntitled,
    isSqlite, encoding, isImage, isPdf, isDocx, isXlsx, isVideo, isAudio, isMarkdown, mdMode, isCsv, csvMode, htmlPreviewVisible]);

  // Load file content
  useEffect(() => {
    if (inlineContent != null) { setLoading(false); return; }
    if (isUntitled) {
      setContent(savedContent ?? "");
      latestContentRef.current = savedContent ?? "";
      setLoading(false);
      if (savedContent) setUnsaved(true);
      return;
    }
    if (!filePath) return;
    if (!isExternalFile && !projectName) return;
    if (isImage || isPdf || isDocx || isXlsx || isVideo || isAudio) { setLoading(false); return; }

    setLoading(true);
    setError(null);
    setLoadedFile(null);
    let cancelled = false;

    const readUrl = isExternalFile
      ? `/api/fs/read?path=${encodeURIComponent(filePath)}`
      : `${projectUrl(projectName!)}/files/read?path=${encodeURIComponent(filePath)}`;

    api
      .get<{ content: string; encoding?: string }>(readUrl)
      .then((data) => {
        if (cancelled) return;
        setContent(data.content);
        setEncoding(data.encoding ?? "utf-8");
        setLoadedFile(`${projectName}:${filePath}`);
        latestContentRef.current = data.content;
        setLoading(false);
      })
      .catch((err) => {
        if (cancelled) return;
        setError(err instanceof Error ? err.message : "Failed to load file");
        setLoading(false);
      });

    return () => { cancelled = true; if (saveTimerRef.current) clearTimeout(saveTimerRef.current); };
  }, [filePath, projectName, isImage, isPdf, isDocx, isXlsx, isExternalFile, isUntitled]);

  // Manual reload: re-fetch content from disk (fallback when fs watch misses a change)
  const [refreshing, setRefreshing] = useState(false);
  const reloadFile = useCallback(() => {
    if (!filePath || inlineContent != null || isUntitled) return;
    if (!isExternalFile && !projectName) return;
    const readUrl = isExternalFile
      ? `/api/fs/read?path=${encodeURIComponent(filePath)}`
      : `${projectUrl(projectName!)}/files/read?path=${encodeURIComponent(filePath)}`;
    setRefreshing(true);
    api.get<{ content: string; encoding?: string }>(readUrl)
      .then((data) => {
        setContent(data.content);
        latestContentRef.current = data.content;
        if (data.encoding) setEncoding(data.encoding);
        setUnsaved(false);
        setError(null);
      })
      .catch((err) => setError(err instanceof Error ? err.message : "Failed to reload file"))
      .finally(() => setRefreshing(false));
  }, [filePath, projectName, isExternalFile, inlineContent, isUntitled]);

  // Real-time reload: listen for file:changed WS events, re-fetch if editor is clean
  const unsavedRef = useRef(unsaved);
  unsavedRef.current = unsaved;
  useEffect(() => {
    if (!filePath || !projectName || inlineContent != null || isUntitled) return;
    const handler = (e: Event) => {
      const detail = (e as CustomEvent).detail;
      if (detail.projectName !== projectName || detail.path !== filePath) return;
      if (unsavedRef.current) return; // don't overwrite unsaved changes
      const readUrl = isExternalFile
        ? `/api/fs/read?path=${encodeURIComponent(filePath)}`
        : `${projectUrl(projectName)}/files/read?path=${encodeURIComponent(filePath)}`;
      api.get<{ content: string; encoding?: string }>(readUrl).then((data) => {
        if (data.content === latestContentRef.current) return; // skip if unchanged (e.g. self-save)
        setContent(data.content);
        latestContentRef.current = data.content;
        if (data.encoding) setEncoding(data.encoding);
      }).catch(() => {});
    };
    window.addEventListener("file:changed", handler);
    return () => window.removeEventListener("file:changed", handler);
  }, [filePath, projectName, isExternalFile, inlineContent, isUntitled]);

  // Update tab title unsaved indicator (skip for inline content — title set by caller)
  useEffect(() => {
    if (!ownTab || inlineContent != null) return;
    const baseName = isUntitled
      ? `Untitled-${metadata?.untitledNumber ?? 1}`
      : (filePath ? basename(filePath) : "Untitled");
    const newTitle = unsaved ? `${baseName} \u25CF` : baseName;
    if (ownTab.title !== newTitle) updateTab(ownTab.id, { title: newTitle });
  }, [unsaved]); // eslint-disable-line react-hooks/exhaustive-deps

  // Tell the search panel which project files hold unsaved edits (Replace skips them) and
  // which editor was focused last (the search shortcut seeds its query with its selection).
  const registryId = useId();
  const tracksProjectFile = !!projectName && !!filePath && !isUntitled && inlineContent == null && !isExternalFile;
  useEffect(() => {
    if (!tracksProjectFile) return;
    setEditorUnsaved(registryId, projectName!, filePath!, unsaved);
  }, [registryId, tracksProjectFile, projectName, filePath, unsaved]);
  useEffect(() => {
    const editor = mounted?.editor;
    if (!editor) return;
    const report = () => setFocusedEditor(registryId, { tabId, projectName, filePath, editor });
    if (editor.hasTextFocus()) report();
    const sub = editor.onDidFocusEditorText(report);
    return () => sub.dispose();
  }, [registryId, mounted, tabId, projectName, filePath]);
  useEffect(() => () => clearEditor(registryId), [registryId]);

  // GitLens-style annotation on the cursor's line. Off unless the pref is on,
  // and never for an untitled buffer or inline (read-only preview) content —
  // neither has a path git could blame.
  // Never on a phone: it is a `git blame` for every file opened and a
  // `git show` for every hover, on the device least able to pay for either.
  const canBlame = !minimalMode && !isUntitled && inlineContent == null && !!filePath && !!projectName && !isPhone;
  const blame = useInlineBlame({
    editor: mounted?.editor ?? null,
    monaco: mounted?.monaco ?? null,
    projectName,
    filePath: canBlame ? filePath : undefined,
    enabled: inlineBlame && canBlame,
  });

  // Change bars in the gutter against the file in git's index, as VS Code
  // draws them. Phones too: it is one cheap git call per file open, and a
  // `git ls-files` every few seconds only while the editor is on screen.
  useGutterChanges({
    editor: mounted?.editor ?? null,
    monaco: mounted?.monaco ?? null,
    projectName,
    filePath,
    enabled: !minimalMode && !isUntitled && !isExternalFile && inlineContent == null && !!filePath && !!projectName,
  });

  // Real language intelligence, from a real language server on the host.
  //
  // Servable is about the buffer: an untitled or inline one has no path, and an
  // external file (outside any project) has no project whose node_modules,
  // tsconfig or go.mod would tell a server what it is looking at, so it gets
  // nothing rather than a server rooted somewhere arbitrary.
  const lspServable = !minimalMode && !isUntitled && !isExternalFile && inlineContent == null && !!filePath && !!projectName;
  // Off until asked, and never on a touch-only device. A server is a real process on the
  // host — one `typescript-language-server` was 854 MB resident — so it starts because
  // someone wanted it, not because a file was opened.
  //
  // `useIsTouchOnly` rather than `isPhone`: that one is a 768px viewport test, so narrowing a
  // desktop window past the breakpoint shut the language server down mid-session and dragging
  // it back cold-started another one. What a *machine* should be asked to run cannot depend on
  // how wide a window happens to be.
  // Two questions, deliberately separated. `lspWanted` is about the *device*: the setting is
  // on and this machine can run a server. `lspOn` adds the buffer. Monaco's TypeScript
  // defaults are global to the page, so only the device half may decide them — a scratch
  // buffer no server can serve must not switch the built-in worker back on underneath the
  // project file in the next tab.
  const lspWanted = lspEnabled && !isTouchOnly;
  const lspOn = lspWanted && lspServable && !htmlPreviewVisible;
  const [lsp, setLsp] = useState<EditorLspState>({ status: null, diagnostics: [] });
  const handleLspState = useCallback((next: EditorLspState) => setLsp(next), []);

  const saveFile = useCallback(
    async (text: string) => {
      if (!filePath) return;
      if (!isExternalFile && !projectName) return;
      try {
        if (isExternalFile) {
          await api.put("/api/fs/write", { path: filePath, content: text });
        } else {
          await api.put(`${projectUrl(projectName!)}/files/write`, { path: filePath, content: text });
        }
        setUnsaved(false);
        // The blame line table is keyed by line number, so an edit invalidates
        // it; a save is the point where a fresh one can be had.
        blame.refresh();
        // Servers that only re-analyse on save (gopls by default, several
        // linters) would otherwise keep reporting the previous contents.
        // Dynamically, so the save path does not statically import the LSP
        // client; by the time this runs the chunk is already loaded.
        if (lspOn && projectName && filePath) {
          void import("@/hooks/use-lsp").then((m) => m.notifyLspSave(projectName, filePath, text));
        }
      } catch { /* Silent — unsaved indicator persists */ }
    },
    [filePath, projectName, isExternalFile, lspOn, blame.refresh], // eslint-disable-line react-hooks/exhaustive-deps
  );

  function handleChange(value: string | undefined) {
    const val = value ?? "";
    setContent(val);
    latestContentRef.current = val;
    setUnsaved(true);
    if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
    if (isUntitled) {
      // Persist to metadata for localStorage survival
      saveTimerRef.current = setTimeout(() => {
        if (tabId) updateTab(tabId, { metadata: { ...metadata, unsavedContent: latestContentRef.current } });
      }, 2000);
    } else {
      saveTimerRef.current = setTimeout(() => saveFile(latestContentRef.current), 1000);
    }
  }

  // Save As completion — transitions untitled → saved file
  const handleSaveAs = useCallback(async (targetPath: string, savedText: string) => {
    try {
      // Clear any pending metadata persistence timer to prevent race condition
      if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
      await api.put("/api/fs/write", { path: targetPath, content: savedText });
      if (tabId) {
        // Close old untitled tab and open as proper file tab
        const { closeTab, openTab } = usePanelStore.getState();
        closeTab(tabId);
        openTab({
          type: "editor",
          title: basename(targetPath),
          projectId: null,
          metadata: { filePath: targetPath },
          closable: true,
        });
      }
      setUnsaved(false);
      setShowSaveAs(false);
    } catch { /* silent — user can retry */ }
  }, [tabId]);

  // Jump to line when metadata.lineNumber is set (e.g. from search panel or chat file:line refs)
  const lineNumber = metadata?.lineNumber as number | undefined;
  const endLine = metadata?.endLine as number | undefined;
  const revealAt = metadata?.revealAt as number | undefined;
  // A search result: the matched text itself, selected (1-based UTF-16 columns, end exclusive).
  const selection = parseSelectionTarget(metadata?.selection);
  const selLine = selection?.line;
  const selColumn = selection?.column;
  const selEndColumn = selection?.endColumn;

  // Reveal/select the target line(s). Re-runs on revealAt change so an already-open
  // tab jumps to a newly-clicked line; selects the full range when endLine is set.
  const revealTarget = useCallback(() => {
    const editor = editorRef.current;
    if (!editor) return;
    if (selLine && selColumn && selEndColumn) {
      applyEditorSelection(editor, { line: selLine, column: selColumn, endColumn: selEndColumn });
      return;
    }
    if (!lineNumber || lineNumber <= 0) return;
    editor.revealLineInCenter(lineNumber);
    editor.setPosition({ lineNumber, column: 1 });
    if (endLine && endLine >= lineNumber) {
      const model = editor.getModel();
      const lastLine = model?.getLineCount() ?? lineNumber;
      const selEnd = Math.min(endLine, lastLine);
      const endColumn = model?.getLineMaxColumn(selEnd) ?? 1;
      editor.setSelection({ startLineNumber: lineNumber, startColumn: 1, endLineNumber: selEnd, endColumn });
    }
    editor.focus();
  }, [lineNumber, endLine, selLine, selColumn, selEndColumn]);
  // What the tab was last asked to jump to: a remounted editor must not jump there again.
  const revealStamp = [revealAt, lineNumber, endLine, selLine, selColumn, selEndColumn].join("|");
  const revealStampRef = useRef(revealStamp);
  revealStampRef.current = revealStamp;
  // The mount handler below is memoised on `isSql` alone, so it reads the target through this.
  const revealTargetRef = useRef(revealTarget);
  revealTargetRef.current = revealTarget;

  useEffect(() => {
    if (revealAt == null) return;
    revealTarget();
    const kept = keptCodeRef.current;
    if (kept && editorRef.current) firstReveal(kept.tabId, kept.file, revealStampRef.current);
  }, [revealAt, revealTarget]);

  /**
   * Monaco's own TypeScript worker is not a fallback *beside* a real server — it is a
   * slower, single-file second answer, and two answers is what put "Loading…" under a hover
   * the server had already given. With no server coming it is the only answer there is, and
   * unregistering it left a fresh desktop install and every phone with nothing at all.
   *
   * An effect rather than a line in the mount handler: the setting can be toggled while an
   * editor is open, and this has to follow it.
   */
  useEffect(() => {
    const monaco = mounted?.monaco;
    if (!monaco) return;
    applyBuiltinTypeScript(
      lspWanted,
      monaco.languages.typescript.typescriptDefaults,
      monaco.languages.typescript.javascriptDefaults,
    );
  }, [mounted, lspWanted]);

  const handleEditorMount: OnMount = useCallback((editor, monaco) => {
    editorRef.current = editor;
    monacoInstanceRef.current = monaco;
    setMounted({ editor, monaco });
    reserveLightbulbGutter(editor, monaco);
    // The target as it is now: a tab can be asked for a line before its editor first mounts,
    // as when the AI's open_file switches a page in preview to its code.
    const kept = keptCodeRef.current;
    if (kept) {
      const key = `code\n${kept.file}`;
      const at = getView<MonacoType.editor.ICodeEditorViewState>(kept.tabId, key);
      if (at) editor.restoreViewState(at);
      // Saved as the reader moves: by the time of a dispose the model may be gone, and Code is
      // left from the toolbar and from the AI's open_file alike.
      const save = () => {
        if (editor.getLayoutInfo().height > 0) setView(kept.tabId, key, editor.saveViewState());
      };
      editor.onDidScrollChange(save);
      editor.onDidChangeCursorPosition(save);
    }
    editor.onDidDispose(() => { if (editorRef.current === editor) editorRef.current = null; });
    setTimeout(() => {
      if (!kept || firstReveal(kept.tabId, kept.file, revealStampRef.current)) revealTargetRef.current();
    }, 100);
    // Ctrl+S → Save As for untitled tabs
    if (isUntitled) {
      editor.addCommand(
        monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS,
        () => setShowSaveAs(true),
      );
    }
    editor.addCommand(
      monaco.KeyMod.Alt | monaco.KeyCode.KeyZ,
      () => {
        // Read the breakpoint at press time: which of the two prefs this editor
        // is showing depends on the viewport, and the binding outlives a resize.
        const settings = useSettingsStore.getState();
        if (isMobileDevice()) settings.toggleMobileWordWrap();
        else settings.toggleWordWrap();
      },
    );
    editor.addCommand(
      monaco.KeyMod.Alt | monaco.KeyCode.KeyB,
      () => {
        const settings = useSettingsStore.getState();
        if (!settings.minimalMode) settings.toggleInlineBlame();
      },
    );
    // Register CodeLens for inline Run buttons on .sql files (scoped to this editor's model)
    if (isSql) {
      // Ctrl/Cmd+Enter → run statement at cursor
      editor.addAction({
        id: "run-sql-at-cursor",
        label: "Run Statement at Cursor",
        keybindings: [monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter],
        run: (ed) => {
          const pos = ed.getPosition();
          if (!pos) return;
          const stmt = getStatementAtCursor(ed.getValue(), pos.lineNumber, sqlDialectRef.current);
          if (stmt) runSqlRef.current(stmt);
        },
      });

      codeLensDisposable.current.forEach((d) => d.dispose());
      codeLensDisposable.current = [];

      const thisModel = editor.getModel();
      const cmdId = editor.addCommand(0, (_accessor: unknown, sql: string) => {
        if (sql) runSqlRef.current(sql);
      });

      if (cmdId && thisModel) {
        const provider = monaco.languages.registerCodeLensProvider("sql", {
          provideCodeLenses: (model: MonacoType.editor.ITextModel) => {
            // Only provide lenses for THIS editor's model, not all SQL models
            if (model !== thisModel) return { lenses: [], dispose: () => {} };

            const lenses: MonacoType.languages.CodeLens[] = [];

            const addLens = (line: number, stmt: string, title = "\u25B7 Run") => {
              const trimmed = stmt.trim();
              if (!trimmed) return;
              lenses.push({
                range: { startLineNumber: line, startColumn: 1, endLineNumber: line, endColumn: 1 },
                command: { id: cmdId, title, arguments: [trimmed] },
              });
            };

            // Transaction block tracking: group BEGIN...COMMIT into single Run Transaction
            const txPattern = /^(BEGIN|COMMIT|ROLLBACK|END)(;|\s|$)/i;
            let txBlockStartLine = -1;
            let txBlockStmts: string[] = [];

            for (const { sql, run, startLine } of splitSqlStatementsWithLines(model.getValue(), sqlDialectRef.current)) {
              const isTxStart = /^BEGIN(;|\s|$)/i.test(sql);
              const isTxEnd = /^(COMMIT|ROLLBACK|END)(;|\s|$)/i.test(sql);

              if (txBlockStartLine === -1 && isTxStart) {
                // Start collecting transaction block
                txBlockStartLine = startLine;
                txBlockStmts = [sql];
              } else if (txBlockStartLine > -1) {
                txBlockStmts.push(sql);
                // Individual Run for non-tx-control statements inside block
                if (!isTxEnd && !txPattern.test(sql)) {
                  addLens(startLine, run);
                }
                if (isTxEnd) {
                  // Complete block — add Run Transaction at BEGIN line
                  addLens(txBlockStartLine, txBlockStmts.join("\n"), "\u25B7 Run Transaction");
                  txBlockStartLine = -1;
                  txBlockStmts = [];
                }
              } else {
                addLens(startLine, run);
              }
            }
            // Unclosed transaction block — still offer Run Transaction
            if (txBlockStartLine > -1 && txBlockStmts.length > 1) {
              addLens(txBlockStartLine, txBlockStmts.join("\n"), "\u25B7 Run Transaction");
            }
            return { lenses, dispose: () => {} };
          },
        });
        codeLensDisposable.current.push(provider);

        // Folding ranges for BEGIN...COMMIT/ROLLBACK/END blocks
        const foldingProvider = monaco.languages.registerFoldingRangeProvider("sql", {
          provideFoldingRanges: (model: MonacoType.editor.ITextModel) => {
            if (model !== thisModel) return [];
            const ranges: MonacoType.languages.FoldingRange[] = [];
            const lineCount = model.getLineCount();
            const beginStack: number[] = [];
            for (let i = 1; i <= lineCount; i++) {
              const line = model.getLineContent(i).trim();
              if (/^BEGIN(;|\s|$)/i.test(line)) {
                beginStack.push(i);
              } else if (/^(COMMIT|ROLLBACK|END)(;|\s|$)/i.test(line) && beginStack.length > 0) {
                const startLine = beginStack.pop()!;
                ranges.push({ start: startLine, end: i, kind: monaco.languages.FoldingRangeKind.Region });
              }
            }
            return ranges;
          },
        });
        codeLensDisposable.current.push(foldingProvider);
      }
    }
  }, [isSql]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!inlineContent && !isUntitled && (!filePath || (!isExternalFile && !projectName))) {
    return (
      <div className="flex items-center justify-center h-full text-text-secondary text-sm">
        No file selected.
      </div>
    );
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full gap-2 text-text-secondary">
        <Loader2 className="size-5 animate-spin" />
        <span className="text-sm">Loading file...</span>
      </div>
    );
  }

  if (error) {
    return (
      <div className="flex items-center justify-center h-full text-error text-sm">{error}</div>
    );
  }

  if (isImage) return <Suspense fallback={<LoadingSpinner />}><ImagePreview filePath={filePath!} projectName={projectName!} /></Suspense>;
  if (isPdf) return <Suspense fallback={<LoadingSpinner />}><PdfPreview filePath={filePath!} projectName={projectName!} /></Suspense>;
  if (isDocx) return <Suspense fallback={<LoadingSpinner />}><DocxPreview filePath={filePath!} projectName={projectName} /></Suspense>;
  if (isXlsx) return <Suspense fallback={<LoadingSpinner />}><XlsxPreview filePath={filePath!} projectName={projectName} /></Suspense>;
  if (isVideo) return <Suspense fallback={<LoadingSpinner />}><VideoPreview filePath={filePath!} projectName={projectName!} /></Suspense>;
  if (isAudio) return <Suspense fallback={<LoadingSpinner />}><AudioPreview filePath={filePath!} projectName={projectName!} /></Suspense>;

  if (encoding === "base64") {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-3 text-text-secondary">
        <FileWarning className="size-10 text-text-subtle" />
        <p className="text-sm">This file is a binary format and cannot be displayed.</p>
        <p className="text-xs text-text-subtle">{filePath}</p>
      </div>
    );
  }

  /** SQL connection picker bar (shared between breadcrumb and standalone) */
  const sqlPickerBar = isSql ? (
    <div className="shrink-0 flex items-center gap-1 px-2 border-l border-border">
      <Database className="size-3 text-muted-foreground" />
      <select
        value={sqlConnId ?? ""}
        onChange={(e) => { const v = Number(e.target.value); if (v) handleSqlConnChange(v); }}
        className="h-5 text-[10px] bg-transparent border border-border rounded px-1 text-foreground outline-none max-w-[140px]"
        title="Select connection for autocomplete"
      >
        <option value="">Connection…</option>
        {connections.map((c) => <option key={c.id} value={c.id}>{c.name}</option>)}
      </select>
      <button
        type="button"
        onClick={handleRunInDbViewer}
        disabled={!selectedSqlConn}
        className="p-0.5 rounded text-muted-foreground hover:text-primary disabled:opacity-30 transition-colors"
        title="Run SQL"
      >
        <Play className="size-3.5" />
      </button>
      {selectedSqlConn && (
        <button
          type="button"
          onClick={() => updateConnection(selectedSqlConn.id, { readonly: selectedSqlConn.readonly ? 0 : 1 })}
          className={`flex items-center gap-0.5 px-1 py-0.5 rounded text-[10px] transition-colors ${
            selectedSqlConn.readonly
              ? "text-muted-foreground hover:text-foreground"
              : "bg-destructive/15 text-destructive"
          }`}
          title={selectedSqlConn.readonly ? "Readonly — click to allow writes" : "WRITE mode — click to enable readonly"}
        >
          {selectedSqlConn.readonly ? <ShieldCheck className="size-3" /> : <><ShieldOff className="size-3" /><span className="font-medium">WRITE</span></>}
        </button>
      )}
    </div>
  ) : null;

  return (
    <div
      ref={containerRef}
      data-onboarding="file"
      className="flex flex-col h-full w-full overflow-hidden"
      style={mobileHeight ? { height: `${mobileHeight}px`, maxHeight: `${mobileHeight}px` } : undefined}
    >
      {/* Renders nothing — it is the language server, mounted only when asked. */}
      {lspOn && mounted && filePath && projectName && (
        <Suspense fallback={null}>
          <EditorLanguageService
            editor={mounted.editor}
            monaco={mounted.monaco}
            projectName={projectName}
            filePath={filePath}
            onState={handleLspState}
          />
        </Suspense>
      )}
      {/* Inline content toolbar (cell viewer mode) */}
      {inlineContent != null && canBeautifyInline && (
        <div className="flex items-center h-7 border-b border-border bg-background shrink-0 px-2 gap-2">
          <button type="button" onClick={handleBeautifyInline}
            className="text-[10px] px-2 py-0.5 rounded border border-border hover:bg-muted transition-colors text-foreground">
            {isBeautified ? "Raw" : "Beautify"}
          </button>
        </div>
      )}
      {/* Breadcrumb + Toolbar bar — desktop only */}
      {!isHtml && filePath && projectName && tabId && (
        <div className="hidden md:flex items-center h-7 border-b border-border bg-background shrink-0">
          <EditorBreadcrumb
            filePath={filePath}
            projectName={projectName}
            tabId={tabId}
            className="flex items-center flex-1 min-w-0 overflow-x-auto scrollbar-none px-2 gap-0.5"
          />
          {/* `lspWanted`, not `lspServable` alone: on a touch-only device no server
              runs whatever the setting says, so a chip there offers a switch that
              changes nothing — and turning it on hides the chip itself, leaving no
              way back to it. */}
          {lspServable && !isTouchOnly && (
            <LspStatus
              enabled={lspWanted}
              onToggle={setLspEnabled}
              status={lsp.status}
              diagnostics={lsp.diagnostics}
              onInstall={lsp.install}
            />
          )}
          <EditorLanguagePicker value={effectiveLanguage} onChange={handleLanguageChange} />
          {sqlPickerBar}
          <EditorToolbar
            ext={ext}
            mdMode={mdMode}
            onMdModeChange={setMdMode}
            csvMode={csvMode}
            onCsvModeChange={setCsvMode}
            wordWrap={wrapOn}
            onToggleWordWrap={toggleWrap}
            inlineBlame={inlineBlame}
            onToggleInlineBlame={canBlame ? toggleInlineBlame : undefined}
            blameStale={blame.stale}
            onRefresh={reloadFile}
            refreshing={refreshing}
            filePath={filePath}
            projectName={projectName}
            className="shrink-0 flex items-center gap-1 px-2"
          />
        </div>
      )}

      {/* Language + SQL toolbar for untitled / external files (no project breadcrumb) */}
      {!isHtml && inlineContent == null && tabId && (isUntitled || (filePath && !projectName)) && (
        <div className="hidden md:flex items-center h-7 border-b border-border bg-background shrink-0 px-2">
          <span className="text-xs text-muted-foreground truncate flex-1">
            {isUntitled ? `Untitled-${metadata?.untitledNumber ?? 1}` : (filePath ? basename(filePath) : "Untitled")}
          </span>
          <EditorLanguagePicker value={effectiveLanguage} onChange={handleLanguageChange} />
          {sqlPickerBar}
        </div>
      )}

      {isHtml && filePath && (
        <HtmlPreviewToolbar mode={htmlMode} onModeChange={(mode) => {
          if (mode === "edit") setHtmlCodeOpened(true);
          setHtmlMode(mode);
        }}
          onRefresh={() => { setHtmlMode("preview"); setHtmlRevision((value) => value + 1); }} unsaved={unsaved}
          onReloadCode={reloadFile} refreshing={refreshing}
          breadcrumb={projectName && tabId ? <EditorBreadcrumb filePath={filePath} projectName={projectName} tabId={tabId} className="flex items-center min-w-0 overflow-x-auto scrollbar-none gap-0.5" /> : <span className="truncate text-xs text-muted-foreground">{basename(filePath)}</span>}
          filePath={filePath} projectName={projectName} wordWrap={wrapOn} onToggleWordWrap={toggleWrap}
          inlineBlame={inlineBlame} onToggleInlineBlame={canBlame ? toggleInlineBlame : undefined}
          language={effectiveLanguage} onLanguageChange={handleLanguageChange}
          lspEnabled={lspWanted} onToggleLsp={lspServable && !isTouchOnly ? setLspEnabled : undefined} />
      )}

      {/* Content area */}
      {mounted && !htmlPreviewVisible && !(isCsv && csvMode === "table") && !(isMarkdown && mdMode === "preview") && (
        <>
          <EditorSelectionContext editor={mounted.editor} monaco={mounted.monaco} filePath={filePath ?? "Untitled"} projectName={projectName} />
          {/* An untitled buffer is no file the AI could edit. */}
          {filePath && <EditorFixWithAi editor={mounted.editor} monaco={mounted.monaco} filePath={filePath} projectName={projectName} />}
        </>
      )}
      {htmlPreviewVisible && filePath && (
        <HtmlPreview filePath={filePath} projectName={projectName} revision={htmlRevision} tabId={tabId} />
      )}
      {htmlPreviewVisible && !htmlCodeOpened ? null : isCsv && csvMode === "table" ? (
        <Suspense fallback={<div className="flex items-center justify-center h-full"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>}>
          <div ref={csvScrollRef} className="contents">
            <CsvPreview content={content ?? ""} onContentChange={handleChange} wordWrap={wrapOn} view={tabId ? { tabId, key: `csv-rows\n${keptFile}` } : undefined} />
          </div>
        </Suspense>
      ) : isMarkdown && mdMode === "preview" ? (
        <div ref={mdScrollRef} className="contents">
          <MarkdownPreview content={content ?? ""} projectName={projectName} filePath={filePath} tabId={tabId} held={metadata?.fromCard === true}
            ready={!loading && !error && loadedFile === `${projectName}:${filePath}` && inlineContent == null && !isUntitled} />
        </div>
      ) : (
        <div className={htmlPreviewVisible ? "hidden" : "flex-1 overflow-hidden min-h-0"}>
          <Editor
            height="100%"
            key={effectiveLanguage}
            language={effectiveLanguage}
            // Before, not on, mount: the model is created with its language
            // id first, and a model created against an unregistered id is
            // plaintext for good.
            beforeMount={(monaco) => {
              prepareMonacoTheme(monaco);
              registerDotenvLanguage(monaco);
            }}
            value={content ?? ""}
            onChange={inlineContent != null ? undefined : handleChange}
            onMount={handleEditorMount}
            theme={monacoTheme}
            options={{
              // Off by default in standalone Monaco, and it is the only place the
              // code-action lightbulb can go when the line has no room for it —
              // without it that bulb is drawn nowhere.
              glyphMargin: true,
              // reserveLightbulbGutter() widens that margin by a lane so the bulb
              // can sit centred; three digits instead of Monaco's five give the
              // width back, so the code starts where it did.
              lineNumbersMinChars: 3,
              fontSize: EDITOR_FONT_SIZE,
              fontFamily: EDITOR_FONT_FAMILY,
              fontLigatures: EDITOR_FONT_LIGATURES,
              wordWrap: wrapOn ? "on" : "off",
              minimap: { enabled: false },
              scrollBeyondLastLine: false,
              automaticLayout: true,
              lineNumbers: "on",
              folding: true,
              bracketPairColorization: { enabled: true },
              readOnly: inlineContent != null,

              // VS Code's defaults for the things a language server drives.
              // Monaco ships several of these off, which makes real
              // intelligence look absent even once a server is answering.
              quickSuggestions: { other: true, comments: false, strings: false },
              suggestOnTriggerCharacters: true,
              acceptSuggestionOnEnter: "on",
              suggestSelection: "first",
              parameterHints: { enabled: true },
              inlayHints: { enabled: "on" },
              // Standalone Monaco hardcodes its themes' `semanticHighlighting`
              // to false and the default here follows the theme, so this is the
              // only switch that turns server token colouring on at all.
              "semanticHighlighting.enabled": true,
              // Sticky scroll costs a row of vertical space, which is free on a
              // desktop and expensive on a phone.
              stickyScroll: { enabled: !isMobile },
              // The peek and references widgets are how a cross-file result is
              // read; the default height shows barely two lines.
              peekWidgetDefaultFocus: "editor",
            }}
            loading={<Loader2 className="size-5 animate-spin text-text-subtle" />}
          />
        </div>
      )}

      {/* Inline SQL result panel */}
      {isSql && (sqlResult || sqlError || sqlLoading) && (
        <SqlResultPanel
          result={sqlResult} error={sqlError} loading={sqlLoading}
          connName={selectedSqlConn?.name}
          onClose={() => { setSqlResult(null); setSqlError(null); setSqlLoading(false); }}
          onOpenInTab={openSqlResultInTab}
        />
      )}

      {/* Mobile toolbar — bottom, like terminal */}
      {isMobile && !htmlPreviewVisible && (
        <EditorMobileToolbar
          editorRef={editorRef}
          readOnly={inlineContent != null}
          wrapOn={wrapOn}
          onToggleWrap={toggleWrap}
        />
      )}

      {/* Save As dialog for untitled tabs */}
      {showSaveAs && (
        <SaveAsDialog
          open={showSaveAs}
          defaultName={`Untitled-${metadata?.untitledNumber ?? 1}`}
          content={latestContentRef.current}
          onSave={handleSaveAs}
          onCancel={() => setShowSaveAs(false)}
        />
      )}
    </div>
  );
});

/** Inline SQL result panel — shows query results below the editor */
function SqlResultPanel({ result, error, loading, connName, onClose, onOpenInTab }: {
  result: DbQueryResult | null;
  error: string | null;
  loading: boolean;
  connName?: string;
  onClose: () => void;
  onOpenInTab: () => void;
}) {
  const tableData = useMemo(() => (
    result?.changeType === "select" && result.rows.length > 0
      ? { columns: result.columns, rows: result.rows }
      : null
  ), [result]);

  const querySchema = useMemo<GridColumnSchema[]>(() => (
    (result?.columns ?? []).map((c) => ({ name: c, type: "text", nullable: true, pk: false, defaultValue: null }))
  ), [result?.columns]);

  const [panelHeight, setPanelHeight] = useState(250);
  const handleDrag = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = panelHeight;
    // The handle's own document — the editor may be living in a PiP window,
    // where the main document never sees these pointer events.
    const doc = e.currentTarget.ownerDocument;
    const onMove = (ev: MouseEvent) => setPanelHeight(Math.max(80, startH + (startY - ev.clientY)));
    const onUp = () => { doc.removeEventListener("mousemove", onMove); doc.removeEventListener("mouseup", onUp); };
    doc.addEventListener("mousemove", onMove);
    doc.addEventListener("mouseup", onUp);
  }, [panelHeight]);

  return (
    <div className="shrink-0 border-t border-border flex flex-col" style={{ height: panelHeight }}>
      {/* Resize handle */}
      <div onMouseDown={handleDrag}
        className="shrink-0 h-1.5 cursor-row-resize bg-border/50 hover:bg-primary/30 flex items-center justify-center transition-colors">
        <GripHorizontal className="size-3 text-muted-foreground/50" />
      </div>
      {/* Title bar */}
      <div className="flex items-center gap-2 px-2 py-1 bg-muted/50 border-b border-border shrink-0">
        <Database className="size-3 text-muted-foreground" />
        <span className="text-xs font-medium text-foreground truncate flex-1">
          {connName ? `${connName} · Results` : "Query Results"}
          {result?.executionTimeMs != null && <span className="text-muted-foreground ml-1.5 font-normal">{result.executionTimeMs}ms</span>}
        </span>
        <button type="button" onClick={onOpenInTab} title="Open in DB Viewer tab"
          className="flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] text-muted-foreground hover:text-foreground hover:bg-muted transition-colors">
          <ExternalLink className="size-3" />
          <span className="hidden sm:inline">Open in Tab</span>
        </button>
        <button type="button" onClick={onClose} title="Close results"
          className="p-0.5 rounded text-muted-foreground hover:text-foreground transition-colors">
          <X className="size-3" />
        </button>
      </div>

      {/* Content */}
      <div className="flex-1 overflow-hidden min-h-0">
        {loading && (
          <div className="flex items-center justify-center h-full">
            <Loader2 className="size-4 animate-spin text-muted-foreground" />
          </div>
        )}
        {error && <div className="px-3 py-2 text-xs text-destructive bg-destructive/5">{error}</div>}
        {result?.changeType === "modify" && (
          <div className="px-3 py-2 text-xs text-success">
            {result.rowsAffected} row(s) affected
          </div>
        )}
        {tableData && (
          <GlideDataGrid
            columns={tableData.columns} rows={tableData.rows}
            schema={querySchema} loading={false}
            readOnly
            connectionName={connName}
          />
        )}
        {result?.changeType === "select" && result.rows.length === 0 && (
          <div className="px-3 py-2 text-xs text-muted-foreground">No results</div>
        )}
      </div>
    </div>
  );
}

function LoadingSpinner() {
  return <div className="flex items-center justify-center h-full"><Loader2 className="size-5 animate-spin text-text-subtle" /></div>;
}
