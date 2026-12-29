/**
 * Where the reader was in each view of each open tab, for views that unmount and come back.
 * Lives as long as the tab: `ReparentingTab` forgets it on close.
 */
const views = new Map<string, Map<string, unknown>>();

export function getView<T>(tabId: string, key: string): T | undefined {
  return views.get(tabId)?.get(key) as T | undefined;
}

export function setView(tabId: string, key: string, value: unknown): void {
  let tab = views.get(tabId);
  if (!tab) views.set(tabId, (tab = new Map()));
  tab.set(key, value);
}

export function forgetTab(tabId: string): void {
  views.delete(tabId);
}

/** True the first time a tab is asked to jump to this target; a later remount keeps the reader's place. */
export function firstReveal(tabId: string, file: string, target: string): boolean {
  const key = `reveal\n${file}`;
  if (getView(tabId, key) === target) return false;
  setView(tabId, key, target);
  return true;
}
