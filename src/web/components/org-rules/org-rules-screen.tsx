/**
 * The Rules screen: what one chat is told (or, for a project, what its agents are told), layer by
 * layer, in the order it is merged and in the words it reads. The user edits any layer (applied at
 * once), approves or keeps the rules against a change an AI held, and reads each layer's history.
 *
 * The split between the layer rail and the page is decided by the screen's OWN width
 * (`@container`), never the viewport: the same screen sits in a 1100px window and in a phone tab.
 * Dialogs follow the viewport instead (`useIsMobile`): the editor and a held change open in
 * bottom sheets below `md`, with their buttons in the thumb zone.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { Check, Copy, Layers, Loader2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { copyToClipboard } from "@/lib/clipboard";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { cn } from "@/lib/utils";
import type { OrgRuleScope, OrgRulesLayerView } from "../../../shared/org-rules";
import { decideRulesLayer, saveRulesLayer } from "./org-rules-api";
import { LayerEditor } from "./org-rules-editor";
import { HeldChangeCard, HeldChangeStrip } from "./org-rules-held-change";
import { LayerHistory } from "./org-rules-history";
import { LayerCard, LayerChips, sameScope } from "./org-rules-layer-nav";
import { shortTime } from "./org-rules-layer-style";
import { MergedSections } from "./org-rules-sections";
import type { OpenOrgRulesInput } from "./open-org-rules";
import { useMergedRules, useRulesLayer } from "./use-org-rules";

type Page = "merged" | "history";

const messageOf = (e: unknown): string => e instanceof Error ? e.message : "Something went wrong";

export function OrgRulesScreen({ request }: { request: OpenOrgRulesInput }) {
  const isMobile = useIsMobile();
  const merged = useMergedRules({ sessionId: request.sessionId, project: request.project });
  const [page, setPage] = useState<Page>("merged");
  const [only, setOnly] = useState<OrgRuleScope | null>(null);
  const [selected, setSelected] = useState<OrgRuleScope | null>(request.layer ?? null);
  const [editing, setEditing] = useState<OrgRuleScope | null>(request.layer ?? null);
  // A card asking for one layer opens its held change at once (the sheet shows only if that layer holds one).
  const [sheetFor, setSheetFor] = useState<OrgRuleScope | null>(request.layer ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const scroller = useRef<HTMLDivElement>(null);

  // Asked again (the org chart's button, a card): start from what was asked for.
  const requestKey = `${request.requestedAt ?? ""}|${request.sessionId ?? ""}|${request.project ?? ""}|${request.layer?.kind ?? ""}|${request.layer?.id ?? ""}`;
  useEffect(() => { setEditing(request.layer ?? null); setSelected(request.layer ?? null); setOnly(null); setError(null); setPage("merged"); setSheetFor(request.layer ?? null); }, [requestKey]); // eslint-disable-line react-hooks/exhaustive-deps

  const view = merged.data;
  const layers = view?.layers ?? [];
  const held = useMemo(() => layers.filter((l) => l.held), [layers]);
  // History follows the focused layer, else the project's (the layer most often asked about).
  const historyScope = selected ?? layers.find((l) => l.scope.kind === "project")?.scope ?? layers[0]?.scope ?? null;
  const detail = useRulesLayer(editing ?? (page === "history" ? historyScope : null));

  async function act(work: () => Promise<unknown>, done: () => void) {
    setBusy(true);
    setError(null);
    try {
      await work();
      done();
      merged.reload();
      detail.reload();
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setBusy(false);
    }
  }
  const decide = (layer: OrgRulesLayerView, action: "approve" | "revert") =>
    act(() => decideRulesLayer(layer.scope, action, layer.held!.hash), () => setSheetFor(null));
  const save = (text: string) => editing && act(() => saveRulesLayer(editing, text), () => setEditing(null));
  // An earlier version, saved again as your own edit: how an AI's change is undone.
  const restore = (scope: OrgRuleScope, text: string) => act(() => saveRulesLayer(scope, text), () => {});
  const edit = (scope: OrgRuleScope) => { setError(null); setSelected(scope); setEditing(scope); };
  const pick = (scope: OrgRuleScope) => {
    setSelected(scope);
    scroller.current?.querySelector(`[data-layer="${scope.kind}"][data-layer-id="${CSS.escape(scope.id)}"]`)?.scrollIntoView({ block: "nearest" });
  };
  const copy = async () => { if (view && await copyToClipboard(view.text)) { setCopied(true); setTimeout(() => setCopied(false), 1500); } };

  if (!view) {
    return (
      <div className="flex h-full items-center justify-center p-6 text-sm text-text-3" data-testid="org-rules-state">
        {merged.loading ? <Loader2 className="size-5 animate-spin" /> : <p>{merged.error ?? "No chat or project was named."}</p>}
      </div>
    );
  }

  const isProject = view.subject.kind === "project";
  const total = view.lines;
  const last = layers.flatMap((l) => (l.lastChange ? [l.lastChange] : [])).sort((a, b) => b.at - a.at)[0];
  // The History page shows a layer's entries only once they are that layer's: never the previous one's.
  const historyEntries = detail.data && historyScope && sameScope(detail.data.layer.scope, historyScope) ? detail.data.history : [];
  const editingDetail = editing && detail.data && sameScope(detail.data.layer.scope, editing) ? detail.data : null;
  const editor = editingDetail && (
    <LayerEditor detail={editingDetail} busy={busy} error={error} onSave={save} onCancel={() => { setEditing(null); setError(null); }} />
  );

  return (
    <div className="@container flex h-full w-full flex-col bg-panel text-text" data-testid="org-rules" data-subject={view.subject.kind}>
      <div className="flex min-h-0 flex-1 flex-col @3xl:flex-row">
        <aside className="hidden w-72 shrink-0 flex-col gap-2 overflow-y-auto border-r border-border p-3 @3xl:flex" data-testid="org-rules-rail">
          <p className="flex items-center gap-1.5 text-[11px] font-semibold tracking-wide text-text-3 uppercase"><Layers className="size-3.5" />{layers.length} layers · outer wins</p>
          {layers.map((l) => <LayerCard key={`${l.scope.kind}/${l.scope.id}`} layer={l} on={sameScope(l.scope, selected)} onPick={pick} />)}
          <p className="rounded-lg border border-border-soft bg-panel-2 p-2.5 text-xs leading-relaxed text-text-2">
            A lower layer may only add caution, never relax a higher one. Changing a layer restarts no chat: the next turn reads the new version.
          </p>
        </aside>
        <main className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-border px-3 py-2">
            <div className="min-w-0 flex-1">
              <h2 className="truncate text-sm font-semibold" data-testid="org-rules-title">{isProject ? `Rules of ${view.subject.name}` : `Rules for ${view.subject.name}`}</h2>
              <p className="truncate text-[11px] text-text-3" data-testid="org-rules-summary">
                {total} line{total === 1 ? "" : "s"} · exactly what {isProject ? "this project's agents read" : "this chat reads"}
              </p>
            </div>
            <div className="flex items-center gap-1.5">
              <div className="inline-flex rounded-full border border-border" role="group" aria-label="Page">
                {(["merged", "history"] as const).map((p) => (
                  <button key={p} type="button" aria-pressed={page === p} onClick={() => { setPage(p); setEditing(null); }}
                    className={cn(TEXT_CONTROL_HEIGHT, "rounded-full px-2.5 text-[11.5px] max-md:px-[5px]", page === p ? "bg-accent-wash text-text" : "text-text-3")} data-testid={`org-rules-page-${p}`}>
                    {p === "merged" ? "Merged" : "History"}
                  </button>
                ))}
              </div>
              <Button variant="outline" className={TEXT_BUTTON} onClick={copy} data-testid="org-rules-copy">
                {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}{copied ? "Copied" : "Copy"}
              </Button>
            </div>
          </header>
          <div ref={scroller} className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-3">
            {merged.error && <p className="text-xs text-error-ink" role="alert" data-testid="org-rules-refresh-error">Could not refresh the rules: {merged.error}</p>}
            {page === "merged" && <div className="@3xl:hidden"><LayerChips layers={layers} only={only} onOnly={setOnly} total={total} /></div>}
            {held.map((l) => isMobile
              ? <HeldChangeStrip key={`${l.scope.kind}/${l.scope.id}`} layer={l} open={sameScope(l.scope, sheetFor)} onOpen={() => setSheetFor(l.scope)} onClose={() => setSheetFor(null)} busy={busy} error={error} onDecide={decide} />
              : <HeldChangeCard key={`${l.scope.kind}/${l.scope.id}`} layer={l} busy={busy} error={error} onDecide={decide} />)}
            {page === "history" ? (
              <>
                <LayerChips layers={layers} only={historyScope} onOnly={(s) => s && setSelected(s)} total={total} hideAll />
                <LayerHistory entries={historyEntries} loading={detail.loading} busy={busy} error={error} current={detail.data?.layer.accepted} onRestore={historyScope ? (text) => restore(historyScope, text) : undefined} />
              </>
            ) : editing && !isMobile ? (editor ?? <div className="flex justify-center p-6"><Loader2 className="size-5 animate-spin text-text-3" /></div>) : (
              <>
                <p className="text-xs leading-relaxed text-text-3">
                  Order: {layers.map((l) => l.label).join(" → ")}. A line badged “AI added” was written by an AI and is in force; saving its layer approves it, and History can restore an earlier version.
                </p>
                {total === 0 && <p className="text-xs text-text-3" data-testid="org-rules-none">No layer holds a rule for this {isProject ? "project" : "chat"} yet.</p>}
                <MergedSections layers={layers} only={only} selected={selected} onEdit={edit} />
              </>
            )}
          </div>
          <footer className="flex flex-wrap justify-between gap-x-4 border-t border-border px-3 py-1.5 text-[11px] text-text-3">
            <span>{layers.length} layers, outermost first</span>
            {last && <span>Last change {shortTime(last.at)} · {last.actor === "user" ? "you" : last.actor}</span>}
          </footer>
        </main>
      </div>
      <BottomSheet open={isMobile && editing !== null} onClose={() => { setEditing(null); setError(null); }}>
        <div className="flex max-h-[85dvh] flex-col p-4" data-testid="org-rules-edit-sheet">
          {editor ?? <div className="flex justify-center p-6"><Loader2 className="size-5 animate-spin text-text-3" /></div>}
        </div>
      </BottomSheet>
    </div>
  );
}
