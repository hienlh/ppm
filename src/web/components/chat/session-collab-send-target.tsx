/**
 * Who a message went to, for the card of a `send_to_session` call that is still out: the chat's title,
 * its project and the first line of what was said. Without it a waiting card read only "Message to"
 * and an icon, with nothing to say which chat or what it was asked. A click opens that chat.
 */
import { cn } from "@/lib/utils";
import { messageExcerpt } from "@/lib/session-collab-tool-call";

export function SendTarget({ title, project, message, onOpen }: {
  title: string;
  /** Absent when the project is not known (a chat of the PPM Assistant's own project). */
  project?: string | null;
  message: string;
  /** Absent for a message PPM took to a project's manager: there is no chat id to open. */
  onOpen?: () => void;
}) {
  const excerpt = messageExcerpt(message);
  const body = (
    <>
      <span className="flex min-w-0 items-baseline gap-1.5">
        <span className="min-w-0 truncate font-medium text-text" data-collab-target-title="">{title}</span>
        {project && <span className="shrink-0 max-w-[40%] truncate text-text-3" data-collab-target-project="">· {project}</span>}
      </span>
      {excerpt && <span className="block min-w-0 truncate text-text-subtle" data-collab-target-excerpt="">{excerpt}</span>}
    </>
  );
  const cls = "block w-full min-w-0 rounded-md px-2 py-1 text-left";
  if (!onOpen) return <div className={cls} data-collab-target="">{body}</div>;
  return (
    <button
      type="button"
      onClick={onOpen}
      title={`Open ${title}`}
      data-collab-target=""
      className={cn(cls, "border border-border bg-background/60 can-hover:hover:bg-panel-2/40 transition-colors")}
    >
      {body}
    </button>
  );
}
