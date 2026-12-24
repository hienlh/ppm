/**
 * What the reader opened or closed on a tool's line, kept outside it: the message is drawn again
 * under another id when its turn ends and when history is read back, which mounts its lines anew.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { useChatViewMode } from "@/stores/chat-view-mode-store";

const choices = new Map<string, boolean>();
const MAX_CHOICES = 200;

// A line on screen resets itself; this also forgets the choices of the look that is not being drawn.
useChatViewMode.subscribe(({ mode }, { mode: before }) => {
  const verbose = (mode === "verbose") !== (before === "verbose");
  const thinking = (mode !== "normal") !== (before !== "normal");
  for (const key of choices.keys()) if (key.includes("thinking:") ? thinking : verbose) choices.delete(key);
});

/** For tests, which reuse call ids across files. */
export function forgetToolChoices(): void {
  choices.clear();
}

/**
 * `[value, choose, chosen]`: the reader's choice for `key`, else `fallback`, which may change with the
 * call's state. `choose(undefined)` gives the choice up.
 */
export function useToolChoice(key: string | undefined, fallback: boolean) {
  const [own, setOwn] = useState(() => (key ? choices.get(key) : undefined));
  const choose = useCallback((value: boolean | undefined) => {
    setOwn(value);
    if (!key) return;
    choices.delete(key);
    if (value === undefined) return;
    choices.set(key, value);
    if (choices.size > MAX_CHOICES) choices.delete(choices.keys().next().value!);
  }, [key]);
  // A key made from text that is still arriving grows with it: the choice follows.
  const last = useRef(key);
  useEffect(() => {
    const before = last.current;
    last.current = key;
    if (before === key || own === undefined) return;
    if (before) choices.delete(before);
    choose(own);
  }, [key, own, choose]);
  return [own ?? fallback, choose, own !== undefined] as const;
}
