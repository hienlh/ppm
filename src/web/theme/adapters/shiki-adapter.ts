import { createHighlighter, type Highlighter, type ThemedToken } from "shiki";
import type { PpmTheme } from "../types";
import { THEME_CHANGE_EVENT, getCurrentAppliedTheme } from "../apply-theme";
import { isChunkLoadError } from "../../lib/chunk-recovery";
import { offerReload } from "../../lib/stale-web-version";

/**
 * Shiki syntax-highlighting singleton. Replaces highlight.js for chat code
 * blocks. Preloads the built-in themes + common languages; loads others lazily.
 */

const BUILTIN_SHIKI_THEMES = ["github-dark-dimmed", "github-light", "one-dark-pro"];

const PRELOAD_LANGS = [
  "javascript", "typescript", "tsx", "jsx", "json", "shellscript", "bash",
  "python", "go", "rust", "sql", "yaml", "markdown", "html", "css", "docker",
];

/** Common aliases → shiki language id. */
const LANG_ALIASES: Record<string, string> = {
  js: "javascript",
  ts: "typescript",
  sh: "bash",
  shell: "bash",
  zsh: "bash",
  py: "python",
  rs: "rust",
  yml: "yaml",
  md: "markdown",
  dockerfile: "docker",
  golang: "go",
};

/** Whether a load was asked for: until then a theme is only noted, not loaded. */
let highlighterStarted = false;
// Sync handle to the resolved highlighter — lets warm code blocks highlight on
// their very first render instead of null→async→grow, which reflows the row and
// jerks the virtualized transcript while scrolling up. Null until the async
// createHighlighter settles (kicked off early via warmShiki).
let readyHighlighter: Highlighter | null = null;
let activeThemeName = "github-dark-dimmed";
let pendingTheme: string | Record<string, unknown> = activeThemeName;
const loadedLangs = new Set(PRELOAD_LANGS);
const loadedThemes = new Set(BUILTIN_SHIKI_THEMES);

// Bounded cache of rendered HTML keyed by theme|lang|code so a code block that
// remounts (scroll virtualization) gets its final markup synchronously.
const htmlCache = new Map<string, string>();
const HTML_CACHE_MAX = 600;
function cacheKey(code: string, lang: string, readable = false): string {
  return `${activeThemeName}::${readable ? "readable::" : ""}${lang}::${code}`;
}

/**
 * The built-in themes' token colours that fall under 4.5:1 on the chat's code card (diff line tints
 * included), darkened or lightened until they pass. An imported theme is drawn as it is.
 * Only the chat's code blocks ask for these.
 */
export const READABLE_COLORS: Record<string, Record<string, string>> = {
  "github-light": { "#6a737d": "#646c76", "#22863a": "#1f7b35", "#d73a49": "#c13442", "#e36209": "#b14c07" },
  "github-dark-dimmed": { "#768390": "#9ca6af", "#f47067": "#f6847c" },
  "one-dark-pro": { "#e06c75": "#e27880", "#5c6370": "#9398a1", "#f44747": "#f66c6c", "#7f848e": "#9398a0", "#be5046": "#d2857e" },
};

/** A token colour of the active theme as the chat's code card draws it. */
export function readableColor(color: string | undefined): string | undefined {
  return (color && READABLE_COLORS[activeThemeName]?.[color.toLowerCase()]) || color;
}

function renderHtml(hl: Highlighter, code: string, lang: string, readable: boolean): string {
  return hl.codeToHtml(code, {
    lang,
    theme: activeThemeName,
    ...(readable ? { colorReplacements: READABLE_COLORS[activeThemeName] } : null),
  });
}

/**
 * Loading the highlighter or a grammar can fail: the network drops, or PPM was upgraded under an
 * open tab and the chunk it names is gone from the server. A failure is never kept as the answer:
 * the load is tried `MAX_LOADS` times in all (one after another, shared by every block), and after
 * that a chunk that will not come offers a reload.
 */
const MAX_LOADS = 3;
/** The wait before PPM itself asks again, after the first and the second failure. */
const RETRY_MS = [2_000, 10_000];

interface Load {
  pending?: Promise<unknown>;
  failures: number;
  /** After a second failure, a block that asks before this is told the last error again. */
  notBefore: number;
  error?: unknown;
  timer?: ReturnType<typeof setTimeout>;
}
const loads = new Map<string, Load>();

