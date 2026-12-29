/**
 * Where the reader was in each view of each open tab, for views that unmount and come back.
 * Lives as long as the tab: `ReparentingTab` forgets it on close.
 */
const views = new Map<string, Map<string, unknown>>();
/** Closed tabs: a passive cleanup or a timer can still write after `forgetTab`. */
const closed = new Set<string>();

/** The tab is open (again); called by `ReparentingTab`. */
export function keepTab(tabId: string): void {
  closed.delete(tabId);
}

export function getView<T>(tabId: string, key: string): T | undefined {
  return views.get(tabId)?.get(key) as T | undefined;
}

export function setView(tabId: string, key: string, value: unknown): void {
  if (closed.has(tabId)) return;
  let tab = views.get(tabId);
  if (!tab) views.set(tabId, (tab = new Map()));
  tab.set(key, value);
}

export function forgetTab(tabId: string): void {
  views.delete(tabId);
  closed.add(tabId);
}

/** True the first time a tab is asked to jump to this target; a later remount keeps the reader's place. */
export function firstReveal(tabId: string, file: string, target: string): boolean {
  const key = `reveal\n${file}`;
  if (getView(tabId, key) === target) return false;
  setView(tabId, key, target);
  return true;
}
