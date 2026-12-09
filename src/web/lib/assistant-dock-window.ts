/**
 * The PPM Assistant's right-hand side panel, as plain data and decisions.
 *
 * On a desktop the Assistant is still a tab in a `tab-host` window (its `__win__:` panel, its
 * window record, its persistence and the window reconcile all stay as they were), but a window
 * whose payload carries `assistantDock: true` is not drawn by the window layer: the app shell
 * draws it as a fixed column on the right (`AssistantSideDock`) and the editor area shrinks
 * beside it. Hidden is the window's own `minimized` state, which leaves a narrow strip behind.
 *
 * Kept free of React and of the stores so the window store, the layer, the dock and the tests
 * can all import it without import cycles.
 */

/** The payload key that turns an Assistant window into the side panel. */
export const ASSISTANT_DOCK_KEY = "assistantDock";
/** The payload key holding the panel's width in CSS pixels. */
export const ASSISTANT_DOCK_WIDTH_KEY = "dockWidth";

/** The Assistant's tab id (`deriveTabId("assistant")`), repeated here so this module stays a leaf. */
export const ASSISTANT_DOCK_TAB_ID = "assistant";

export const DOCK_WIDTH = {
  min: 320,
  max: 720,
  initial: 440,
  /** What the editor area keeps at least, whatever the panel asks for. */
  editorMin: 480,
} as const;

/** The strip a hidden panel leaves: 36px, room for 24px icon buttons (design guidelines rule 3). */
export const DOCK_STRIP_WIDTH = 36;

interface WindowLike {
  kind: string;
  state?: string;
  payload?: Record<string, unknown>;
}

export function isAssistantDockWindow(win: WindowLike | undefined | null): boolean {
  return !!win && win.kind === "tab-host" && win.payload?.[ASSISTANT_DOCK_KEY] === true;
}

/**
 * How many windows count against the floating window cap: every window but the side panel, which
 * the app shell draws outside the window layer and so takes none of its z band. Counting it would
 * let a hidden panel use up a slot nobody can see, and at the cap make `open()` raise it instead
 * of the window asked for.
 */
export function floatingWindowCount(windows: Record<string, WindowLike> | readonly WindowLike[]): number {
  return Object.values(windows).filter((w) => !isAssistantDockWindow(w)).length;
}

/** The Assistant's dock window among `windows`, if there is one. */
export function findAssistantDockWindow<W extends WindowLike>(windows: Record<string, W>): W | undefined {
  return Object.values(windows).find(isAssistantDockWindow);
}

/**
 * The panel width to draw: the saved one, kept between the bounds and leaving the editor its
 * minimum. `rowWidth` is the width the editor area and the panel share; unknown (0) means "not
 * measured yet", and only the fixed bounds apply.
 */
export function clampDockWidth(wanted: unknown, rowWidth = 0): number {
  const asked = typeof wanted === "number" && Number.isFinite(wanted) ? wanted : DOCK_WIDTH.initial;
  let width = Math.min(DOCK_WIDTH.max, Math.max(DOCK_WIDTH.min, Math.round(asked)));
  if (rowWidth > 0) width = Math.min(width, rowWidth - DOCK_WIDTH.editorMin);
  return Math.max(DOCK_WIDTH.min, width);
}

/** Where the user keeps the Assistant on this device: the side panel, or a tab in the grid. */
export type AssistantPlacement = "side" | "grid";

export function parsePlacement(raw: unknown): AssistantPlacement {
  return raw === "grid" ? "grid" : "side";
}

export type AssistantToggleAction =
  /** Open the Assistant the ordinary way (a phone's tab; the first open on a desktop). */
  | "open"
  /** The panel is hidden: show it. */
  | "show"
  /** The panel is on screen: hide it. */
  | "hide"
  /** The user keeps the Assistant as a grid tab: bring that tab forward. */
  | "focus-tab"
  /** It is a grid tab although the user keeps it in the panel (it came back from a phone-sized layout): move it in. */
  | "to-side";

/**
 * What Ctrl+J, the rail button and the hidden strip do. One decision for all three, so they can
 * never disagree.
 */
export function decideAssistantToggle(input: {
  mobile: boolean;
  dock: "none" | "shown" | "hidden";
  inGrid: boolean;
  placement: AssistantPlacement;
}): AssistantToggleAction {
  if (input.mobile) return "open";
  if (input.dock === "shown") return "hide";
  if (input.dock === "hidden") return "show";
  if (input.inGrid) return input.placement === "side" ? "to-side" : "focus-tab";
  return "open";
}

/**
 * Persisted windows from an older version: an Assistant window that was a floating window becomes
 * the side panel once, so nobody has to find the new home by hand. `assistantWindowIds` are the
 * windows whose saved panel holds the Assistant's tab. A window already marked either way is left
 * alone (`false` would be a user's own floating choice).
 */
export function migrateAssistantWindows<W extends { id: string; kind: string; payload?: Record<string, unknown> }>(
  saved: W[],
  assistantWindowIds: ReadonlySet<string>,
  placement: AssistantPlacement,
): W[] {
  if (placement !== "side") return saved;
  return saved.map((w) => {
    if (w.kind !== "tab-host" || !assistantWindowIds.has(w.id)) return w;
    if (typeof w.payload?.[ASSISTANT_DOCK_KEY] === "boolean") return w;
    return { ...w, payload: { ...w.payload, [ASSISTANT_DOCK_KEY]: true } };
  });
}

// ---------------------------------------------------------------------------
// Placement, per device (localStorage only, like the editor's lspEnabled): a desktop keeping the
// Assistant in its panel must not move it on a phone, and the other way round.
// ---------------------------------------------------------------------------

const PLACEMENT_KEY = "ppm-assistant-placement";

export function readAssistantPlacement(): AssistantPlacement {
  try {
    return parsePlacement(localStorage.getItem(PLACEMENT_KEY));
  } catch {
    return "side";
  }
}

export function writeAssistantPlacement(placement: AssistantPlacement): void {
  try {
    localStorage.setItem(PLACEMENT_KEY, placement);
  } catch {
    /* storage disabled: the choice lasts for this page only */
  }
}
