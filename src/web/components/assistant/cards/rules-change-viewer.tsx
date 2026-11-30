/**
 * One rules card over the app, opened from the link on its Telegram copy (`/rules-change/<id>`):
 * the same card the Assistant shows, with the whole change and Approve / Revert on it. A dialog on a
 * desktop, a bottom sheet below `md`. Loaded only when such an address is opened
 * (`rules-change-viewer-host.tsx`), so the app's first load does not carry the card code.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Loader2 } from "@/lib/icons";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { fetchRulesChangeReview } from "@/lib/assistant-cards-api";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { useRulesChangeViewer } from "@/stores/rules-change-viewer-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { RulesChangeCard } from "./rules-cards";
import type { LoadedRulesChange } from "./rules-change-review";

const messageOf = (e: unknown): string => (e instanceof Error ? e.message : String(e));

function ViewerBody({ cardId }: { cardId: string }) {
  const [loaded, setLoaded] = useState<LoadedRulesChange | null>(null);
  const [error, setError] = useState<string | null>(null);

  const request = useRef<AbortController | null>(null);
  const load = useCallback(() => {
    // Only the newest request may answer: a slow one for an earlier card must not land on this one.
    request.current?.abort();
    const abort = new AbortController();
    request.current = abort;
    setError(null);
    fetchRulesChangeReview(cardId, abort.signal)
      .then((data) => { if (!abort.signal.aborted) setLoaded(data); })
      .catch((e) => { if (!abort.signal.aborted) setError(messageOf(e)); });
  }, [cardId]);
  useEffect(() => {
    setLoaded(null);
    load();
    return () => request.current?.abort();
  }, [load]);

  const onCard = useCallback((card: AssistantCard) => {
    applyAssistantCard(card);
    setLoaded((l) => (l ? { ...l, card } : l));
  }, []);

  if (error) return <p className="text-sm text-error" role="alert" data-rules-change-viewer-error="">Could not open the change: {error}</p>;
  if (!loaded) return <p className="flex items-center gap-2 text-sm text-text-subtle"><Loader2 className="size-3.5 animate-spin" />Loading the change…</p>;
  // After a decision the card is read again, so it shows who decided and the change is gone.
  return <RulesChangeCard key={loaded.card.id} card={loaded.card} initialReview={loaded} onCard={onCard} onDecided={load} />;
}

export default function RulesChangeViewer() {
  const cardId = useRulesChangeViewer((s) => s.cardId);
  const close = useRulesChangeViewer((s) => s.close);
  const isMobile = useIsMobile();
  if (!cardId) return null;
  if (isMobile) {
    return (
      <BottomSheet open onClose={close}>
        <div className="max-h-[85dvh] overflow-y-auto p-3" data-testid="rules-change-viewer">
          <ViewerBody cardId={cardId} />
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close(); }}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-2xl" data-testid="rules-change-viewer">
        <DialogTitle className="text-base">Rules change</DialogTitle>
        <DialogDescription className="sr-only">The whole change, with Approve and Revert.</DialogDescription>
        <ViewerBody cardId={cardId} />
      </DialogContent>
    </Dialog>
  );
}
