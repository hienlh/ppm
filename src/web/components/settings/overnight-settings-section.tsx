/**
 * Settings → Overnight (ppm/162): per project, whether agents work on it at night, how much they may
 * decide alone (Off / Manager decides / No limits), the night's times and budget, the dangerous list
 * that waits for the morning, and the recent nights with what waited for the user.
 *
 * Only a person raises the level: the server refuses an AI caller, and No limits asks for the
 * project's name typed back. Nothing here ever defaults above Off.
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { Loader2, Moon, TriangleAlert, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useProjectStore } from "@/stores/project-store";
import { openAssistant } from "@/components/assistant/open-assistant";
import {
  AUTONOMY_LABEL, AUTONOMY_TONE, CATEGORY_HINT, levelSetBy, overnightClient,
  type OvernightAutonomy, type OvernightNight, type OvernightSettings, type OvernightSettingsResponse,
} from "@/lib/overnight/overnight-client";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const TIME_RE = /^([01]\d|2[0-3]):[0-5]\d$/;

const LEVELS: Array<{ id: OvernightAutonomy; title: string; text: string }> = [
  {
    id: "off",
    title: "Off",
    text: "The manager proposes tonight's work and you approve it on a card each evening. Nothing starts without your answer. Dangerous actions wait for the morning.",
  },
  {
    id: "manager_decides",
    title: "Manager decides (recommended)",
    text: "The manager picks and starts the night's work by itself, with no evening card. Only what is on the dangerous list below waits for you in the morning, with the work prepared up to that point.",
  },
  {
    id: "no_limits",
    title: "No limits",
    text: "The agents may also merge, push, deploy, run migrations and change the production database, with nobody awake.",
  },
];

export function AutonomyBadge({ level }: { level: OvernightAutonomy }) {
  return (
    <span className={`inline-flex shrink-0 items-center whitespace-nowrap rounded-full border px-2 py-0.5 text-[11px] font-medium ${AUTONOMY_TONE[level]}`} data-overnight-badge={level}>
      {AUTONOMY_LABEL[level]}
    </span>
  );
}

function lines(v: string): string[] {
  return v.split("\n").map((l) => l.trim()).filter(Boolean);
}

export function OvernightSettingsSection() {
  const projects = useProjectStore((s) => s.projects);
  const active = useProjectStore((s) => s.activeProject?.name);
  const [project, setProject] = useState<string>(active ?? "");
  const [data, setData] = useState<OvernightSettingsResponse | null>(null);
  const [draft, setDraft] = useState<OvernightSettings | null>(null);
  const [nights, setNights] = useState<OvernightNight[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  /** What the confirm dialog is asking about: No limits, or switching one dangerous category off. */
  const [confirming, setConfirming] = useState<null | { kind: "no_limits" } | { kind: "category"; key: string; label: string }>(null);
  /** The project name typed in that dialog, sent with the next save (the server checks it). */
  const [confirmedName, setConfirmedName] = useState<string | null>(null);
  const [typed, setTyped] = useState("");
  const [commands, setCommands] = useState("");
  const [paths, setPaths] = useState("");

  useEffect(() => {
    if (!project && projects.length) setProject(active ?? projects[0]!.name);
  }, [project, projects, active]);

  const load = useCallback(async () => {
    if (!project) return;
    try {
      const [s, n] = await Promise.all([overnightClient.settings(project), overnightClient.nights(project)]);
      setData(s);
      setDraft(s.settings);
      setCommands(s.settings.dangerous.extraCommands.join("\n"));
      setPaths(s.settings.dangerous.extraPaths.join("\n"));
      setNights(n);
      setLoadError(null);
    } catch (e) {
      setLoadError(errorText(e));
    }
  }, [project]);

  useEffect(() => { void load(); }, [load]);
  // A card pressed elsewhere (the Assistant, Telegram) changes the settings: read them again when one waits and the
  // window comes back.
  useEffect(() => {
    if (!data?.pendingCard) return;
    const again = () => { if (document.visibilityState === "visible") void load(); };
    window.addEventListener("focus", again);
    document.addEventListener("visibilitychange", again);
    return () => { window.removeEventListener("focus", again); document.removeEventListener("visibilitychange", again); };
  }, [data?.pendingCard, load]);

  const dirty = useMemo(() => {
    if (!data || !draft) return false;
    const next = { ...draft, dangerous: { ...draft.dangerous, extraCommands: lines(commands), extraPaths: lines(paths) } };
    return JSON.stringify(next) !== JSON.stringify(data.settings);
  }, [data, draft, commands, paths]);

  const save = async (patch?: Partial<OvernightSettings>) => {
    if (!draft) return;
    const next: OvernightSettings = {
      ...draft,
      ...patch,
      dangerous: { ...draft.dangerous, ...patch?.dangerous, extraCommands: lines(commands), extraPaths: lines(paths) },
    };
    setSaving(true);
    try {
      const s = await overnightClient.save(project, next, confirmedName ?? undefined);
      setData(s);
      setDraft(s.settings);
      setConfirmedName(null);
      if (s.pending) toast.info("Not changed yet: press Allow on the card PPM just sent (PPM Assistant or Telegram).");
      else toast.success("Overnight settings saved");
    } catch (e) {
      toast.error(`Could not save: ${errorText(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const pickLevel = (level: OvernightAutonomy) => {
    if (!draft) return;
    if (level === "no_limits") {
      setTyped("");
      setConfirming({ kind: "no_limits" });
      return;
    }
    setDraft({ ...draft, autonomy: level });
  };

  if (!projects.length) return <p className="p-4 text-sm text-muted-foreground">Add a project first.</p>;

  return (
    <div className="space-y-6" data-overnight-settings="">
      <p className="text-xs leading-relaxed text-muted-foreground">
        While you sleep, the project's manager chat plans a few items of work and PPM runs each one in a fresh chat, in its own git
        worktree and branch, on the share of your subscriptions' weekly window that would otherwise expire. In the morning you get a
        report card and journal lines; nothing is merged into your branches unless the level below allows it.
      </p>

      <div className="flex items-center gap-2">
        <label className="text-sm font-medium" htmlFor="overnight-project">Project</label>
        <select
          id="overnight-project"
          className="h-8 rounded-md border bg-background px-2 text-sm"
          value={project}
          onChange={(e) => { setData(null); setDraft(null); setProject(e.target.value); }}
        >
          {projects.map((p) => <option key={p.name} value={p.name}>{p.name}</option>)}
        </select>
        {draft && <AutonomyBadge level={draft.autonomy} />}
        {data?.settings.levelSet && (
          <span className="text-xs text-muted-foreground" data-overnight-level-set="">
            set by {levelSetBy(data.settings.levelSet)} on {new Date(data.settings.levelSet.at).toLocaleString()}
          </span>
        )}
      </div>

      {data?.pendingCard && (
        <div className="flex items-center justify-between gap-2 rounded-md border border-amber-500/50 bg-amber-500/10 p-3 text-xs" data-overnight-pending="">
          <span>A change that lets night chats do more waits for you: press Allow or Keep on its card.</span>
          <Button size="sm" variant="outline" onClick={() => openAssistant()}>Open card</Button>
        </div>
      )}

      {loadError && <p className="text-sm text-error">Could not load Overnight settings: {loadError}</p>}
      {!draft && !loadError && <div className="flex justify-center py-8"><Loader2 className="size-5 animate-spin text-muted-foreground" /></div>}

      {draft && data && (
        <>
          <div className="flex items-center justify-between rounded-md border p-3">
            <div>
              <div className="flex items-center gap-2 text-sm font-medium"><Moon className="size-4" /> Overnight for {project}</div>
              <p className="text-xs text-muted-foreground">Needs a manager chat in this project; it plans each night.</p>
            </div>
            <Switch checked={draft.enabled} onCheckedChange={(v) => setDraft({ ...draft, enabled: v })} aria-label="Overnight on" />
          </div>

          <section className="space-y-2">
            <h3 className="text-sm font-medium">How much the night decides alone</h3>
            <div className="space-y-2" role="radiogroup" aria-label="Autonomy level">
              {LEVELS.map((l) => {
                const chosen = draft.autonomy === l.id;
                const danger = l.id === "no_limits";
                return (
                  <button
                    key={l.id}
                    type="button"
                    role="radio"
                    aria-checked={chosen}
                    data-overnight-level={l.id}
                    onClick={() => pickLevel(l.id)}
                    className={`w-full rounded-md border p-3 text-left transition-colors ${chosen ? (danger ? "border-red-500 bg-red-500/10" : "border-primary bg-primary/5") : "hover:bg-muted/50"} ${danger ? "border-red-500/40" : ""}`}
                  >
                    <div className="flex items-center gap-2 text-sm font-medium">
                      <AutonomyBadge level={l.id} />
                      <span className={danger ? "text-red-700 dark:text-red-300" : ""}>{l.title}</span>
                    </div>
                    <p className="mt-1 text-xs leading-relaxed text-muted-foreground">{l.text}</p>
                    {danger && (
                      <p className="mt-2 flex gap-1.5 text-xs font-medium leading-relaxed text-red-700 dark:text-red-300">
                        <TriangleAlert className="mt-0.5 size-3.5 shrink-0" />
                        Real production data. A mistake at 3 a.m. reaches your users and your database before anyone can stop it.
                        Only PPM's hard limits (Smart approvals, secrets, the vault) still apply. Every push, deploy and migration is
                        logged in the morning report and the journal.
                      </p>
                    )}
                  </button>
                );
              })}
            </div>
          </section>

          <section className="space-y-2">
            <h3 className="text-sm font-medium">Times</h3>
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
              {([
                ["planAt", "Plan"], ["cardAt", "Evening card"], ["answerBy", "Answer by"], ["startAt", "Start"], ["wakeAt", "Wake"],
              ] as const).map(([k, label]) => (
                <label key={k} className="space-y-1 text-xs">
                  <span className="text-muted-foreground">{label}</span>
                  <Input
                    value={draft[k]}
                    aria-invalid={!TIME_RE.test(draft[k])}
                    onChange={(e) => setDraft({ ...draft, [k]: e.target.value })}
                    className="h-8"
                  />
                </label>
              ))}
            </div>
            <p className="text-xs text-muted-foreground">Wake no later than {data.latestWake}: the host reboots for updates at 08:05.</p>
          </section>

          <section className="space-y-2">
            <h3 className="text-sm font-medium">Budget</h3>
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
              {([
                ["maxItems", "Items a night"], ["maxChildren", "Chats at once"], ["weeklyCap", "Weekly cap %"],
                ["morningReserve", "Keep for morning %"], ["fiveHourStop", "5-hour stop %"],
              ] as const).map(([k, label]) => (
                <label key={k} className="space-y-1 text-xs">
                  <span className="text-muted-foreground">{label}</span>
                  <Input type="number" value={draft[k]} onChange={(e) => setDraft({ ...draft, [k]: Number(e.target.value) })} className="h-8" />
                </label>
              ))}
            </div>
            <p className="text-xs text-muted-foreground">
              A night spends only the weekly headroom that would expire before the reset, at most the cap, and never below the
              morning reserve. API-key accounts are never used.
            </p>
          </section>

          <section className="space-y-2" data-overnight-dangerous="">
            <h3 className="text-sm font-medium">Dangerous list</h3>
            <p className="text-xs text-muted-foreground">
              At Off and Manager decides, these are refused at night and wait for you in the morning; the agent prepares everything up to
              that point. At No limits they run and are logged. Every category is on by default.
            </p>
            <p className="text-xs text-muted-foreground" data-overnight-fence-limit="">
              PPM checks each command by reading its text. That stops an agent's common mistakes, not one set on getting round it:
              a script or an interpreter (<code>python -c</code>, <code>node -e</code>) can still do what the check would refuse. Use
              Overnight on projects you can restore.
            </p>
            <div className="divide-y rounded-md border">
              {data.categories.map((c) => {
                const on = !draft.dangerous.off.includes(c.key);
                return (
                  <div key={c.key} className="flex items-center justify-between gap-3 p-2">
                    <div>
                      <div className="text-sm">{c.label}</div>
                      <div className="text-xs text-muted-foreground">{CATEGORY_HINT[c.key] ?? ""}</div>
                    </div>
                    <Switch
                      checked={on}
                      disabled={c.key === "custom"}
                      aria-label={c.label}
                      onCheckedChange={(v) => {
                        if (v) {
                          setDraft({ ...draft, dangerous: { ...draft.dangerous, off: draft.dangerous.off.filter((k) => k !== c.key) } });
                        } else {
                          setTyped("");
                          setConfirming({ kind: "category", key: c.key, label: c.label });
                        }
                      }}
                    />
                  </div>
                );
              })}
            </div>
            <div className="grid gap-2 sm:grid-cols-2">
              <label className="space-y-1 text-xs">
                <span className="text-muted-foreground">Your commands (one per line, e.g. <code>./deploy.sh</code>)</span>
                <textarea className="h-24 w-full rounded-md border bg-background p-2 font-mono text-xs" value={commands} onChange={(e) => setCommands(e.target.value)} />
              </label>
              <label className="space-y-1 text-xs">
                <span className="text-muted-foreground">Your paths (one per line, e.g. <code>infra/prod/</code>)</span>
                <textarea className="h-24 w-full rounded-md border bg-background p-2 font-mono text-xs" value={paths} onChange={(e) => setPaths(e.target.value)} />
              </label>
            </div>
            {(draft.dangerous.managerCommands.length > 0 || draft.dangerous.managerPaths.length > 0) && (
              <div className="space-y-1">
                <div className="text-xs font-medium">Added by the manager</div>
                {[...draft.dangerous.managerCommands.map((e) => ({ ...e, kind: "managerCommands" as const })), ...draft.dangerous.managerPaths.map((e) => ({ ...e, kind: "managerPaths" as const }))].map((e) => (
                  <div key={`${e.kind}:${e.value}`} className="flex items-center gap-2 text-xs">
                    <code>{e.value}</code>
                    <span className="text-muted-foreground">— {e.reason}</span>
                    <button
                      type="button"
                      className="ml-auto text-muted-foreground hover:text-foreground"
                      aria-label={`Remove ${e.value}`}
                      onClick={() => setDraft({ ...draft, dangerous: { ...draft.dangerous, [e.kind]: draft.dangerous[e.kind].filter((x) => x.value !== e.value) } })}
                    >
                      <X className="size-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </section>

          <div className="flex justify-end">
            <Button size="sm" disabled={!dirty || saving} onClick={() => void save()}>
              {saving && <Loader2 className="mr-1 size-3.5 animate-spin" />} Save
            </Button>
          </div>

          <NightsList nights={nights} onChanged={load} />
        </>
      )}

      <Dialog open={confirming !== null} onOpenChange={(open) => { if (!open) setConfirming(null); }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle className="text-red-700 dark:text-red-300">
              {confirming?.kind === "category" ? `Let night chats do "${confirming.label}"?` : `Turn on No limits for ${project}?`}
            </DialogTitle>
            <DialogDescription>
              {confirming?.kind === "category"
                ? "At Off and Manager decides this category no longer waits for you in the morning: night chats do it on their own. "
                : "Tonight's agents may merge, push, deploy, run migrations and change the production database while nobody is awake. This touches real production data. Only PPM's hard limits still stop them. "}
              Type the project's name to confirm.
            </DialogDescription>
          </DialogHeader>
          <Input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={project} aria-label="Project name" />
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={() => setConfirming(null)}>Cancel</Button>
            <Button
              variant="destructive"
              size="sm"
              disabled={typed.trim() !== project}
              onClick={() => {
                if (draft && confirming?.kind === "no_limits") setDraft({ ...draft, autonomy: "no_limits" });
                if (draft && confirming?.kind === "category") {
                  setDraft({ ...draft, dangerous: { ...draft.dangerous, off: [...draft.dangerous.off, confirming.key] } });
                }
                setConfirmedName(project);
                setConfirming(null);
              }}
            >
              {confirming?.kind === "category" ? "Switch it off" : "Turn on No limits"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

const STATE_LABEL: Record<string, string> = {
  planning: "Planning", proposed: "Planned", awaiting: "Waiting for your answer", armed: "Starts tonight",
  running: "Running", done: "Done", skipped: "Skipped", stopped: "Stopped",
};

function NightsList({ nights, onChanged }: { nights: OvernightNight[]; onChanged: () => void }) {
  if (!nights.length) return null;
  const stop = async (id: string) => {
    try { await overnightClient.stop(id); onChanged(); } catch (e) { toast.error(`Could not stop: ${errorText(e)}`); }
  };
  const dismiss = async (id: number) => {
    try { await overnightClient.dismiss(id); onChanged(); } catch (e) { toast.error(`Could not dismiss: ${errorText(e)}`); }
  };
  return (
    <section className="space-y-2" data-overnight-nights="">
      <h3 className="text-sm font-medium">Recent nights</h3>
      {nights.map((n) => {
        const waiting = n.waiting.filter((w) => !w.detail.handled);
        return (
          <div key={n.id} className="space-y-1 rounded-md border p-2 text-xs">
            <div className="flex items-center gap-2">
              <span className="font-medium">{n.night}</span>
              <AutonomyBadge level={n.autonomy} />
              <span className="text-muted-foreground">{STATE_LABEL[n.state] ?? n.state}</span>
              {n.endReason && <span className="text-muted-foreground">· {n.endReason}</span>}
              {["planning", "proposed", "awaiting", "armed", "running"].includes(n.state) && (
                <Button size="sm" variant="outline" className="ml-auto h-6 px-2 text-xs" onClick={() => void stop(n.id)}>Stop</Button>
              )}
            </div>
            {n.items.map((i) => (
              <div key={i.id} className="pl-2 text-muted-foreground">
                {i.title} — {i.state}{i.branch ? ` · ${i.branch}` : ""}
              </div>
            ))}
            {waiting.length > 0 && (
              <div className="space-y-1 pt-1">
                <div className="font-medium">Waiting for you</div>
                {waiting.map((w) => (
                  <div key={w.id} className="flex items-center gap-2">
                    <code className="truncate">{String(w.detail.call ?? "")}</code>
                    <span className="text-muted-foreground">{String(w.detail.branch ?? "")}</span>
                    <Button size="sm" variant="ghost" className="ml-auto h-6 px-2 text-xs" onClick={() => void dismiss(w.id)}>Dismiss</Button>
                  </div>
                ))}
              </div>
            )}
            {n.outbound.filter((o) => o.kind === "outbound").length > 0 && (
              <div className="space-y-1 pt-1">
                <div className="font-medium text-red-700 dark:text-red-300">Done outside the worktrees</div>
                {n.outbound.filter((o) => o.kind === "outbound").map((o) => (
                  <code key={o.id} className="block truncate">{String(o.detail.call ?? "")}</code>
                ))}
              </div>
            )}
          </div>
        );
      })}
    </section>
  );
}
