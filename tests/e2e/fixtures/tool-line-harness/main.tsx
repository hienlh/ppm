// Draws the real tool line and the real session-collab card on the real stylesheet, so a browser can measure them.
// Served by `vite.config.mjs` beside it; used by `tests/e2e/tool-line-spinner-size-e2e.mjs`.
import "./harness.css";
import { createRoot } from "react-dom/client";
import { Wrench } from "@/lib/icons";
import { ToolLine } from "@/components/chat/tool-line";
import { SessionCollabToolCard } from "@/components/chat/session-collab-tool-card";
import type { SessionCollabToolCall } from "@/lib/session-collab-tool-call";

const noop = () => {};
const waitingSend: SessionCollabToolCall = {
  tool: "send_to_session",
  sessionId: "11111111-2222-3333-4444-555555555555",
  message: "Please review the spinner fix on the branch and tell me which files changed.\nSecond line that must not show.",
  wait: true,
};

createRoot(document.getElementById("root")!).render(
  <div style={{ maxWidth: "100%", padding: 8 }}>
    <div id="line-running"><ToolLine icon={Wrench} name="Bash" meta="npm test" status="running" onToggle={noop} /></div>
    <div id="line-done"><ToolLine icon={Wrench} name="Bash" meta="npm test" status="done" onToggle={noop} /></div>
    <div id="card-waiting">
      <SessionCollabToolCard call={waitingSend} toolUseId="t1" isError={false} done={false} status="running" projectName="alpha" />
    </div>
  </div>,
);
