/**
 * A journal page drawn as Markdown. Its text was written by the user, by chats and by the daily
 * summary, so it is drawn as a card's text is (Markdown only, no image loaded on its own); the chat
 * links PPM puts in each line open the chat here instead of navigating away.
 */
import { MarkdownRenderer } from "@/components/shared/markdown-renderer";
import { openChatSession } from "@/lib/open-chat-session";
import { parseChatLink } from "@/lib/journal/journal-format";
import { toast } from "sonner";

export function JournalPageBody({ body, project }: { body: string; project?: string }) {
  const onClickCapture = (e: React.MouseEvent) => {
    const a = (e.target as HTMLElement).closest("a");
    const chat = parseChatLink(a?.getAttribute("href"));
    if (!chat) return;
    e.preventDefault();
    e.stopPropagation();
    void openChatSession({ projectName: chat.project, sessionId: chat.sessionId, providerId: chat.providerId }).then((ok) => {
      if (!ok) toast.error(`${chat.project} is not a project in this PPM any more.`);
    });
  };
  return (
    <div className="journal-page min-w-0 text-[13.5px] leading-relaxed" onClickCapture={onClickCapture} data-journal-body="">
      <MarkdownRenderer content={body} projectName={project} card />
    </div>
  );
}
