/**
 * The agent mark beside a chat's title in the session lists: the agent's own icon and a small
 * "Agent" label. A label, not a control. The project's manager chat keeps its own "Manager" mark
 * and an archived agent shows none, since it has left the team.
 */
import { cn } from "@/lib/utils";
import { useOrgAgent } from "@/stores/org-store";
import { orgIconComponent } from "@/components/org-chart/org-icons";

export function OrgAgentBadge({ session, className }: { session: { id: string }; className?: string }) {
  const mark = useOrgAgent(session.id);
  if (!mark || mark.archived || mark.manager) return null;
  const Icon = orgIconComponent(mark.icon);
  return (
    <span
      data-org-agent-badge={session.id}
      title={`Agent: ${mark.title}`}
      className={cn(
        "inline-flex h-[18px] shrink-0 items-center gap-1 rounded px-1.5 text-[10.5px] font-semibold tracking-wide",
        "bg-accent-2/15 text-accent-2",
        className,
      )}
    >
      <Icon aria-hidden className="size-3" />
      Agent
    </span>
  );
}
