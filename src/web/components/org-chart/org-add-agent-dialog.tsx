/**
 * Add agent: give a chat of a project a lasting role. Either an existing chat of that project, or a
 * new one started here with an optional first message; then its title, icon, superior and
 * department. "Add subordinate" and "Turn into agent" open the same form with a superior or a chat
 * already chosen. The server checks every rule again and its message is shown on the form.
 */
import { useEffect, useMemo, useState } from "react";
import { Loader2, UserPlus } from "@/lib/icons";
import { toast } from "sonner";
import { PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import { ProviderIcon } from "@/components/chat/provider-selector";
import { getChatProviders, type ChatProviderInfo } from "@/lib/chat-preparation-cache";
import { projectCacheId } from "@/lib/browser-cache/cache-keys";
import { addOrgMember, createOrgAgent, orgErrorText } from "@/lib/org/org-api";
import type { OrgTreeModel } from "@/lib/org/org-tree";
import { cn } from "@/lib/utils";
import { EMPTY_SESSIONS, useSessionListStore } from "@/stores/session-list-store";
import { useProjectStore } from "@/stores/project-store";
import { ORG_DEFAULT_ICON, ORG_TITLE_MAX, type OrgIcon } from "../../../shared/org";
import { ORG_ROLE_RULES_MAX_BYTES } from "../../../shared/org-tools";
import { OrgIconPicker } from "./org-icon-picker";
import { DepartmentField, SuperiorField } from "./org-reporting-fields";
import { Field, FIELD_AREA, FIELD_CONTROL, OrgSheet, OrgSheetFooter } from "./org-sheet";

/** What the form starts with. `title` and `providerId` describe the chat when it is not in the loaded session list. */
/** `manager`: the chat is the project's manager, which keeps its place and only takes a title and an icon. */
export interface AddAgentSeed { project?: string; sessionId?: string; superiorSessionId?: string; title?: string; providerId?: string; manager?: boolean }

export function OrgAddAgentDialog({ model, agentIds, seed, onClose }: {
  model: OrgTreeModel;
  /** Chats that already hold a role: not offered as "existing chat". */
  agentIds: ReadonlySet<string>;
  seed: AddAgentSeed;
  onClose: () => void;
}) {
  const registered = useProjectStore((s) => s.projects);
  const names = useMemo(() => {
    const all = new Set(registered.map((p) => p.name));
    if (seed.project) all.add(seed.project);
    return [...all];
  }, [registered, seed.project]);
  const [project, setProject] = useState(seed.project ?? names[0] ?? "");
  const ref = useMemo(() => {
    const p = registered.find((x) => x.name === project);
    return p ? { name: p.name, path: p.path } : null;
  }, [registered, project]);

  const sessions = useSessionListStore((s) => (ref ? s.byProject[projectCacheId(ref)]?.sessions : undefined) ?? EMPTY_SESSIONS);
  useEffect(() => { if (ref) void useSessionListStore.getState().ensure(ref); }, [ref]);
  const candidates = useMemo(
    () => sessions.filter((s) => !agentIds.has(s.id) && !s.designSlug && !s.manager),
    [sessions, agentIds],
  );

  const [source, setSource] = useState<"new" | "existing">(seed.sessionId ? "existing" : "new");
  const [chatId, setChatId] = useState(seed.sessionId ?? "");
  const chosen = sessions.find((s) => s.id === chatId);
  const [providers, setProviders] = useState<ChatProviderInfo[]>([]);
  const [providerId, setProviderId] = useState("");
  const [title, setTitle] = useState(() => seed.title?.trim().slice(0, ORG_TITLE_MAX) ?? "");
  const [titleTouched, setTitleTouched] = useState(false);
  const [icon, setIcon] = useState<OrgIcon>(ORG_DEFAULT_ICON);
  const [superior, setSuperior] = useState<string | null>(seed.superiorSessionId ?? null);
  const [department, setDepartment] = useState<string | null>(null);
  const [firstMessage, setFirstMessage] = useState("");
  const [rules, setRules] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!project) return;
    let live = true;
    getChatProviders(project).then((list) => {
      if (!live) return;
      setProviders(list);
      setProviderId((cur) => (list.some((p) => p.id === cur) ? cur : list[0]?.id ?? ""));
    }).catch(() => { if (live) setProviders([]); });
    return () => { live = false; };
  }, [project]);

  // A superior or department of another project means nothing here: back to the default.
  useEffect(() => { if (project !== seed.project) { setSuperior(null); setDepartment(null); } }, [project, seed.project]);
  // The chat's own title is the starting point for the agent's, until the user types one.
  useEffect(() => { if (source === "existing" && chosen && !titleTouched) setTitle(chosen.title.slice(0, ORG_TITLE_MAX)); }, [source, chosen, titleTouched]);

  const titleOk = title.trim().length > 0 && [...title.trim()].length <= ORG_TITLE_MAX;
  const rulesBytes = new TextEncoder().encode(rules).length;
  const rulesOk = rulesBytes <= ORG_ROLE_RULES_MAX_BYTES;
  const ready = !!project && titleOk && rulesOk && (source === "new" ? !!providerId : !!chatId);

  const submit = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    try {
      // The manager stays where it is: under the Assistant, in no department.
      const common = {
        project, title: title.trim(), icon, superiorSessionId: seed.manager ? null : superior, departmentId: seed.manager ? null : department,
        ...(!seed.manager && rules.trim() ? { rules: rules.trim() } : {}),
      };
      if (source === "existing") {
        await addOrgMember({ ...common, sessionId: chatId, providerId: chosen?.providerId ?? seed.providerId });
      } else {
        const made = await createOrgAgent({ ...common, providerId, ...(firstMessage.trim() ? { firstMessage: firstMessage.trim() } : {}) });
        if (made.firstMessage && !made.firstMessage.sent) toast.warning(`The agent was created, but its first message was not sent: ${made.firstMessage.error ?? "unknown reason"}`);
      }
      onClose();
    } catch (e) {
      setError(orgErrorText(e));
      setBusy(false);
    }
  };

  const segment = (value: "new" | "existing", label: string) => (
    <button key={value} type="button" aria-pressed={source === value} data-org-source={value} disabled={!!seed.sessionId}
      onClick={() => setSource(value)}
      className={cn("h-7 flex-1 cursor-pointer px-3 text-xs max-md:h-[26px]", source === value ? "bg-accent-wash text-foreground" : "text-text-2", seed.sessionId && "cursor-default")}>
      {label}
    </button>
  );

  return (
    <OrgSheet open onClose={onClose} title={seed.manager ? "Title and icon for the manager" : "Add agent"} testId="add-agent">
      <form onSubmit={(e) => { e.preventDefault(); void submit(); }}>
        <Field label="Project" htmlFor="org-project">
          <select id="org-project" data-org-field="project" className={FIELD_CONTROL} value={project} disabled={!!seed.sessionId || (!!seed.superiorSessionId && !!seed.project)}
            onChange={(e) => setProject(e.target.value)}>
            {names.map((n) => <option key={n} value={n}>{n}</option>)}
          </select>
        </Field>

        {seed.manager && (
          <p data-org-manager-note="" className="mb-3 text-xs text-text-2">
            The manager chat keeps its role and its place under the Assistant; it only takes a title and an icon of its own.
          </p>
        )}
        {!seed.manager && (
          <Field label="Chat">
            <span className="flex overflow-hidden rounded-full border border-border">{segment("new", "New chat")}{segment("existing", "Existing chat")}</span>
          </Field>
        )}
        {seed.manager ? null : source === "existing" ? (
          <Field label="Which chat" htmlFor="org-chat">
            <select id="org-chat" data-org-field="chat" className={FIELD_CONTROL} value={chatId} disabled={!!seed.sessionId} onChange={(e) => setChatId(e.target.value)}>
              {!chatId && <option value="">Choose a chat…</option>}
              {seed.sessionId && !chosen && <option value={seed.sessionId}>{seed.title || "This chat"}</option>}
              {candidates.map((s) => <option key={s.id} value={s.id}>{s.title || "Untitled"}</option>)}
              {chosen && !candidates.some((s) => s.id === chosen.id) && <option value={chosen.id}>{chosen.title || "Untitled"}</option>}
            </select>
          </Field>
        ) : (
          <Field label="AI provider">
            <div role="radiogroup" aria-label="AI provider" className="flex flex-wrap gap-1.5">
              {providers.length === 0 && <span className="text-[11px] text-text-3">Loading providers…</span>}
              {providers.map((p) => (
                <button key={p.id} type="button" role="radio" aria-checked={providerId === p.id} data-org-provider={p.id} onClick={() => setProviderId(p.id)}
                  className={cn("inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-full border px-2.5 text-xs max-md:h-[26px]", providerId === p.id ? "border-primary bg-accent-wash" : "border-border text-text-2")}>
                  <ProviderIcon providerId={p.id} className="size-3.5" />{p.name}
                </button>
              ))}
            </div>
          </Field>
        )}

        <Field label="Title" htmlFor="org-title" hint={`What this agent is for, in a few words (${ORG_TITLE_MAX} characters at most).`}>
          <input id="org-title" data-org-field="title" className={FIELD_CONTROL} value={title} maxLength={ORG_TITLE_MAX * 2} autoComplete="off"
            placeholder="Review PR agent" onChange={(e) => { setTitle(e.target.value); setTitleTouched(true); }} />
        </Field>
        <Field label="Icon"><OrgIconPicker value={icon} onChange={setIcon} /></Field>
        {project && !seed.manager && (
          <SuperiorField model={model} project={project} value={superior} onChange={setSuperior}
            defaultHint={source === "existing" ? "The chat that opened it, else the project's manager chat" : undefined} />
        )}
        {project && !seed.manager && <DepartmentField model={model} project={project} value={department} onChange={setDepartment} />}
        {!seed.manager && (
          <Field label="Starting rules" htmlFor="org-rules"
            hint={rulesOk ? "Optional. The agent's own rules, one per line; in force at once." : `Too long: ${rulesBytes} bytes of ${ORG_ROLE_RULES_MAX_BYTES} at most.`}>
            <textarea id="org-rules" data-org-field="rules" className={FIELD_AREA} value={rules} placeholder="- Answer Slack threads within a day"
              onChange={(e) => setRules(e.target.value)} />
          </Field>
        )}
        {source === "new" && (
          <Field label="First message" htmlFor="org-first" hint="Optional. Sent to the new chat as its first task.">
            <textarea id="org-first" data-org-field="first-message" className={FIELD_AREA} value={firstMessage} onChange={(e) => setFirstMessage(e.target.value)} />
          </Field>
        )}

        {error && <p role="alert" data-org-error="" className="mt-3 text-xs text-error-ink">{error}</p>}
        <OrgSheetFooter>
          <button type="button" className={TEXT_BUTTON} onClick={onClose}>Cancel</button>
          <button type="submit" className={PRIMARY_BUTTON} disabled={!ready || busy} data-org-submit="add-agent">
            {busy ? <Loader2 className="animate-spin" /> : <UserPlus />}{seed.manager ? "Save" : "Create agent"}
          </button>
        </OrgSheetFooter>
      </form>
    </OrgSheet>
  );
}
