import { ShieldAlert } from "@/lib/icons";
import { Input } from "@/components/ui/input";
import { type DbExecuteApprovalInput } from "../../../shared/db-ai-tools";
import { cn } from "@/lib/utils";
import { APPROVAL_BUTTON } from "./approval-card";
import { ApprovalActions } from "./approval-card-long-content";
import { DbChangeSummary, useDbApprovalAnswer } from "./db-approval-parts";

/**
 * The prompt for a change the AI asked to make with `db_execute`: the connection, the AI's reason
 * and the exact SQL, run once if the user types PPM's password.
 *
 * The answer goes over HTTP rather than the chat socket, so a wrong password is answered here
 * while the card stays, and the password never travels in the socket's broadcasts. The card
 * leaves when `approval_resolved` arrives, on every device showing the chat. The same change also
 * waits as a card in the PPM Assistant's Waiting-on-you list; both answer through the one route, so
 * whichever is pressed first settles it.
 */
export function DbExecuteApprovalCard({ requestId, input }: { requestId: string; input: DbExecuteApprovalInput }) {
  const { password, setPassword, busy, error, canApprove, answer } = useDbApprovalAnswer(requestId, input);

  return (
    <div className="rounded-lg border-2 border-warning/40 bg-warning/10 p-3 space-y-2 select-text" data-db-execute-approval="">
      <div className="flex items-center gap-2 text-warning text-sm font-medium">
        <ShieldAlert className="size-4" />
        <span>Approve a database change</span>
      </div>
      <DbChangeSummary input={input} />
      {/* The password and the answers stay in view however long the SQL is. */}
      <ApprovalActions>
        <form
          className="flex flex-col gap-2 md:flex-row md:items-center"
          onSubmit={(e) => {
            e.preventDefault();
            if (canApprove) void answer(true);
          }}
        >
          {input.passwordRequired && (
            <Input
              type="password"
              autoComplete="current-password"
              placeholder="PPM password"
              aria-label="PPM password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              aria-invalid={!!error}
              disabled={busy}
              className="h-11 md:h-8 md:max-w-56"
            />
          )}
          <div className="flex gap-2">
            <button
              type="submit"
              disabled={!canApprove}
              className={cn(APPROVAL_BUTTON, "bg-warning text-white can-hover:hover:bg-warning/80")}
            >
              Run once
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void answer(false)}
              className={cn(APPROVAL_BUTTON, "border border-border text-text-primary can-hover:hover:bg-panel-2")}
            >
              Decline
            </button>
          </div>
        </form>
        {error && <p className="text-xs text-error">{error}</p>}
      </ApprovalActions>
    </div>
  );
}