function sharedLoad<T>(name: string, load: () => Promise<T>): Promise<T> {
  let state = loads.get(name);
  if (!state) loads.set(name, (state = { failures: 0, notBefore: 0 }));
  const s = state;
  if (s.pending) return s.pending as Promise<T>;
  if (s.failures >= MAX_LOADS || Date.now() < s.notBefore) return Promise.reject(s.error);
  clearTimeout(s.timer);
  const pending = load().then(
    (value) => {
      // Blocks drawn plain since the failure redraw themselves, once.
      if (s.failures && typeof window !== "undefined") window.dispatchEvent(new CustomEvent("ppm:shiki-theme-change"));
      s.failures = 0;
      return value;
    },
    (error: unknown) => {
      s.pending = undefined;
      // A grammar PPM does not have is an answer, not a failed load.
      if (name !== HIGHLIGHTER && !isChunkLoadError(error)) throw error;
      s.error = error;
      s.failures++;
      if (s.failures === 1) console.warn(`[shiki] could not load ${name}`, error);
      const wait = RETRY_MS[s.failures - 1];
      if (s.failures >= 2) s.notBefore = Date.now() + (wait ?? 0);
      if (s.failures < MAX_LOADS) s.timer = setTimeout(() => { s.notBefore = 0; void sharedLoad(name, load).catch(() => {}); }, wait);
      else if (isChunkLoadError(error)) offerReload("Code colours could not load", "Reload the page to get them back.");
      throw error;
    },
  );
  s.pending = pending;
  return pending;
}

const HIGHLIGHTER = "the highlighter";

/**
 * A grammar, loaded. False when PPM has none by that name; throws when its chunk did not arrive.
 */
async function loadGrammar(hl: Highlighter, lang: string): Promise<boolean> {
  if (loadedLangs.has(lang)) return true;
  if (missingLangs.has(lang)) return false;
  try {
    await sharedLoad(lang, () => hl.loadLanguage(lang as never));
    loadedLangs.add(lang);
    return true;
  } catch (error) {
    if (isChunkLoadError(error)) throw error;
    missingLangs.add(lang);
    return false;
  }
}
function cacheSet(key: string, html: string): void {
  if (htmlCache.size >= HTML_CACHE_MAX) {
    const oldest = htmlCache.keys().next().value;
    if (oldest !== undefined) htmlCache.delete(oldest);
  }
  htmlCache.set(key, html);
}

function getHighlighter(): Promise<Highlighter> {
  return sharedLoad(HIGHLIGHTER, () => {
    const requestedTheme = pendingTheme;
    highlighterStarted = true;
    return createHighlighter({
      themes: BUILTIN_SHIKI_THEMES,
      langs: PRELOAD_LANGS,
    }).then(async (hl) => {
      const name = typeof requestedTheme === "string" ? requestedTheme : requestedTheme.name;
      if (typeof name === "string" && !loadedThemes.has(name)) {
        try {
          await hl.loadTheme(requestedTheme as never);
          loadedThemes.add(name);
        } catch {
          // A broken imported theme must not leave a rejected singleton and
          // disable code highlighting for the rest of the browser session.
          if (activeThemeName === name) activeThemeName = "github-dark-dimmed";
        }
      }
      readyHighlighter = hl;
      return hl;
    });
  });
}

/**
 * Synchronous highlight for the common warm path: the highlighter is already
 * loaded and the language is preloaded (or cached). Returns null when it can't
 * highlight synchronously (cold highlighter, unloaded language) — the caller then
 * falls back to the async path. Never throws.
 */
export function highlightSync(code: string, lang?: string, readable = false): string | null {
  const resolvedLang = normalizeLang(lang) || "text";
  const key = cacheKey(code, resolvedLang, readable);
  const cached = htmlCache.get(key);
  if (cached !== undefined) return cached;
  if (!readyHighlighter) return null;
  const usable = missingLangs.has(resolvedLang) ? "text" : resolvedLang;
  if (usable !== "text" && !loadedLangs.has(usable)) return null;
  try {
    const html = renderHtml(readyHighlighter, code, usable, readable);
    cacheSet(key, html);
    return html;
  } catch {
    return null;
  }
}

/** Kick off highlighter creation early (idle) so first render isn't cold. */
export function warmShiki(): void {
  void getHighlighter().catch(() => { /* logged; a block asks again */ });
}

export function normalizeLang(lang?: string): string {
  const l = (lang || "").toLowerCase().trim();
  return LANG_ALIASES[l] ?? l;
}

/**
 * Highlight code to an HTML string using the active theme. Loads the language
 * on demand; falls back to plain text for unknown languages.
 */
export async function highlightToHtml(code: string, lang?: string, readable = false): Promise<string> {
  const hl = await getHighlighter();
  const asked = normalizeLang(lang) || "text";
  const usable = asked === "text" || (await loadGrammar(hl, asked)) ? asked : "text";
  const html = renderHtml(hl, code, usable, readable);
  cacheSet(cacheKey(code, asked, readable), html);
  return html;
}

