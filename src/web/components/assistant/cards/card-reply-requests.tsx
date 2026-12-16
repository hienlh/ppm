import { useState } from "react";
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { TEXT_BUTTON } from "@/lib/control-size";
import { applyOpenCardResult } from "@/stores/assistant-open-cards-store";
import { ASSISTANT_CARD_EVENT } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { FollowUpNewCards } from "./card-followup-new-cards";
import { CardText, cardTime } from "./card-shell";

/** Result controls never submit, restore or rewrite the original approval. */
export function CardReplyRequests({ card }: { card: AssistantCard }) {
  const [busy, setBusy] = useState<string>();
  const change = async (id: string, action: "close" | "retry" | "read") => {
    setBusy(id);
    try {
      const result = await api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(card.id)}/replies/${encodeURIComponent(id)}/${action}`);
      applyOpenCardResult(result.card);
      window.dispatchEvent(new CustomEvent(ASSISTANT_CARD_EVENT, { detail: { card: result.card } }));
    } catch (error) { toast.error("Could not update this request", { description: String(error) }); }
    finally { setBusy(undefined); }
  };
  return <div className="mx-3.5 mb-3 space-y-3" data-card-reply-requests="">
    {card.replyRequests?.map(request => <section key={request.id} className="rounded border border-border bg-panel-2 p-3" data-reply-state={request.state}>
      <p className="text-xs text-text-secondary">Your request · {cardTime(request.createdAt)}</p>
      <CardText text={request.reply || "Attached files"} fold projectName={card.projectName} />
      <p className="mt-3 text-xs font-medium text-primary">{request.state === "closed" ? "Closed" : request.state === "result" ? "The manager's result" : request.state === "blocked" ? "Result blocked" : "Waiting for result"}{request.unread ? " · New" : ""}</p>
      {request.result && <CardText text={request.result} fold projectName={card.projectName} />}
      {request.resultCard && <FollowUpNewCards card={card} newCards={[{ id: request.resultCard, title: "Linked result card" }]} at={request.updatedAt} />}
      {request.userNotified && request.state !== "result" && request.state !== "closed" && <p className="mt-2 text-xs text-text-secondary">Still waiting. Automatic reminders have stopped.</p>}
      {request.state !== "closed" && <div className="mt-2 flex flex-wrap gap-2">
        {request.unread && <button className={TEXT_BUTTON} disabled={busy === request.id} onClick={() => void change(request.id, "read")}>Mark read</button>}
        {request.state !== "result" && (request.managerReminded || request.userNotified || request.state === "blocked") && <button className={TEXT_BUTTON} disabled={busy === request.id} onClick={() => void change(request.id, "retry")}>Ask again</button>}
        <button className={TEXT_BUTTON} disabled={busy === request.id} onClick={() => void change(request.id, "close")}>Close request</button>
      </div>}
    </section>)}
  </div>;
}
