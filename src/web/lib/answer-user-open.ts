/**
 * Answers a manager's `open_for_user` in this browser tab, which the server picked because the
 * user last answered that manager from it: a chat of the manager's project opens the way a card
 * opens one (`openManagerChat`: a window on a desktop, a tab on a phone), a file of that project
 * opens in the project's editor. Says what opened (a toast naming the manager, so a tab appearing
 * by itself is never a mystery), then tells the server over the same `/ws/global` socket.
 *
 * Only these two shapes are ever acted on (`parseUserOpenRequest`); anything else is dropped.
 */
import { toast } from "sonner";
import { useProjectStore } from "@/stores/project-store";
import { showProjectTab } from "@/lib/open-ppm-tab";
import { openManagerChat } from "@/components/assistant/open-manager-chat";
import { parseUserOpenRequest, USER_OPEN_RESULT_EVENT, type UserOpenRequest, type UserOpenResult } from "../../shared/open-for-user";

async function open(req: UserOpenRequest): Promise<void> {
  if (!useProjectStore.getState().projects.some((p) => p.name === req.projectName)) {
    throw new Error(`${req.projectName} is not a project in this PPM.`);
  }
  if (req.kind === "chat") {
    await openManagerChat({ projectName: req.projectName, sessionId: req.sessionId, chat: { title: req.title, providerId: req.providerId } });
    toast.info(`The ${req.projectName} manager opened “${req.title}”.`);
    return;
  }
  if (!(await showProjectTab(req.projectName, "editor", req.filePath))) throw new Error(`${req.projectName} could not be shown.`);
  toast.info(`The ${req.projectName} manager opened ${req.filePath}.`);
}

export async function answerUserOpen(raw: unknown, send: (data: string) => void): Promise<void> {
  const req = parseUserOpenRequest(raw);
  if (!req) return;
  let result: UserOpenResult;
  try {
    await open(req);
    result = { type: USER_OPEN_RESULT_EVENT, requestId: req.requestId, ok: true };
  } catch (e) {
    result = { type: USER_OPEN_RESULT_EVENT, requestId: req.requestId, ok: false, error: (e as Error).message || "It could not be opened." };
  }
  send(JSON.stringify(result));
}