// Languages a grammar was asked for and none exists, so a file of that type is not asked about
// again on every render.
const missingLangs = new Set<string>();

// Bounded like `htmlCache`: the session review asks for the same blocks on every redraw.
const tokenCache = new Map<string, ThemedToken[][]>();

function tokensFor(hl: Highlighter, code: string, lang: string): ThemedToken[][] {
  const key = cacheKey(code, lang);
  const cached = tokenCache.get(key);
  if (cached) return cached;
  const tokens = hl.codeToTokensBase(code, { lang: lang as never, theme: activeThemeName as never });
  if (tokenCache.size >= HTML_CACHE_MAX) {
    const oldest = tokenCache.keys().next().value;
    if (oldest !== undefined) tokenCache.delete(oldest);
  }
  tokenCache.set(key, tokens);
  return tokens;
}

/**
 * Syntax tokens line by line, coloured by the active theme, for a renderer that lays marks of its
 * own over the code (the session review's changed spans). Null while it cannot be done
 * synchronously: a cold highlighter, or a language not loaded yet.
 */
export function tokensSync(code: string, lang?: string): ThemedToken[][] | null {
  const resolvedLang = normalizeLang(lang) || "text";
  if (!readyHighlighter) return null;
  const usable = resolvedLang === "text" || missingLangs.has(resolvedLang) ? "text" : resolvedLang;
  if (usable !== "text" && !loadedLangs.has(usable)) return null;
  try {
    return tokensFor(readyHighlighter, code, usable);
  } catch {
    return null;
  }
}

/** `tokensSync`, after loading the highlighter and the language; plain text for an unknown one. */
export async function highlightToTokens(code: string, lang?: string): Promise<ThemedToken[][]> {
  const hl = await getHighlighter();
  const asked = normalizeLang(lang) || "text";
  const usable = asked === "text" || (await loadGrammar(hl, asked)) ? asked : "text";
  return tokensFor(hl, code, usable);
}

export function getActiveShikiTheme(): string {
  return activeThemeName;
}

/**
 * Point the adapter at a theme. Accepts a bundled name or raw VSCode theme
 * JSON (imported themes, Phase 3). Returns the resolved theme name.
 */
async function setActiveShikiTheme(shikiTheme: string | Record<string, unknown>): Promise<void> {
  pendingTheme = shikiTheme;
  if (!highlighterStarted) {
    const name = typeof shikiTheme === "string" ? shikiTheme : shikiTheme.name;
    if (typeof name === "string") activeThemeName = name;
    return;
  }
  const hl = await getHighlighter().catch(() => null);
  if (!hl) {
    // The next load starts with this theme.
    const name = typeof shikiTheme === "string" ? shikiTheme : shikiTheme.name;
    if (typeof name === "string") activeThemeName = name;
    return;
  }
  if (typeof shikiTheme === "string") {
    if (!loadedThemes.has(shikiTheme)) {
      try {
        await hl.loadTheme(shikiTheme as never);
        loadedThemes.add(shikiTheme);
      } catch {
        return; // keep current theme on failure
      }
    }
    activeThemeName = shikiTheme;
  } else {
    const name = (shikiTheme as { name?: string }).name;
    if (!name) return;
    if (!loadedThemes.has(name)) {
      try {
        await hl.loadTheme(shikiTheme as never);
        loadedThemes.add(name);
      } catch {
        return;
      }
    }
    activeThemeName = name;
  }
}

/** Resolve the shiki theme for a PpmTheme, defaulting by mode. */
function shikiThemeForPpm(theme: PpmTheme): string | Record<string, unknown> {
  if (theme.syntax?.shikiTheme) return theme.syntax.shikiTheme;
  return theme.mode === "light" ? "github-light" : "github-dark-dimmed";
}

let subscribed = false;

/**
 * Subscribe the adapter to theme changes. On each change, switch the active
 * shiki theme and re-emit a lightweight event so mounted code blocks re-render.
 * Idempotent — safe to call from multiple mounts.
 */
export function initShikiThemeSync(): void {
  if (subscribed || typeof window === "undefined") return;
  subscribed = true;
  const handler = (e: Event) => {
    const theme = (e as CustomEvent<PpmTheme>).detail;
    if (!theme) return;
    void setActiveShikiTheme(shikiThemeForPpm(theme)).then(() => {
      window.dispatchEvent(new CustomEvent("ppm:shiki-theme-change"));
    });
  };
  window.addEventListener(THEME_CHANGE_EVENT, handler);
  // Catch up to the theme already applied before this subscription.
  const applied = getCurrentAppliedTheme();
  if (applied) {
    void setActiveShikiTheme(shikiThemeForPpm(applied)).then(() => {
      window.dispatchEvent(new CustomEvent("ppm:shiki-theme-change"));
    });
  }
}
