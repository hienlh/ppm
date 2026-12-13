/**
 * The agent team chart. In a window (desktop) it is a tree on a pan-and-zoom canvas with the
 * selected node's detail beside it; on a phone (the `org-chart` tab) it is one level of the tree at
 * a time with the detail in a bottom sheet. Both read the same store, which re-reads `/api/org` on
 * every `org:changed`, so a change from anywhere shows without a refresh.
 */
import { useEffect, useMemo, useState } from "react";
import { UserPlus, Users } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { PRIMARY_BUTTON } from "@/components/schedules/schedules-ui";
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { orgErrorText } from "@/lib/org/org-api";
import { buildOrgTree, countTree, projectChips } from "@/lib/org/org-tree";
import { useOrgFeed, useOrgStore } from "@/stores/org-store";
import { useOrgLayoutStore } from "@/stores/org-layout-store";
import { defaultExpanded, resolveOrgLayout } from "@/lib/org/org-layout";
import { OrgTreeOutline } from "./org-tree-outline";
import { OrgAddAgentDialog } from "./org-add-agent-dialog";
import { OrgChartToolbar } from "./org-chart-toolbar";
import type { OrgDialog } from "./org-dialog-types";
import { OrgDepartmentsDialog } from "./org-departments-dialog";
import { OrgMemberDialog } from "./org-member-dialogs";
import { OrgNodeDetail } from "./org-node-detail";
import { OrgPhoneLevels } from "./org-phone-levels";
import { OrgTreeCanvas } from "./org-tree-canvas";
import { ORG_CHART_REQUEST_EVENT, takeOrgChartRequest } from "./open-org-chart";
import { useOrgActions } from "./use-org-actions";
import { useOrgReparent } from "./use-org-reparent";
import type { OrgNode } from "@/lib/org/org-tree";

/**
 * Opens the Rules screen on what this node receives: a chat's merged rules, or, for the Assistant
 * root, the global layer. Loaded on use so the chart does not pull the rules screen's code.
 */
function viewMergedRules(node: OrgNode): void {
  void import("@/components/org-rules/open-org-rules")
    .then(({ openOrgRules }) => openOrgRules(node.sessionId && node.kind !== "assistant" ? { sessionId: node.sessionId } : { layer: { kind: "global", id: "*" } }))
    .catch((e) => toast.error(`Could not open the rules: ${(e as Error).message}`));
}

const PROJECT_KEY = "ppm:org-chart-project";

function savedProject(): string | null {
  try { return localStorage.getItem(PROJECT_KEY) || null; } catch { return null; }
}

function Notice({ icon, children }: { icon?: boolean; children: React.ReactNode }) {
  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-2 p-10 text-center text-xs text-text-3">
      {icon && <Users className="size-8 opacity-50" />}
      {children}
    </div>
  );
}

