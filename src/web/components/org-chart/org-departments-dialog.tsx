/**
 * A project's departments: create, rename, choose the head, delete. Each row saves with its own
 * button, so a refused change names the row it belongs to. Deleting asks first, and its agents
 * simply stay in no department.
 */
import { useMemo, useState } from "react";
import { Loader2, Plus, Trash2 } from "@/lib/icons";
import { ICON_BUTTON, PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import { addOrgDepartment, orgErrorText, patchOrgDepartment, removeOrgDepartment } from "@/lib/org/org-api";
import type { OrgTreeModel } from "@/lib/org/org-tree";
import { useProjectStore } from "@/stores/project-store";
import { ORG_DEPARTMENT_NAME_MAX, ORG_MAX_DEPARTMENTS_PER_PROJECT, type OrgDepartment } from "../../../shared/org";
import { Field, FIELD_CONTROL, OrgSheet } from "./org-sheet";

function DepartmentRow({ department, heads, onDone }: {
  department: OrgDepartment;
  heads: Array<{ id: string; name: string }>;
  onDone: () => void;
}) {
  const [name, setName] = useState(department.name);
  const [head, setHead] = useState(department.headSessionId ?? "");
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dirty = name.trim() !== department.name || head !== (department.headSessionId ?? "");

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try { await fn(); onDone(); } catch (e) { setError(orgErrorText(e)); } finally { setBusy(false); setConfirming(false); }
  };
  return (
    <li data-org-department-row={department.id} className="flex flex-col gap-1.5 border-b border-border-soft py-2.5 last:border-0">
      <div className="flex items-center gap-1.5">
        <input aria-label="Department name" data-org-field="department-name" className={FIELD_CONTROL} value={name} maxLength={ORG_DEPARTMENT_NAME_MAX * 2} onChange={(e) => setName(e.target.value)} />
        <button type="button" className={ICON_BUTTON} aria-label={`Delete ${department.name}`} data-org-department-delete="" onClick={() => setConfirming(true)}><Trash2 /></button>
      </div>
      <select aria-label="Head of department" data-org-field="department-head" className={FIELD_CONTROL} value={head} onChange={(e) => setHead(e.target.value)}>
        <option value="">No head</option>
        {heads.map((h) => <option key={h.id} value={h.id}>{h.name}</option>)}
      </select>
      {error && <p role="alert" className="text-xs text-error-ink">{error}</p>}
      {confirming ? (
        <div className="flex flex-wrap items-center gap-2 text-xs text-text-2">
          Delete this department? Its agents stay, in no department.
          <button type="button" className={TEXT_BUTTON} onClick={() => setConfirming(false)}>Keep</button>
          <button type="button" className={`${PRIMARY_BUTTON} border-error bg-error text-white hover:bg-error/90`} disabled={busy} data-org-confirm-delete=""
            onClick={() => void run(() => removeOrgDepartment(department.id))}>Delete</button>
        </div>
      ) : dirty && (
        <div><button type="button" className={PRIMARY_BUTTON} disabled={busy || !name.trim()} data-org-department-save=""
          onClick={() => void run(() => patchOrgDepartment(department.id, { name: name.trim(), headSessionId: head || null }))}>
          {busy && <Loader2 className="animate-spin" />}Save</button></div>
      )}
    </li>
  );
}

export function OrgDepartmentsDialog({ model, project: initial, onClose }: { model: OrgTreeModel; project: string; onClose: () => void }) {
  const [picked, setProject] = useState(initial);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const registered = useProjectStore((s) => s.projects);
  // Registered projects too: one with no manager, agent or department is not in the chart yet.
  const names = useMemo(() => [...new Set([...registered.map((p) => p.name), ...model.projects.map((p) => p.name), initial])].filter(Boolean), [registered, model.projects, initial]);
  // With no project asked for, the first one: the select never has an empty choice.
  const project = picked || names[0] || "";
  const info = model.projects.find((p) => p.name === project);
  const departments = info?.departments ?? [];
  const heads = [...model.nodes.values()]
    .filter((n) => n.projectName === project && (n.kind === "manager" || (n.kind === "agent" && !n.archived)))
    .map((n) => ({ id: n.id, name: n.name }));

  const create = async () => {
    if (!name.trim() || busy) return;
    setBusy(true);
    setError(null);
    try { await addOrgDepartment(project, name.trim()); setName(""); } catch (e) { setError(orgErrorText(e)); } finally { setBusy(false); }
  };

  return (
    <OrgSheet open onClose={onClose} title="Departments" testId="departments">
      <Field label="Project" htmlFor="org-dept-project">
        <select id="org-dept-project" className={FIELD_CONTROL} value={project} onChange={(e) => setProject(e.target.value)}>
          {names.map((n) => <option key={n} value={n}>{n}</option>)}
        </select>
      </Field>
      <ul className="mt-2" aria-label="Departments of this project">
        {departments.length === 0 && <li className="py-3 text-xs text-text-3">No departments in {project} yet.</li>}
        {departments.map((d) => <DepartmentRow key={`${d.id}:${d.name}:${d.headSessionId}`} department={d} heads={heads} onDone={() => setError(null)} />)}
      </ul>
      <form className="mt-2 flex items-center gap-1.5" onSubmit={(e) => { e.preventDefault(); void create(); }}>
        <input aria-label="New department name" data-org-field="new-department" className={FIELD_CONTROL} value={name} placeholder="New department" maxLength={ORG_DEPARTMENT_NAME_MAX * 2} onChange={(e) => setName(e.target.value)} />
        <button type="submit" className={PRIMARY_BUTTON} disabled={!name.trim() || busy || departments.length >= ORG_MAX_DEPARTMENTS_PER_PROJECT} data-org-submit="add-department">
          {busy ? <Loader2 className="animate-spin" /> : <Plus />}Add
        </button>
      </form>
      {error && <p role="alert" data-org-error="" className="mt-2 text-xs text-error-ink">{error}</p>}
      <div className="mt-3 flex justify-end"><button type="button" className={TEXT_BUTTON} onClick={onClose}>Close</button></div>
    </OrgSheet>
  );
}
