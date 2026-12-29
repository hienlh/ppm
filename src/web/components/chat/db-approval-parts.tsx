import { useState } from "react";
import { api } from "@/lib/api-client";
import { cn } from "@/lib/utils";
import { DB_TYPE_LABELS } from "../../../shared/db-types";
import { DB_ENVIRONMENT_LABELS, dbEnvironment, type DbEnvironment } from "../../../shared/db-environment-label";
import { selfCommitNote, type DbApprovalAnswer, type DbExecuteApprovalInput } from "../../../shared/db-ai-tools";
import { hasHiddenCharacters } from "../../../shared/reveal-hidden-characters";
import { CappedBlock } from "./approval-card-long-content";
import { HIDDEN_CHARACTERS_WARNING } from "./approval-card";
import { SqlCode } from "./sql-code";

/** How loudly each environment is said: live data is red, the rest are quiet. */
const ENVIRONMENT_LOOK: Record<DbEnvironment, string> = {
  prod: "bg-error/15 text-error",
  staging: "bg-warning/15 text-warning",
  demo: "bg-primary/10 text-primary",
  dev: "bg-panel-2 text-text-secondary",
};

/** PROD / STAGING / DEMO / DEV, read from the connection's folder and name; says so when neither tells. */
export function DbEnvironmentBadge({ input }: { input: Pick<DbExecuteApprovalInput, "group" | "connectionName"> }) {
  const env = dbEnvironment(input.group, input.connectionName);
  return (
    <span
      data-db-environment={env ?? "unlabelled"}
      className={cn("rounded px-1.5 py-0.5 text-[10px] font-semibold tracking-wide", env ? ENVIRONMENT_LOOK[env] : "bg-panel-2 text-text-subtle")}
    >
      {env ? DB_ENVIRONMENT_LABELS[env] : "NO ENVIRONMENT LABEL"}
    </span>
  );
}

/**
 * What a database change asks, as the chat's card and the Waiting-on-you card both draw it: the
 * connection and database with the environment, the AI's reason, the exact SQL (highlighted, never
 * reformatted), and what happens to the rows.
 */
export function DbChangeSummary({ input }: { input: DbExecuteApprovalInput }) {
  const selfCommit = selfCommitNote(input.dbType, input.sql);
  // The "\r" of a Windows line end is not a hidden character here.
  const hidden = hasHiddenCharacters(input.sql.replace(/\r\n/g, "\n"));
  return (
    <div className="space-y-2" data-db-change="">
      <div className="flex flex-wrap items-center gap-1.5 text-xs">
        <DbEnvironmentBadge input={input} />
        {input.color && <span className="size-2.5 shrink-0 rounded-full" style={{ backgroundColor: input.color }} />}
        <span className="font-medium text-text-primary">{input.connectionName}</span>
        {input.database && <span className="font-mono text-text-secondary">/ {input.database}</span>}
        <span className="text-text-subtle">{DB_TYPE_LABELS[input.dbType] ?? input.dbType}{input.group ? ` · ${input.group}` : ""}</span>
        {input.readonly && (
          <span className="rounded bg-panel-2 px-1.5 py-0.5 text-[10px] text-text-3">readonly — lifted for this script only</span>
        )}
      </div>
      {input.reason && <p className="whitespace-pre-wrap text-xs text-text-primary">{input.reason}</p>}
      <CappedBlock
        text={input.sql}
        className="whitespace-pre-wrap break-all rounded border border-border bg-background p-2 font-mono text-xs text-text-secondary"
        capClassName="max-h-64 overflow-auto"
      >
        <SqlCode sql={input.sql} />
      </CappedBlock>
      {hidden && <p className="rounded border border-warning/50 bg-warning/15 px-2 py-1.5 text-xs font-medium text-warning" data-db-hidden-characters="">{HIDDEN_CHARACTERS_WARNING}</p>}
      <p className="text-[11px] text-text-subtle">
        Runs once, in one transaction.
        {input.expectedRows != null && ` Rolled back unless exactly ${input.expectedRows} row${input.expectedRows === 1 ? "" : "s"} change.`}
      </p>
      {selfCommit && <p className="text-[11px] text-warning">{selfCommit}</p>}
    </div>
  );
}

/**
 * The answer to a waiting database change: over HTTP, never the chat socket, so a wrong password
 * is said where it was typed while the change keeps waiting, and the password goes nowhere but
 * the one route that checks it. A request already answered on another screen answers 404, which
 * is said in words.
 */
export function useDbApprovalAnswer(requestId: string, input: Pick<DbExecuteApprovalInput, "passwordRequired">, from?: "waiting") {
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState(false);
  const canApprove = !busy && (!input.passwordRequired || password.length > 0);

  const answer = async (approved: boolean) => {
    setBusy(true);
    setError(null);
    const body: DbApprovalAnswer = { approved, ...(approved && input.passwordRequired ? { password } : {}), ...(from ? { from } : {}) };
    try {
      await api.post(`/api/db/ai-approvals/${encodeURIComponent(requestId)}`, body);
      // The card leaves when the server says the request ended; until then it only waits.
      setSent(true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return { password, setPassword, busy, sent, error, canApprove, answer };
}
