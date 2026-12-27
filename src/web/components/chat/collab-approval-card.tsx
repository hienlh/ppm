/**
 * What the user is asked before sessions reach each other: an AI asking to create a session, two
 * sessions at their limit of automatic messages, a message to a session that runs with more
 * rights than the sender, or the PPM Assistant asking to message one of the user's chats. Shown in
 * the asking session's approval slot (and over the history window).
 *
 * The answer goes over HTTP; the card leaves when `approval_resolved` reaches every device showing
 * the chat. Every title and text here came from an AI, so all of it renders as text.
 */
import { SPEC_MANAGER_CAN, SPEC_RESET_WARNING } from "@/lib/spec-manager-grant";
import { useState } from "react";
import { ShieldAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { answerCollabApproval, providerLabel } from "@/lib/session-collab-client";
import { answerLabel, browserGrantHours, pairLimitCountText, workKindText } from "@/lib/session-collab-card-text";
import {
  sessionCollabAnswersFor, type SessionCollabAnswer, type SessionCollabApprovalInput,
} from "../../../shared/session-collab";
import { ProviderBadge } from "./provider-selector";
import { APPROVAL_BUTTON, SummaryBody } from "./approval-card";
import { RememberApprovalControl } from "./remember-approval-control";
import { ApprovalActions, CappedBlock } from "./approval-card-long-content";
import type { CardRememberOffer } from "../../../shared/remembered-approvals";

const MODE_LABELS: Record<string, string> = {
  plan: "Plan",
  default: "Ask",
  acceptEdits: "Smart",
  bypassPermissions: "Bypass permissions",
};
const modeLabel = (mode: string) => MODE_LABELS[mode] ?? mode;

/** How long a text is, as the card states it under the text. */
export function lengthLabel(text: string): string {
  const chars = Array.from(text).length;
  const lines = text.split("\n").length;
  return `${chars.toLocaleString("en-US")} character${chars === 1 ? "" : "s"}${lines > 1 ? `, ${lines.toLocaleString("en-US")} lines` : ""}`;
}

export { answerLabel } from "@/lib/session-collab-card-text";

/** What creating a manager chat lets the Assistant do from then on, stated before the user allows it. */
export const MANAGER_CREATE_CONSEQUENCE = "After this, PPM Assistant can message this chat without asking, also while you are away.";

function heading(input: SessionCollabApprovalInput): string {
  if (input.kind === "create" && input.manager) return `Create the manager chat for ${input.projectName ?? "this project"}`;
  if (input.kind === "create" && input.design) return `The ${input.askedBy === "assistant" ? "Assistant" : "AI"} wants to open a Design chat for ${input.design.title}`;
  if (input.kind === "create") return input.projectName ? `The Assistant wants to open a chat in ${input.projectName}` : "The AI wants to create a session";
  if (input.kind === "pair_limit") return "These sessions reached their message limit";
  if (input.kind === "schedule") {
    return input.action === "create_script" ? "The AI proposes a script schedule"
      : input.action === "enable" ? "The AI wants to turn on a schedule" : "The AI wants to pause a schedule";
  }
  if (input.kind === "org") return input.action === "create_agent" ? "The AI wants to create an agent" : "The AI wants to change an agent";
  if (input.kind === "message") return `The Assistant wants to message a chat in ${input.projectName}`;
  if (input.kind === "browser") return "The AI wants to use PPM's web browser for this whole chat";
  if (input.kind === "design_share") return `The AI wants to share the design ${input.design}`;
  if (input.kind === "tool_action") return TOOL_ACTION_HEADINGS[input.tool] ?? "The AI wants to change something in PPM";
  if (input.kind === "mode") {
    const who = input.askedBy === "assistant" ? "The Assistant" : input.askedBy === "manager" ? "The manager chat" : "A ppm command";
    return `${who} wants to give a chat more rights`;
  }
  if (input.kind === "spec_manager") return `The manager chat asks to manage specs in ${input.projectName}`;
  return "The AI wants to message a session with more rights";
}

/** What a card of a tool that stands in for a `ppm` command asks, by tool; the server's summary says the rest. */
const TOOL_ACTION_HEADINGS: Record<string, string> = {
  ext_run: "The AI wants to run an extension command",
  ext_install: "The AI wants to install an extension",
  git_worktree: "The AI wants to change the repository",
  design_create: "The AI wants to create a design",
};

const BYPASS_NOTE = "That chat runs every tool without asking: whatever it does after this message will not ask you first.";

/** The mode a chat will run the message or task in, called out when it asks nothing. */
function RunsIn({ mode }: { mode: string }) {
  return (
    <>
      <p className="text-xs text-text-primary">
        Runs in <span className="font-medium">{modeLabel(mode)}</span> mode.
      </p>
      {mode === "bypassPermissions" && <p className="text-xs font-medium text-warning">{BYPASS_NOTE}</p>}
    </>
  );
}

export function CollabApprovalCard({ requestId, input, remember }: {
  requestId: string;
  input: SessionCollabApprovalInput;
  /** What "Allow & remember" would remember; absent when the card offers nothing to remember. */
  remember?: CardRememberOffer;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const answer = async (choice: SessionCollabAnswer, rememberIt = false) => {
    setBusy(true);
    setError(null);
    try {
      await answerCollabApproval(requestId, choice, rememberIt);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <div className="rounded-lg border-2 border-warning/40 bg-warning/10 p-3 space-y-2 select-text" data-collab-approval={input.kind}>
      <div className="flex items-center gap-2 text-warning text-sm font-medium">
        <ShieldAlert className="size-4 shrink-0" />
        <span>{heading(input)}</span>
      </div>
      <CollabApprovalBody input={input} />
      {/* Kept in view however long the card is. Stacked bottom-up on a phone: the main answer
          nearest the thumb, Deny furthest from it. */}
      <ApprovalActions>
        <div className="flex flex-col-reverse gap-2 md:flex-row" data-collab-approval-actions="">
          {sessionCollabAnswersFor(input).map((choice) => (
            <button
              key={choice}
              type="button"
              disabled={busy}
              onClick={() => void answer(choice)}
              className={cn(
                APPROVAL_BUTTON,
                choice === "deny"
                  ? "border border-border text-text-primary can-hover:hover:bg-panel-2"
                  : choice === "allow_once"
                    ? "bg-warning text-white can-hover:hover:bg-warning/80"
                    : "border border-warning/50 text-warning can-hover:hover:bg-warning/10",
              )}
            >
              {answerLabel(input, choice)}
            </button>
          ))}
        </div>
        {remember && <RememberApprovalControl offer={remember} disabled={busy} onRemember={() => void answer("allow_once", true)} />}
        {error && <p className="text-xs text-error">{error}</p>}
      </ApprovalActions>
    </div>
  );
}

function CollabApprovalBody({ input }: { input: SessionCollabApprovalInput }) {
  // The server's own summary of the schedule, as the Assistant's schedule cards show it.
  if (input.kind === "schedule" || input.kind === "org" || input.kind === "mode" || input.kind === "tool_action") return <SummaryBody summary={input.summary} />;
  if (input.kind === "create") {
    const work = workKindText(input);
    return (
      <>
        <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs">
          <ProviderBadge providerId={input.providerId} />
          <span className="min-w-0 truncate font-medium text-text-primary">{input.title}</span>
          <span className="text-text-subtle">
            {providerLabel(input.providerId)}{input.model ? ` · ${input.model}` : ""} · depth {input.depth}
          </span>
        </div>
        {work && (
          <p className="text-xs text-text-subtle break-words">
            Kind of work: <span className="font-medium text-text-primary">{work}</span>
          </p>
        )}
        {input.routed && (
          <p className="text-xs text-text-primary break-words">
            Asked for on {providerLabel(input.routed.from)}, starts on {providerLabel(input.routed.to)}. {input.routed.reason}
          </p>
        )}
        {input.design && (
          <p className="text-xs text-text-subtle">
            Design chat for <span className="font-medium text-text-primary">{input.design.title}</span> (designs/{input.design.slug})
          </p>
        )}
        {input.permissionMode && <RunsIn mode={input.permissionMode} />}
        {input.moreRightsThanCreator && (
          <p className="text-xs font-medium text-warning">
            More rights than the chat asking for it, which runs in {modeLabel(input.moreRightsThanCreator.creatorMode)} mode:
            this project starts its chats in at least {modeLabel(input.permissionMode ?? "")} mode.
          </p>
        )}
        {input.manager && <p className="text-xs font-medium text-text-primary">{MANAGER_CREATE_CONSEQUENCE}</p>}
        {input.task && <WholeText label="The whole task" text={input.task} />}
      </>
    );
  }
  if (input.kind === "message") {
    return (
      <>
        <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs">
          <ProviderBadge providerId={input.providerId} />
          <span className="min-w-0 truncate font-medium text-text-primary">{input.targetTitle}</span>
          <span className="text-text-subtle">{input.projectName}</span>
        </div>
        <RunsIn mode={input.permissionMode} />
        <WholeText label="The whole message" text={input.message} />
      </>
    );
  }
  if (input.kind === "browser") {
    return (
      <>
        {input.url && <p className="text-xs text-text-primary break-all">First page: <span className="font-medium">{input.url}</span></p>}
        <p className="text-xs text-text-primary">
          It opens pages, reads them, clicks and types on its own tab. You watch it in the Browser window and can take it back at any time.
        </p>
        <p className="text-xs font-medium text-text-primary">
          One Allow covers this whole chat for {browserGrantHours(input)} hours (or until PPM restarts, if that comes first): it asks no more in that time.
          Ask the PPM Assistant to revoke it any time.
        </p>
        <p className="text-xs text-text-subtle">Sites that browser is signed in to are signed in for the AI too.</p>
      </>
    );
  }
  if (input.kind === "design_share") {
    return (
      <>
        <p className="text-xs text-text-primary">
          A review link to <span className="font-medium">{input.design}</span>{input.label ? <> ({input.label})</> : null}, open for{" "}
          <span className="font-medium">{input.days} {input.days === 1 ? "day" : "days"}</span>, until {new Date(input.expiresAt).toLocaleString()}.
        </p>
        <p className="text-xs text-text-primary break-all">
          It opens at <span className="font-medium">{input.opensAt}</span>
          {input.reviewOnly ? ", the review-only address: reviewers reach the review pages and nothing else of PPM." : ", PPM's own public address."}
        </p>
        <p className="text-xs text-text-subtle">
          {input.snapshot === "current" ? "Reviewers see the design as it is now." : `Reviewers see the snapshot ${input.snapshot}.`}{" "}
          Anyone holding the link can open it until it expires. You can revoke it in the design's Share dialog.
        </p>
      </>
    );
  }
  if (input.kind === "spec_manager") {
    return (
      <>
        <p className="text-xs text-text-primary">
          It could then do everything you can do in the Spec pane for this project's specs: {SPEC_MANAGER_CAN}
        </p>
        <p className="text-xs font-medium text-warning">{SPEC_RESET_WARNING}</p>
        <p className="text-xs text-text-subtle">Allow lasts until you revoke it in Settings → PPM Assistant, where every action it takes is listed.</p>
      </>
    );
  }
  if (input.kind === "pair_limit") {
    return (
      <p className="text-xs text-text-primary">
        This session and <span className="font-medium">{input.targetTitle}</span> {pairLimitCountText(input)} Allowing lets them send {input.grant} more.
        {input.task && (
          <> The task <span className="font-medium">{input.task.ref}</span> {input.task.title} links them: allowing until it closes lets these two message each other without asking until the task is closed.</>
        )}
      </p>
    );
  }
  return (
    <>
      <p className="text-xs text-text-primary">
        To <span className="font-medium">{input.targetTitle}</span>, which runs in{" "}
        <span className="font-medium">{modeLabel(input.targetMode)}</span> mode; this session runs in{" "}
        <span className="font-medium">{modeLabel(input.senderMode)}</span> mode.
      </p>
      {input.message && <WholeText label="The whole message" text={input.message} />}
      <p className="text-xs text-text-subtle">
        Allow for this session lasts until PPM restarts, and ends if that session switches to a mode with more rights.
      </p>
    </>
  );
}

/**
 * Everything the user is approving, line breaks kept, in a box that scrolls inside until the
 * reader expands it. Nothing is cut: what is shown is exactly what would be delivered.
 */
function WholeText({ label, text }: { label: string; text: string }) {
  return (
    <div className="space-y-1">
      <p className="text-xs text-text-subtle">{label} ({lengthLabel(text)}):</p>
      <CappedBlock
        text={text}
        className="text-xs font-mono text-text-secondary whitespace-pre-wrap break-words bg-background rounded p-2 border border-border"
        capClassName="max-h-60 overflow-auto"
      >
        <span data-collab-approval-text>{text}</span>
      </CappedBlock>
    </div>
  );
}