export function OrgChartApp({ mode }: { mode: "window" | "phone" }) {
  useOrgFeed();
  const view = useOrgStore((s) => s.view);
  const error = useOrgStore((s) => s.error);
  const actions = useOrgActions();
  const phone = mode === "phone";

  const [project, setProject] = useState<string | null>(savedProject);
  // Chats are always folded: the chart shows agents, and a node's chats open only when its pill is tapped.
  const [openChats, setOpenChats] = useState<ReadonlySet<string>>(() => new Set());
  const toggleChats = (id: string) => setOpenChats((cur) => {
    const next = new Set(cur);
    if (!next.delete(id)) next.add(id);
    return next;
  });
  const [showArchived, setShowArchived] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [path, setPath] = useState<string[]>([]);
  const [dialog, setDialog] = useState<OrgDialog | null>(null);
  const [enabling, setEnabling] = useState(false);

  // Something asked for while the chart was closed ("Turn into agent" in a chat's menu).
  useEffect(() => {
    const take = () => {
      const request = takeOrgChartRequest();
      if (request?.select) setSelectedId(request.select);
      if (request?.addAgent) setDialog({ kind: "add", ...request.addAgent });
    };
    take();
    window.addEventListener(ORG_CHART_REQUEST_EVENT, take);
    return () => window.removeEventListener(ORG_CHART_REQUEST_EVENT, take);
  }, []);

  const full = useMemo(() => (view ? buildOrgTree(view, { showArchived }) : null), [view, showArchived]);
  // A project that no longer has anything on the chart reads as "all", rather than as an empty page.
  const effectiveProject = project && view?.projects.some((p) => p.name === project) ? project : null;
  const shown = useMemo(
    () => (view && full ? (effectiveProject ? buildOrgTree(view, { project: effectiveProject, showArchived }) : full) : null),
    [view, full, effectiveProject, showArchived],
  );
  const agentIds = useMemo(() => new Set(view?.projects.flatMap((p) => p.members.map((m) => m.sessionId)) ?? []), [view]);
  const layoutPref = useOrgLayoutStore((s) => s.pref);
  const setLayoutPref = useOrgLayoutStore((s) => s.setPref);
  const layoutView = shown ? resolveOrgLayout(layoutPref, shown, phone) : phone ? "vertical" : "horizontal";
  // Which rows of the vertical tree are open: the default set until the reader folds or unfolds one.
  const [expandedFor, setExpandedFor] = useState<{ key: string; ids: ReadonlySet<string> } | null>(null);
  const expandKey = `${effectiveProject ?? "*"}|${showArchived}`;
  const expanded = useMemo(
    () => (expandedFor?.key === expandKey ? expandedFor.ids : shown ? defaultExpanded(shown) : new Set<string>()),
    [expandedFor, expandKey, shown],
  );
  const toggleExpanded = (id: string) => {
    const next = new Set(expanded);
    if (!next.delete(id)) next.add(id);
    setExpandedFor({ key: expandKey, ids: next });
  };
  const reparent = useOrgReparent(shown);
  const selected = selectedId && shown ? shown.nodes.get(selectedId) ?? null : null;

  const saveProject = (name: string | null) => {
    setProject(name);
    setPath([]);
    try { if (name) localStorage.setItem(PROJECT_KEY, name); else localStorage.removeItem(PROJECT_KEY); } catch { /* storage blocked */ }
  };
  const chooseProject = (name: string | null) => {
    saveProject(name);
    setSelectedId(null);
  };
  // A node asked for ("Show on chart") that the saved project filter hides: show its project instead.
  useEffect(() => {
    if (!selectedId || !full || !shown || shown.nodes.has(selectedId)) return;
    const hidden = full.nodes.get(selectedId);
    if (hidden) saveProject(hidden.projectName);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- saveProject only sets state and storage
  }, [selectedId, full, shown]);
  const turnOn = async () => {
    setEnabling(true);
    try { await api.put("/api/org/settings", { enabled: true }); } catch (e) { toast.error(orgErrorText(e)); } finally { setEnabling(false); }
  };

  const body = (() => {
    if (error && !view) return <Notice><span className="text-error-ink">{error}</span></Notice>;
    if (!view || !full || !shown) return <Notice>Loading…</Notice>;
    if (!view.enabled) {
      return (
        <Notice icon>
          The agent team is turned off.
          <button type="button" className={PRIMARY_BUTTON} disabled={enabling} data-org-action="turn-on" onClick={() => void turnOn()}>Turn on</button>
        </Notice>
      );
    }
    if (layoutView === "levels") {
      return (
        <OrgPhoneLevels model={shown} path={path} onPath={setPath} openChats={openChats} onToggleChats={toggleChats}
          onDetail={setSelectedId} onDialog={setDialog} actions={actions} />
      );
    }
    if (layoutView === "vertical") {
      const outline = (
        <OrgTreeOutline model={shown} expanded={expanded} onToggleExpanded={toggleExpanded} selectedId={selectedId}
          onSelect={setSelectedId} onDialog={setDialog} />
      );
      if (phone) return outline;
      return (
        <div className="flex min-h-0 flex-1 border-t border-border">
          {outline}
          {selected && (
            <aside data-org-panel="" className="w-[340px] shrink-0 overflow-y-auto border-l border-border bg-bg p-3.5">
              <OrgNodeDetail key={selected.id} node={selected} model={full} actions={actions} onDialog={setDialog} onSelect={setSelectedId} onViewMergedRules={viewMergedRules} />
            </aside>
          )}
        </div>
      );
    }
    return (
      <div className="flex min-h-0 flex-1 border-t border-border">
        <OrgTreeCanvas model={shown} openChats={openChats} onToggleChats={toggleChats} selectedId={selectedId} onSelect={setSelectedId}
          fitKey={`${effectiveProject ?? "*"}|${showArchived}`} dragPropsFor={reparent.dragPropsFor} />
        {selected && (
          <aside data-org-panel="" className="w-[340px] shrink-0 overflow-y-auto border-l border-border bg-bg p-3.5">
            <OrgNodeDetail key={selected.id} node={selected} model={full} actions={actions} onDialog={setDialog} onSelect={setSelectedId} onViewMergedRules={viewMergedRules} />
          </aside>
        )}
      </div>
    );
  })();

  const dialogs = view && full && (
    <>
      {dialog?.kind === "add" && <OrgAddAgentDialog model={full} agentIds={agentIds} seed={dialog} onClose={() => setDialog(null)} />}
      {dialog?.kind === "departments" && <OrgDepartmentsDialog model={full} project={dialog.project} onClose={() => setDialog(null)} />}
      {dialog && ["profile", "superior", "department", "remove"].includes(dialog.kind) && (
        <OrgMemberDialog dialog={dialog as Extract<OrgDialog, { kind: "profile" | "superior" | "department" | "remove" }>} model={full} onClose={() => setDialog(null)} />
      )}
    </>
  );

  return (
    <div data-org-chart={mode} className="@container relative flex h-full min-h-0 flex-col bg-background text-foreground">
      {view?.enabled && shown && (
        <OrgChartToolbar
          phone={phone}
          projects={projectChips(view)}
          project={effectiveProject}
          onProject={chooseProject}
          showArchived={showArchived}
          onShowArchived={setShowArchived}
          counts={countTree(shown)}
          layoutPref={layoutPref}
          layoutView={layoutView}
          onLayout={setLayoutPref}
          onAdd={() => setDialog({ kind: "add", project: effectiveProject ?? undefined })}
          onDepartments={() => setDialog({ kind: "departments", project: effectiveProject ?? view.projects[0]?.name ?? "" })}
        />
      )}
      {body}
      {/* The phone's main action floats at the bottom, in the thumb zone; the toolbar keeps its own too. */}
      {phone && view?.enabled && shown && (
        <button
          type="button" data-org-action="add-agent-floating"
          className={cn(PRIMARY_BUTTON, "absolute bottom-4 right-4 z-10 shadow-lg")}
          onClick={() => setDialog({ kind: "add", project: effectiveProject ?? undefined })}
        >
          <UserPlus />Add agent
        </button>
      )}
      {phone && full && (
        <BottomSheet open={!!selected} onClose={() => setSelectedId(null)} className="max-h-[85vh] overflow-y-auto">
          {selected && <div className="px-3 pb-4"><OrgNodeDetail key={selected.id} node={selected} model={full} actions={actions} onDialog={(d) => { setSelectedId(null); setDialog(d); }} onSelect={setSelectedId} onViewMergedRules={viewMergedRules} /></div>}
        </BottomSheet>
      )}
      {dialogs}
    </div>
  );
}
