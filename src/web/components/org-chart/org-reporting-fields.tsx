/**
 * The two selects that place an agent in the team — superior and department — shared by Add agent
 * and the edit dialogs. The superior list is `validSuperiors`: only choices the server accepts.
 */
import { validSuperiors } from "@/lib/org/org-superiors";
import type { OrgTreeModel } from "@/lib/org/org-tree";
import { Field, FIELD_CONTROL } from "./org-sheet";

/** `null` is the "Default" option; the select needs a string for it. */
const DEFAULT = "";

export function SuperiorField({ model, project, selfId, isManager, value, onChange, defaultHint }: {
  model: OrgTreeModel;
  project: string;
  selfId?: string | null;
  isManager?: boolean;
  value: string | null;
  onChange: (v: string | null) => void;
  /** What "Default" means here when it is not the plain one (an existing chat reports to whoever opened it). */
  defaultHint?: string;
}) {
  const choices = validSuperiors(model, { projectName: project, selfId, isManager })
    .map((c) => (c.value === null && defaultHint ? { ...c, hint: defaultHint } : c));
  const known = choices.some((c) => c.value === value);
  const current = choices.find((c) => c.value === value);
  return (
    <Field label="Reports to" htmlFor="org-superior" hint={current?.hint}>
      <select id="org-superior" data-org-field="superior" className={FIELD_CONTROL} value={known ? (value ?? DEFAULT) : DEFAULT}
        onChange={(e) => onChange(e.target.value === DEFAULT ? null : e.target.value)}>
        {choices.map((c) => <option key={c.value ?? DEFAULT} value={c.value ?? DEFAULT}>{c.value === null ? `Default · ${c.hint}` : c.label}</option>)}
      </select>
    </Field>
  );
}

export function DepartmentField({ model, project, value, onChange }: {
  model: OrgTreeModel;
  project: string;
  value: string | null;
  onChange: (v: string | null) => void;
}) {
  const departments = model.projects.find((p) => p.name === project)?.departments ?? [];
  return (
    <Field label="Department" htmlFor="org-department" hint={departments.length === 0 ? "This project has no departments yet. Create them from the Departments button." : undefined}>
      <select id="org-department" data-org-field="department" className={FIELD_CONTROL} value={departments.some((d) => d.id === value) ? (value ?? DEFAULT) : DEFAULT}
        onChange={(e) => onChange(e.target.value === DEFAULT ? null : e.target.value)}>
        <option value={DEFAULT}>No department</option>
        {departments.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
      </select>
    </Field>
  );
}
