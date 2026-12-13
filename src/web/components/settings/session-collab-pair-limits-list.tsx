/**
 * Settings → Tools → Session collaboration, "Limits for one project or pair": a project or a pair
 * of chats may have its own number of automatic messages per count window (0 = no limit) instead
 * of "Messages per pair". Projects with their own limit are listed, and "Set for a project…" adds
 * one; pairs are every pair the server knows of (those that messaged each other, or have a limit),
 * shown as "title ↔ title" with how many messages they used in this window. Leaving a field empty,
 * or ✕, drops the override (`null`). Chat titles came from people or AIs and render as text.
 */
import { useCallback, useEffect, useId, useState } from "react";
import { X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { fetchPairLimits } from "@/lib/session-collab-client";
import {
  PAIR_LIMIT_OVERRIDE, parseLimitOverrideDraft, type SessionCollabPairLimits, type SessionCollabSettings,
} from "../../../shared/session-collab-settings";

type LimitPatch = Pick<SessionCollabSettings, "projectPairLimits" | "pairLimits">;

const FIELD = cn("w-20 min-w-0 rounded-md border border-border bg-surface px-2 text-sm text-text outline-none focus:border-ring", TEXT_CONTROL_HEIGHT);

export function SessionCollabPairLimitsList({ reloadKey, onSave }: {
  /** Changes when the window or the global limit changes, so the list is read again. */
  reloadKey: string;
  /** Saves through `PUT /api/settings/ai`; resolves once the answer landed (or failed and was reported). */
  onSave(patch: LimitPatch): Promise<unknown>;
}) {
  const [data, setData] = useState<SessionCollabPairLimits | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [added, setAdded] = useState<string[]>([]);

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const next = await fetchPairLimits(signal);
      if (signal?.aborted) return;
      setData(next);
      setError(null);
    } catch (e) {
      if (!signal?.aborted) setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    const ctrl = new AbortController();
    void load(ctrl.signal);
    return () => ctrl.abort();
  }, [load, reloadKey]);

  const save = async (patch: LimitPatch) => {
    await onSave(patch);
    await load();
  };

  if (error && !data) return <p className="px-4 py-3 text-xs text-error-ink" data-pair-limits-error="">Could not read the limits: {error}</p>;
  if (!data) return <p className="px-4 py-3 text-xs text-muted-foreground">Reading the limits…</p>;

  const shownProjects = data.projects.filter((p) => p.limit !== null || added.includes(p.name));
  const addable = data.projects.filter((p) => p.limit === null && !added.includes(p.name));
  const fallback = `${data.global}`;

  return (
    <div className="space-y-3 px-4 py-3" data-pair-limits="">
      <div>
        <span className="block text-sm">Limits for one project or pair</span>
        <span className="block text-xs text-muted-foreground">
          Automatic messages in {data.windowMinutes} minutes, in place of the {data.global} above. {PAIR_LIMIT_OVERRIDE.min}–{PAIR_LIMIT_OVERRIDE.max}; 0 means no limit. Empty uses the limit above.
          {!data.pairLimitOn && " Automatic messages between chats are not limited right now."}
        </span>
      </div>

      <section className="space-y-1.5" aria-label="Projects">
        <p className="text-[11.5px] font-medium text-text-3">Projects</p>
        {shownProjects.map((p) => (
          <LimitRow key={p.name} label={p.name} limit={p.limit} placeholder={fallback} data-pair-limit-project={p.name}
            onCommit={async (limit) => {
              if (limit === null) setAdded((a) => a.filter((n) => n !== p.name));
              if (limit !== p.limit) await save({ projectPairLimits: { [p.name]: limit } });
            }} />
        ))}
        {addable.length > 0 && (
          <select aria-label="Set a limit for a project" value="" onChange={(e) => e.target.value && setAdded((a) => [...a, e.target.value])}
            className={cn("w-full min-w-0 rounded-md border border-border bg-surface px-2 text-sm text-text-2 outline-none focus:border-ring md:w-64", TEXT_CONTROL_HEIGHT)}>
            <option value="">Set for a project…</option>
            {addable.map((p) => <option key={p.name} value={p.name}>{p.name}</option>)}
          </select>
        )}
      </section>

      <section className="space-y-1.5" aria-label="Pairs">
        <p className="text-[11.5px] font-medium text-text-3">Pairs</p>
        {data.pairs.length === 0 && <p className="text-xs text-muted-foreground">No two chats have messaged each other yet.</p>}
        {data.pairs.map((pair) => (
          <LimitRow key={pair.key} label={`${pair.titles[0] || "Untitled chat"} ↔ ${pair.titles[1] || "Untitled chat"}`}
            note={`${pair.project} · ${pair.used} used in this window`} limit={pair.limit} placeholder={fallback} data-pair-limit-pair={pair.key}
            onCommit={async (limit) => { if (limit !== pair.limit) await save({ pairLimits: { [pair.key]: limit } }); }} />
        ))}
      </section>
    </div>
  );
}

function LimitRow({ label, note, limit, placeholder, onCommit, ...rest }: {
  label: string;
  note?: string;
  limit: number | null;
  placeholder: string;
  onCommit(limit: number | null): Promise<void>;
  "data-pair-limit-project"?: string;
  "data-pair-limit-pair"?: string;
}) {
  const id = useId();
  const shown = limit === null ? "" : String(limit);
  const [draft, setDraft] = useState(shown);
  const [busy, setBusy] = useState(false);
  useEffect(() => setDraft(shown), [shown]);

  const commit = async (value: number | null) => {
    setBusy(true);
    try {
      await onCommit(value);
    } finally {
      setBusy(false);
    }
  };
  const onBlur = () => {
    const parsed = parseLimitOverrideDraft(draft);
    if (parsed === undefined) { setDraft(shown); return; }
    setDraft(parsed === null ? "" : String(parsed));
    void commit(parsed);
  };

  return (
    <div {...rest} className="flex items-center gap-2">
      <label htmlFor={id} className="min-w-0 flex-1">
        <span className="block truncate text-sm" title={label}>{label}</span>
        {note && <span className="block truncate text-xs text-muted-foreground">{note}</span>}
      </label>
      <input id={id} type="number" inputMode="numeric" min={PAIR_LIMIT_OVERRIDE.min} max={PAIR_LIMIT_OVERRIDE.max} step={1}
        value={draft} placeholder={placeholder} disabled={busy} onChange={(e) => setDraft(e.target.value)} onBlur={onBlur}
        onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }} className={FIELD} />
      <button type="button" aria-label={`Use the limit above for ${label}`} title="Use the limit above" disabled={busy || limit === null}
        onClick={() => void commit(null)}
        className={cn("grid shrink-0 place-items-center rounded-md text-text-3 hover:bg-surface-hover hover:text-text disabled:opacity-30 [&_svg]:size-3.5", ICON_CONTROL_SIZE)}>
        <X />
      </button>
    </div>
  );
}
