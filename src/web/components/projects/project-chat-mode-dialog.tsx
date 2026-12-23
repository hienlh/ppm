/**
 * Project menu → Permissions: the permission mode every new chat of one project starts in
 * (`defaultPermissionMode` in the project's settings). "Provider's default" keeps today's
 * behaviour. Existing chats keep their own mode; a chat another chat creates follows the rule in
 * `childPermissionMode` (`src/shared/chat-permission-mode.ts`). When the user once allowed a chat
 * of the project into Bypass on a mode card, the dialog says so and offers to revoke it.
 *
 * A centred dialog on desktop, a bottom sheet below `md` with its buttons at the bottom.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Check, Hand } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { api } from "@/lib/api-client";
import { getAISettings } from "@/lib/api-settings";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { getModeIcon } from "@/components/chat/mode-selector";
import {
  CHAT_MODE_LABELS, CHAT_PERMISSION_MODES, PROJECT_BYPASS_APPROVAL_KEY, PROJECT_DEFAULT_MODE_KEY, isChatPermissionMode,
  projectBypassApprovalOf, projectDefaultModeOf, type ChatPermissionMode,
} from "../../../shared/chat-permission-mode";
import {
  PROJECT_PROD_HOSTS_KEY, PROJECT_PROD_KEYWORDS_KEY, PROJECT_STRICTNESS_KEY, projectApprovalSettingsOf,
} from "../../../shared/project-approval-settings";
import type { RememberedApprovalsState } from "../../../shared/remembered-approvals";
import { ProjectApprovalFields, splitMarkers, type ApprovalFieldsValue } from "./project-approval-fields";

const DESCRIPTIONS: Record<ChatPermissionMode, string> = {
  plan: "Plans first; makes no changes until you approve the plan.",
  default: "Asks you before each edit and each command.",
  acceptEdits: "Edits files without asking; asks before commands.",
  bypassPermissions: "Runs every tool without asking.",
};

const ASKING_CALLS = "Messages to people, production, hard-to-undo deletes, money, secrets and permission changes";
const BYPASS_WITH_LIMITS = "Runs every tool without asking, except the calls that always ask.";
const LIMITS_SWITCH = "“Always-ask limits also in Bypass”";

/**
 * What Bypass still asks about follows Settings → Approvals' switch, which is off by default.
 * `null`: PPM did not say (the read failed, or an older server), so the text names the switch.
 */
function bypassNote(limitsAsk: boolean | null): string {
  const lead = "Every new chat here, and every chat they open, will run commands and edit files without asking you first.";
  if (limitsAsk === true) return `${lead} ${ASKING_CALLS} still ask.`;
  if (limitsAsk === false) return `${lead} ${ASKING_CALLS} run too: ${LIMITS_SWITCH} is off in Settings → Approvals.`;
  return `${lead} ${ASKING_CALLS} ask only when ${LIMITS_SWITCH} is on in Settings → Approvals.`;
}

/** One choice: null is "the provider's default". */
type Choice = ChatPermissionMode | null;

function ModeOption({ selected, onSelect, icon: Icon, title, description }: {
  selected: boolean; onSelect: () => void; icon: React.ElementType; title: string; description: string;
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      onClick={onSelect}
      className={cn(
        "flex w-full items-start gap-2.5 rounded-md border px-2.5 py-2 text-left transition-colors",
        selected ? "border-primary bg-accent-wash" : "border-border can-hover:hover:bg-panel-2",
      )}
    >
      <Icon className="mt-0.5 size-4 shrink-0 text-text-2" />
      <span className="min-w-0 flex-1">
        <span className="block text-[13px] font-medium text-text">{title}</span>
        <span className="block text-xs text-text-2">{description}</span>
      </span>
      {selected && <Check className="mt-0.5 size-4 shrink-0 text-primary" />}
    </button>
  );
}

