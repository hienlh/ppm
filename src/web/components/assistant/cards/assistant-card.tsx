/** One PPM Assistant card, drawn by its kind. */
import type { AssistantCard as Card } from "../../../../shared/assistant-cards";
import { ApprovalMirrorCard, QuestionMirrorCard } from "./approval-mirror-card";
import { DecisionCard } from "./decision-card";
import { DigestFold } from "./digest-fold";
import { LessonCard } from "./lesson-card";
import { RetireCard } from "./retire-card";
import { MemoryJobCard } from "./memory-job-card";
import { DailyLessonsCard } from "./daily-lessons-card";
import { BudgetCard, OutcomeCard } from "./outcome-card";
import { RulesChangeCard, RulesNoteCard } from "./rules-cards";
import { McpSignInNoticeCard } from "./mcp-sign-in-notice-card";
import { isMcpSignInCard } from "../../../../shared/mcp-sign-in-card";

export function AssistantCard({ card, onCard }: { card: Card; onCard?: (card: Card) => void }) {
  // An MCP sign-in notice, or one an older PPM filed as an approval: it only tells.
  if (isMcpSignInCard(card)) return <McpSignInNoticeCard card={card} onCard={onCard} />;
  switch (card.kind) {
    case "needs_decision":
    case "urgent":
      return <DecisionCard card={card} onCard={onCard} />;
    case "approval":
      return <ApprovalMirrorCard card={card} onCard={onCard} />;
    case "question":
      return <QuestionMirrorCard card={card} onCard={onCard} />;
    case "done":
    case "failed":
      return <OutcomeCard card={card} onCard={onCard} />;
    case "budget":
      return <BudgetCard card={card} onCard={onCard} />;
    case "digest":
      return <DigestFold card={card} />;
    case "rules_note":
      return <RulesNoteCard card={card} />;
    case "rules_change":
      return <RulesChangeCard card={card} onCard={onCard} />;
    case "lesson":
      if (card.payload.memoryJob) return <MemoryJobCard card={card} onCard={onCard} />;
      // A retire card is a lesson card about a lesson already in force (phase C).
      if (card.payload.daily) return <DailyLessonsCard card={card} onCard={onCard} />;
      return card.payload.retire ? <RetireCard card={card} onCard={onCard} /> : <LessonCard card={card} onCard={onCard} />;
    default:
      return null;
  }
}
