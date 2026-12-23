/**
 * Above the composer while its text is an edit of a queued message: what Send will do with it. While the message is
 * held for the edit, Send replaces it and Cancel leaves it as it was; once the original went out or went back to
 * waiting, Send adds a new message, and the banner says so before the person sends. The message's images do not come
 * to the composer, only their marker lines in the text: the banner says how many stay with it (while their lines do).
 */
import { Pencil, X } from "@/lib/icons";
import { ICON_CONTROL_SIZE, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import type { QueuedEditView } from "@/hooks/use-queued-edit";

const TEXT = {
  editing: "Editing a queued message",
  sent: "The original was already sent; Send adds this as a new message.",
  returned: "The original went back to the queue as it was; Send adds this as a new message.",
  paused: "The edit time ran out; the original is paused in the queue",
  reading: "The original is already being read; Send adds this as a new message.",
} satisfies Record<QueuedEditView, string>;

const TEXT_ACTION =
  `inline-flex ${TEXT_CONTROL_HEIGHT} shrink-0 items-center rounded-full px-2.5 text-[11.5px] font-medium text-text-2 ` +
  "transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text max-md:px-[5px]";

/** "1 image kept" / "3 images kept": what stays with an edited message besides its text. */
export function imagesKeptText(n: number): string {
  return n === 1 ? "1 image kept" : `${n} images kept`;
}

export function QueuedEditBanner({ status, imagesKept = 0, onCancel, onDismiss, onEditAgain }: {
  status: QueuedEditView | null;
  /** The images of the message being edited, which stay with it while their marker lines stay in the text. */
  imagesKept?: number;
  onCancel: () => void;
  onDismiss: () => void;
  onEditAgain: () => void;
}) {
  if (!status) return null;
  return (
    <div className="mx-2 mb-1.5 flex items-center gap-2 rounded-xl border border-border-soft bg-panel-2 py-1 pl-3 pr-1 text-[12px] text-text-2" data-testid="queued-edit-banner" data-status={status}>
      <Pencil className="size-3.5 shrink-0 text-text-3" />
      <span className="min-w-0 flex-1">
        {TEXT[status]}
        {status === "editing" && imagesKept > 0 && (
          <span className="text-text-3" title="Delete an image's line in the text to send the edit without it">
            {" · "}{imagesKeptText(imagesKept)}
          </span>
        )}
      </span>
      {status === "editing" && (
        <button type="button" onClick={onCancel} className={TEXT_ACTION} title="Leave the queued message as it was">
          Cancel edit
        </button>
      )}
      {(status === "returned" || status === "paused") && (
        <button type="button" onClick={onEditAgain} className={TEXT_ACTION}>
          Edit again
        </button>
      )}
      {status !== "editing" && (
        <button
          type="button"
          onClick={onDismiss}
          className={`inline-flex ${ICON_CONTROL_SIZE} shrink-0 items-center justify-center rounded-md text-text-3 can-hover:hover:bg-surface-hover can-hover:hover:text-text [&_svg]:size-3.5`}
          aria-label="Dismiss"
          title="Dismiss"
        >
          <X />
        </button>
      )}
    </div>
  );
}
