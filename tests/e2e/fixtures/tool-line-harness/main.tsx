// Draws the real tool line and the real session-collab card on the real stylesheet, so a browser can measure them.
// Served by `vite.config.mjs` beside it; used by `tests/e2e/tool-line-spinner-size-e2e.mjs`.
import "./harness.css";
import { createRoot } from "react-dom/client";
import { Wrench } from "@/lib/icons";
import { ToolLine } from "@/components/chat/tool-line";
import { SessionCollabToolCard } from "@/components/chat/session-collab-tool-card";
import { MessageList } from "@/components/chat/message-list";
import { AgentSessionProvider } from "@/components/chat/agent-session-context";
import type { ChatMessage } from "@/types/chat";
import type { SessionCollabToolCall } from "@/lib/session-collab-tool-call";

const noop = () => {};
const waitingSend: SessionCollabToolCall = {
  tool: "send_to_session",
  sessionId: "11111111-2222-3333-4444-555555555555",
  message: "Please review the spinner fix on the branch and tell me which files changed.\nSecond line that must not show.",
  wait: true,
};

/**
 * `?scene=assistant-list`: the real transcript list of the PPM Assistant's window (project `__assistant__`) with a
 * send_to_session still waiting at its foot, over a stub of `/api/chat/sessions/status` that names the target chat
 * (see the test), in a window the size of the Assistant's. The scroll puck sits over the foot of that list.
 */
const scene = new URLSearchParams(location.search).get("scene");
const TARGET = "213a63e0-1111-4222-8333-444455556666";
// Enough earlier turns that the transcript scrolls and its foot, with the waiting card, is at the bottom of the window.
const earlier: ChatMessage[] = Array.from({ length: 12 }, (_, i): ChatMessage => (
  i % 2 === 0
    ? { id: `e${i}`, role: "user", content: `Earlier question ${i / 2 + 1}`, timestamp: "2026-12-29T16:00:00.000Z" }
    : { id: `e${i}`, role: "assistant", content: `An earlier answer, number ${(i + 1) / 2}, long enough to take a line or two in a narrow window.`, timestamp: "2026-12-29T16:00:05.000Z" }
));
const messages: ChatMessage[] = [
  ...earlier,
  { id: "u1", role: "user", content: "Ask QL Nxsys what Andy wrote last", timestamp: "2026-12-29T17:00:00.000Z" },
  {
    id: "a1", role: "assistant", content: "", timestamp: "2026-12-29T17:00:05.000Z",
    events: [{
      type: "tool_use", tool: "mcp__ppm-sessions__send_to_session", toolUseId: "t-wait",
      input: { session_id: TARGET, wait: true, message: "Miu: anh vừa hỏi, nguyên văn: \"andy mới nhắn gì nữa á\". Tin mới nhất Miu thấy là gì?" },
    }],
  },
];

if (scene === "assistant-list") {
  createRoot(document.getElementById("root")!).render(
    <AgentSessionProvider value={{ projectName: "__assistant__", providerId: "claude", sessionId: "assistant-chat" }}>
      <div id="list-frame" style={{ height: "100vh", display: "flex", flexDirection: "column" }}>
        <MessageList messages={messages} pendingApproval={null} onApprovalResponse={noop} isStreaming projectName="__assistant__" sessionId="assistant-chat" providerId="claude" />
      </div>
    </AgentSessionProvider>,
  );
} else createRoot(document.getElementById("root")!).render(
  <div style={{ maxWidth: "100%", padding: 8 }}>
    <div id="line-running"><ToolLine icon={Wrench} name="Bash" meta="npm test" status="running" onToggle={noop} /></div>
    <div id="line-done"><ToolLine icon={Wrench} name="Bash" meta="npm test" status="done" onToggle={noop} /></div>
    <div id="card-waiting">
      <SessionCollabToolCard call={waitingSend} toolUseId="t1" isError={false} done={false} status="running" projectName="alpha" />
    </div>
  </div>,
);
