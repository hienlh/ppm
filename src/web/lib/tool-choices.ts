/**
 * What the reader opened or closed on a tool's line, kept outside it: the message is drawn again
 * under another id when its turn ends and when history is read back, which mounts its lines anew.
 */
import { useCallback, useState } from "react";

const choices = new Map<string, boolean>();
const MAX_CHOICES = 200;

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
  return [own ?? fallback, choose, own !== undefined] as const;
}