export function ProjectChatModeDialog({ projectName, open, onClose }: { projectName: string | null; open: boolean; onClose: () => void }) {
  const isMobile = useIsMobile();
  const [saved, setSaved] = useState<Choice>(null);
  const [choice, setChoice] = useState<Choice>(null);
  const [providerDefault, setProviderDefault] = useState<string | null>(null);
  const [bypassAllowedAt, setBypassAllowedAt] = useState<string | null>(null);
  const [limitsAsk, setLimitsAsk] = useState<boolean | null>(null);
  const [fields, setFields] = useState<ApprovalFieldsValue>({ strictness: "balanced", keywords: "", hosts: "" });
  const [savedFields, setSavedFields] = useState<ApprovalFieldsValue>({ strictness: "balanced", keywords: "", hosts: "" });
  const [revoking, setRevoking] = useState(false);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !projectName) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<Record<string, unknown>>(`/api/projects/${encodeURIComponent(projectName)}/settings`),
      getAISettings().catch(() => null),
      api.get<Partial<RememberedApprovalsState>>("/api/approval-rules").catch(() => null),
    ]).then(([settings, ai, approvals]) => {
      if (cancelled) return;
      setLimitsAsk(typeof approvals?.hardLimitsInBypass === "boolean" ? approvals.hardLimitsInBypass : null);
      const current = projectDefaultModeOf(settings);
      setSaved(current);
      setChoice(current);
      setBypassAllowedAt(projectBypassApprovalOf(settings));
      const approval = projectApprovalSettingsOf(settings);
      const loaded = { strictness: approval.strictness, keywords: approval.productionKeywords.join(", "), hosts: approval.productionHosts.join(", ") };
      setFields(loaded);
      setSavedFields(loaded);
      const mode = ai?.providers?.[ai.default_provider]?.permission_mode;
      setProviderDefault(isChatPermissionMode(mode) ? mode : null);
    }).catch((e: unknown) => {
      if (!cancelled) setError(e instanceof Error ? e.message : String(e));
    }).finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [open, projectName]);

  const save = async () => {
    if (!projectName) return;
    setSaving(true);
    setError(null);
    try {
      await api.patch(`/api/projects/${encodeURIComponent(projectName)}/settings`, {
        [PROJECT_DEFAULT_MODE_KEY]: choice,
        [PROJECT_STRICTNESS_KEY]: fields.strictness,
        [PROJECT_PROD_KEYWORDS_KEY]: splitMarkers(fields.keywords),
        [PROJECT_PROD_HOSTS_KEY]: splitMarkers(fields.hosts),
      });
      toast.success(`Saved permissions for ${projectName}`);
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const revokeBypass = async () => {
    if (!projectName) return;
    setRevoking(true);
    setError(null);
    try {
      await api.patch(`/api/projects/${encodeURIComponent(projectName)}/settings`, { [PROJECT_BYPASS_APPROVAL_KEY]: null });
      setBypassAllowedAt(null);
      toast.success(`Moving a chat in ${projectName} to Bypass asks you again`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setRevoking(false);
    }
  };

  const title = "Project permissions";
  const description = projectName ? `How chats in ${projectName} ask you. Chats that already exist keep their own mode.` : "";
  const changed = choice !== saved || JSON.stringify(fields) !== JSON.stringify(savedFields);
  const body = (
    <div className="flex flex-col gap-1.5" role="radiogroup" aria-label="New chats start in" data-project-chat-mode="">
      <span className="text-[13px] font-medium text-text">New chats start in</span>
      <ModeOption
        selected={choice === null}
        onSelect={() => setChoice(null)}
        icon={Hand}
        title="Provider's default"
        description={`Whatever Settings → AI Provider says${providerDefault ? ` (now ${CHAT_MODE_LABELS[providerDefault as ChatPermissionMode]})` : ""}.`}
      />
      {CHAT_PERMISSION_MODES.map((mode) => (
        <ModeOption
          key={mode}
          selected={choice === mode}
          onSelect={() => setChoice(mode)}
          icon={getModeIcon(mode)}
          title={CHAT_MODE_LABELS[mode]}
          description={mode === "bypassPermissions" && limitsAsk ? BYPASS_WITH_LIMITS : DESCRIPTIONS[mode]}
        />
      ))}
      {choice === "bypassPermissions" && <p className="pt-1 text-xs font-medium text-warning">{bypassNote(limitsAsk)}</p>}
      <p className="pt-1 text-xs text-text-subtle">
        A chat another chat opens takes the higher of its creator's mode and this one.
      </p>
      {bypassAllowedAt && (
        <div className="mt-1 flex items-center gap-2 rounded-md border border-warning/40 bg-warning/10 px-2.5 py-2" data-project-bypass-approval="">
          <p className="min-w-0 flex-1 text-xs text-text">
            You allowed Bypass for this project's chats on {new Date(bypassAllowedAt).toLocaleDateString()}: PPM Assistant
            and the manager chat move a chat here to Bypass without asking.
          </p>
          <Button variant="outline" className={TEXT_BUTTON} onClick={() => void revokeBypass()} disabled={revoking}>
            {revoking ? "Revoking…" : "Revoke"}
          </Button>
        </div>
      )}
      <div className="mt-2 border-t border-border pt-3">
        <ProjectApprovalFields value={fields} onChange={setFields} />
      </div>
      {error && <p className="text-xs text-error">{error}</p>}
    </div>
  );
  const buttons = (
    <>
      <Button variant="ghost" className={TEXT_BUTTON} onClick={onClose} disabled={saving}>Cancel</Button>
      <Button className={TEXT_BUTTON} onClick={() => void save()} disabled={saving || loading || !changed}>
        {saving ? "Saving…" : "Save"}
      </Button>
    </>
  );

  if (isMobile) {
    return (
      <BottomSheet open={open} onClose={onClose} className="max-h-[85vh] p-4">
        <div className="flex flex-col gap-3">
          <div>
            <h2 className="text-base font-semibold text-text">{title}</h2>
            <p className="mt-1 text-sm text-text-2">{description}</p>
          </div>
          <div className="max-h-[55vh] overflow-y-auto">{body}</div>
          {/* Save nearest the thumb. */}
          <div className="flex flex-col-reverse gap-2 [&>button]:w-full">{buttons}</div>
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) onClose(); }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <div className="max-h-[60vh] overflow-y-auto">{body}</div>
        <div className="flex justify-end gap-2 pt-1">{buttons}</div>
      </DialogContent>
    </Dialog>
  );
}
