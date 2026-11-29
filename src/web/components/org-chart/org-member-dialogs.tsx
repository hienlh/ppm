/**
 * The small edit forms of one agent, each a single write to `PATCH /api/org/members/:id` (or the
 * DELETE of its role): title and icon, superior, department, and the confirmation before a role is
 * taken away. The chat itself always stays. A refusal from the server is shown on the form.
 */
import { useState } from "react";
import { Loader2 } from "@/lib/icons";
import { PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import { orgErrorText, patchOrgMember, removeOrgMember, type MemberPatch } from "@/lib/org/org-api";
import { validSuperiors } from "@/lib/org/org-superiors";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";
import { cn } from "@/lib/utils";
import { ORG_DEFAULT_ICON, ORG_TITLE_MAX, type OrgIcon } from "../../../shared/org";
import type { OrgDialog } from "./org-dialog-types";
import { OrgIconPicker } from "./org-icon-picker";
import { DepartmentField, SuperiorField } from "./org-reporting-fields";
import { Field, FIELD_CONTROL, OrgSheet, OrgSheetFooter } from "./org-sheet";

/** Runs one write and closes on success; the server's refusal stays on the form. */
function useWrite(onClose: () => void) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await fn();
      onClose();
    } catch (e) {
      setError(orgErrorText(e));
      setBusy(false);
    }
  };
  return { busy, error, run };
}

const Footer = ({ busy, error, onClose, label, ready = true, destructive }: {
  busy: boolean; error: string | null; onClose: () => void; label: string; ready?: boolean; destructive?: boolean;
}) => (
  <>
    {error && <p role="alert" data-org-error="" className="mt-3 text-xs text-error-ink">{error}</p>}
    <OrgSheetFooter>
      <button type="button" className={TEXT_BUTTON} onClick={onClose}>Cancel</button>
      <button type="submit" disabled={!ready || busy} data-org-submit={label}
        className={cn(PRIMARY_BUTTON, destructive && "border-error bg-error text-white hover:bg-error/90")}>
        {busy && <Loader2 className="animate-spin" />}{label}
      </button>
    </OrgSheetFooter>
  </>
);

function Form({ children, onSubmit }: { children: React.ReactNode; onSubmit: () => void }) {
  return <form onSubmit={(e) => { e.preventDefault(); onSubmit(); }}>{children}</form>;
}

function ProfileForm({ node, onClose }: { node: OrgNode; onClose: () => void }) {
  const [title, setTitle] = useState(node.member?.title ?? node.subtitle ?? "");
  const [icon, setIcon] = useState<OrgIcon>(node.icon ?? ORG_DEFAULT_ICON);
  const { busy, error, run } = useWrite(onClose);
  const ok = title.trim().length > 0 && [...title.trim()].length <= ORG_TITLE_MAX;
  return (
    <Form onSubmit={() => ok && void run(() => patchOrgMember(node.id, { title: title.trim(), icon }))}>
      <Field label="Title" htmlFor="org-edit-title">
        <input id="org-edit-title" data-org-field="title" className={FIELD_CONTROL} value={title} autoComplete="off" onChange={(e) => setTitle(e.target.value)} />
      </Field>
      <Field label="Icon"><OrgIconPicker value={icon} onChange={setIcon} /></Field>
      <Footer busy={busy} error={error} onClose={onClose} label="Save" ready={ok} />
    </Form>
  );
}

function SuperiorForm({ node, model, onClose }: { node: OrgNode; model: OrgTreeModel; onClose: () => void }) {
  // A stored superior that is no longer a valid choice (archived, say) starts as Default, as the select shows it.
  const stored = node.member?.superiorSessionId ?? null;
  const [value, setValue] = useState<string | null>(() =>
    validSuperiors(model, { projectName: node.projectName ?? "", selfId: node.id, isManager: node.kind === "manager" }).some((c) => c.value === stored) ? stored : null);
  const { busy, error, run } = useWrite(onClose);
  return (
    <Form onSubmit={() => void run(() => patchOrgMember(node.id, { superiorSessionId: value }))}>
      <SuperiorField model={model} project={node.projectName ?? ""} selfId={node.id} isManager={node.kind === "manager"} value={value} onChange={setValue} />
      <Footer busy={busy} error={error} onClose={onClose} label="Change superior" />
    </Form>
  );
}

function DepartmentForm({ node, model, onClose }: { node: OrgNode; model: OrgTreeModel; onClose: () => void }) {
  const [value, setValue] = useState<string | null>(node.departmentId);
  const { busy, error, run } = useWrite(onClose);
  const patch: MemberPatch = { departmentId: value };
  return (
    <Form onSubmit={() => void run(() => patchOrgMember(node.id, patch))}>
      <DepartmentField model={model} project={node.projectName ?? ""} value={value} onChange={setValue} />
      <Footer busy={busy} error={error} onClose={onClose} label="Change department" />
    </Form>
  );
}

function RemoveForm({ node, onClose }: { node: OrgNode; onClose: () => void }) {
  const { busy, error, run } = useWrite(onClose);
  return (
    <Form onSubmit={() => void run(() => removeOrgMember(node.id))}>
      <p className="text-xs text-text-2">
        <b className="text-foreground">{node.name}</b> stops being an agent: it leaves the chart and its department, and whoever reported
        to it moves up. The chat itself, with its history, stays where it is.
      </p>
      <Footer busy={busy} error={error} onClose={onClose} label="Remove role" destructive />
    </Form>
  );
}

const TITLES: Record<string, string> = {
  profile: "Edit title and icon", superior: "Change superior", department: "Change department", remove: "Remove role",
};

export function OrgMemberDialog({ dialog, model, onClose }: {
  dialog: Extract<OrgDialog, { kind: "profile" | "superior" | "department" | "remove" }>;
  model: OrgTreeModel;
  onClose: () => void;
}) {
  const node = model.nodes.get(dialog.id);
  if (!node) return null;
  return (
    <OrgSheet open onClose={onClose} title={`${TITLES[dialog.kind]} · ${node.name}`} testId={dialog.kind}>
      {dialog.kind === "profile" && <ProfileForm node={node} onClose={onClose} />}
      {dialog.kind === "superior" && <SuperiorForm node={node} model={model} onClose={onClose} />}
      {dialog.kind === "department" && <DepartmentForm node={node} model={model} onClose={onClose} />}
      {dialog.kind === "remove" && <RemoveForm node={node} onClose={onClose} />}
    </OrgSheet>
  );
}
