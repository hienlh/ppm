/**
 * Settings → Tools: PPM's own tools for the AI chat, on or off one by one, for Claude, Codex and
 * Antigravity alike (`ai.ppm_tools`; the defaults are in `src/shared/ppm-tools.ts`).
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { getAISettings, updateAISettings, type AISettings } from "@/lib/api-settings";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { DB_TOOLS } from "../../../shared/db-ai-tools";
import { patchPpmToolSwitches, ppmToolOn, TERMINAL_TOOLS, type PpmTool } from "../../../shared/ppm-tools";
import { FEATURE_INTROS_CHANGED_EVENT } from "../../../shared/feature-intros";
import { useNewFeatures } from "./use-new-features";
import { NewFeaturesSettingsBlock } from "./new-features-settings-block";
import { SESSION_HISTORY_TOOLS } from "../../../shared/session-history-tools";
import { SESSION_COLLAB_TOOLS } from "../../../shared/session-collab";
import { SESSION_SCHEDULE_CREATE_TOOL, SESSION_SCHEDULE_TOOLS } from "../../../shared/session-schedule-tools";
import { SPEC_TOOLS } from "../../../shared/spec-tools";
import { MEMORY_TOOLS } from "../../../shared/memory-tools";
import { JOURNAL_TOOLS } from "../../../shared/journal";
import { PPM_LOGS_SEARCH_TOOL } from "../../../shared/assistant-system-tool-names";
import { USAGE_BREAKDOWN_TOOL } from "../../../shared/usage-breakdown-tool";
import { FIND_REFERENCES_TOOL } from "../../../shared/find-references";
import { NEXT_STEP_TOOL } from "../../../shared/next-step";
import type { SessionCollabSettings } from "../../../shared/session-collab-settings";
import { VAULT_TOOLS } from "../../../shared/vault";
import { PPM_TASK_TOOLS } from "../../../shared/ppm-task-tools";
import { CARD_TOOLS } from "../../../shared/card-withdraw";
import { CHAT_MODE_TOOLS } from "../../../shared/chat-mode-tool";
import { MEMORY_WAIT_TOOLS } from "../../../shared/memory-wait-tool";
import { WORK_NOTES_TOOLS } from "../../../shared/work-notes-tools";
import { OPEN_FOR_USER_TOOLS } from "../../../shared/open-for-user";
import { SectionHeader, SwitchRow } from "./settings-rows";
import { SessionCollabSettingsControls } from "./session-collab-settings-controls";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

const TOOL_COPY: Record<PpmTool, { label: string; note: string }> = {
  open_file: {
    label: "Open files",
    note: "Opens a file in a PPM tab, at a line when it points you at one.",
  },
  open_preview: {
    label: "Show pages",
    note: "Opens a page, chart or report it made in a PPM tab, and reads back its errors and a screenshot. While on, Claude's claude.ai Artifact tool is off.",
  },
  open_branch_review: {
    label: "Open Branch Review",
    note: "Opens Branch Review on a branch it finished work on, so you review every changed file there. Changes nothing.",
  },
  list_tabs: {
    label: "List tabs",
    note: "Reads which PPM tabs are open on each device showing the chat: type, title, project, file or chat. Changes nothing.",
  },
  close_tabs: {
    label: "Close tabs",
    note: "Closes PPM tabs it names. Never one with unsaved changes, a chat draft not sent or a terminal running a command, and never the chat itself.",
  },
  open_url: {
    label: "Show running apps",
    note: "Opens a web server running on this machine, such as a dev server, in a PPM tab. On another device it goes through a private Tailscale forward; it never makes a public link.",
  },
  read_terminal: {
    label: "Read terminals",
    note: "Reads what the terminals of the chat's project printed, so you need not paste an error into the chat.",
  },
  run_in_terminal: {
    label: "Type commands",
    note: "Opens a terminal with a command typed in, for one that needs your password or your eyes. Nothing runs until you press Enter.",
  },
  search_sessions: {
    label: "Search chats",
    note: "Searches the titles and the prompts and answers of this project's chats, never what tools printed, and says which turn each match is in.",
  },
  list_session_turns: {
    label: "List turns",
    note: "Lists the turns of one of this project's chats: number, time and the first line of each prompt.",
  },
  read_session_turns: {
    label: "Read turns",
    note: "Reads chosen turns of this project's chats: prompts, answers and one line per tool call. In another project, only the turns whose links you sent it.",
  },
  db_query: {
    label: "Read databases",
    note: "Runs read-only SQL. It cannot change anything.",
  },
  open_query: {
    label: "Open Query tabs",
    note: "Opens a Query tab holding a script it wrote. You press Run.",
  },
  db_execute: {
    label: "Change databases",
    note: "Runs a change only after you approve it with PPM's password, once, in one transaction.",
  },
  create_session: {
    label: "Create sessions",
    note: "Opens a new session of this project to hand work to. It shows in your session list, and you can open, chat into or stop it.",
  },
  send_to_session: {
    label: "Message sessions",
    note: "Sends a message to another session of this project, and can wait for its reply. Only an explicit message reaches another session.",
  },
  session_status: {
    label: "Check sessions",
    note: "Reads what the linked sessions are doing: running or idle, waiting on you, and the opening of their last answer.",
  },
  design_screenshot: {
    label: "Screenshot designs",
    note: "Renders a design's pages to pictures on this machine, with a Chrome or Edge it finds here, so the AI can look at them and a manager chat can send them to you with a card.",
  },
  design_share_create: {
    label: "Share designs",
    note: "Makes a review link to a design, for people outside PPM. It asks you on a card first, every time, and says where the link opens and how long.",
  },
  design_share_list: {
    label: "List design links",
    note: "Lists the review links of a design that still open, with their expiry.",
  },
  design_share_revoke: {
    label: "Revoke design links",
    note: "Stops a review link from opening. It only takes access away, so it runs without asking.",
  },
  session_schedule_create: {
    label: "Schedule prompts",
    note: "Schedules a prompt into its own chat on a cron, repeating or once. It survives restarts and is delivered when the chat is idle.",
  },
  session_schedule_list: {
    label: "List schedules",
    note: "Lists the prompts scheduled into its own chat, with their next fire.",
  },
  session_schedule_delete: {
    label: "Delete schedules",
    note: "Deletes a prompt scheduled into its own chat. Another chat's schedules are out of its reach.",
  },
  session_schedule_set_enabled: {
    label: "Pause and resume schedules",
    note: "Pauses any schedule of its project at once, and says which. Turns a prompt scheduled into its own chat back on at once, and any other schedule of its project only after you allow a card.",
  },
  session_schedule_claim: {
    label: "Claim schedules",
    note: "Lists a script or prompt schedule of its project that no chat owns in its own footer chip. It never takes one another chat owns; Settings → Schedules can move it.",
  },
  session_schedule_propose_script: {
    label: "Propose script schedules",
    note: "Proposes a script schedule for its project. Nothing is created until you allow a card in PPM showing the whole script, where it runs, when, and which chats it messages.",
  },
  vault_list: {
    label: "List vault items",
    note: "Lists the names, kinds and tiers of your vault's items, never a value.",
  },
  vault_read: {
    label: "Read vault items",
    note: "Reads public items at once. Secure items need your password on a card; a sealed item is shown to you unless you give it to the AI.",
  },
  vault_propose: {
    label: "Propose vault items",
    note: "Asks you to save something to the vault. You pick the tier and confirm with its password.",
  },
  ppm_task_list: {
    label: "List tasks",
    note: "Lists a project's tasks in “what to do first” order, with filters.",
  },
  ppm_task_get: {
    label: "Read tasks",
    note: "Reads one task: its fields, links, children, recent history and what the chat it was handed to is doing.",
  },
  ppm_task_project: {
    label: "Read task settings",
    note: "Reads a project's statuses, members and custom fields.",
  },
  ppm_task_create: {
    label: "Create tasks",
    note: "Adds a task. It is recorded in the task's history and you can undo it.",
  },
  ppm_task_update: {
    label: "Change tasks",
    note: "Changes a task's fields, links or result, with a reason shown in its history. You can undo it.",
  },
  ppm_task_close: {
    label: "Close tasks",
    note: "Closes a task as done or dropped. You can undo it.",
  },
  ppm_task_reorder: {
    label: "Reorder tasks",
    note: "Moves a task up or down among tasks of the same urgency and importance.",
  },
  ppm_task_undo: {
    label: "Undo task changes",
    note: "Undoes a change an AI made, within 90 days, while nobody changed the same fields since.",
  },
  ppm_task_project_update: {
    label: "Change task settings",
    note: "Adds or edits a project's members, statuses and custom fields.",
  },
  ppm_task_notify_manager: {
    label: "Tell the manager now",
    note: "The PPM Assistant only: wakes a project's manager chat about task changes, after you said yes.",
  },
  report_withdraw: {
    label: "Withdraw stale cards",
    note: "A manager chat takes back its cards a newer card replaced or you handled elsewhere (the Assistant too, when you ask it), saying why. Restore brings one back.",
  },
  report_update: {
    label: "Update cards in place",
    note: "A manager chat rewrites one of its decision cards still waiting on you instead of sending another (a new status during an incident). Its old buttons stop working and you are told once.",
  },
  memory_wait: {
    label: "Wait for memory",
    note: "A chat that needs more free memory for a heavy job ends its turn and is woken once that much is free. PPM frees the chat's Claude process while it waits.",
  },
  work_note_add: {
    label: "Write work notes",
    note: "A chat leaves a short note for the other chats of the same spec or parent task. Turn notes on per project in the Work notes block of a spec or parent task.",
  },
  work_notes_read: {
    label: "Read work notes",
    note: "Reads the notes of one spec or parent task: announcements first.",
  },
  open_for_user: {
    label: "Open a chat or file for you",
    note: "A manager chat opens a chat or file of its own project on the screen you last answered it from, or sends the link to Telegram if you answered there. No URLs, terminals or other projects, and it does not read your screen.",
  },
  session_set_mode: {
    label: "Change a chat's mode",
    note: "The PPM Assistant (any project) and a manager chat (its own project) switch one chat's permission mode. Stricter happens at once; more rights wait for your card, in PPM or on Telegram.",
  },
  session_set_model: {
    label: "Change a chat's model",
    note: "The PPM Assistant (any project) and a manager chat (its own project) change one chat's model and effort, the same change as the model chip in that chat's footer. It applies at once and you are told on a card afterwards; the old values are on the card to put back.",
  },
  spec_status: {
    label: "Read the spec",
    note: "Reads where the chat's spec stands: each document, the tasks and their waves, the last test runs.",
  },
  spec_create: {
    label: "Start specs",
    note: "Starts a spec when you ask for one in an ordinary chat, which then works in Spec mode.",
  },
  spec_submit: {
    label: "Submit documents",
    note: "Says requirements, design or tasks are ready. PPM checks them and asks you to approve; the AI never approves.",
  },
  spec_open_design: {
    label: "Draw screens",
    note: "For a spec with a UI: creates its PPM Design and opens it, for the AI to draw the screens you approve before the design.",
  },
  task_start: {
    label: "Start tasks",
    note: "Starts a task of the approved plan, refused while its dependencies are open or a running task shares its files.",
  },
  task_done: {
    label: "Finish tasks",
    note: "Finishes a task (Standard checks). PPM ticks its box in tasks.md.",
  },
  task_red: {
    label: "Run failing tests",
    note: "Thorough checks: PPM runs the task's new tests and must see them fail before the code exists, then locks them.",
  },
  task_green: {
    label: "Run passing tests",
    note: "Thorough checks: PPM runs the locked tests, finishes the task when they pass, then compares the whole suite with the failures it had before.",
  },
  suite_check: {
    label: "Check the suite",
    note: "Thorough checks: runs the whole test suite again after fixing failures it reported.",
  },
  spec_run_sessions: {
    label: "Run the tasks in new chats",
    note: "Only when you ask for it: PPM opens a chat per task, up to three at a time. Run all otherwise hands the tasks to the spec's own chat.",
  },
  memory_search: {
    label: "Search memory",
    note: "Finds memories by words and meaning; answers names and one-line descriptions only.",
  },
  memory_read: {
    label: "Read memory",
    note: "Reads one memory in full.",
  },
  memory_write: {
    label: "Save memory",
    note: "Creates or updates a PPM memory. A memory copied from a provider cannot be changed here.",
  },
  memory_forget: {
    label: "Forget memory",
    note: "Archives a PPM memory. The file is kept.",
  },
  journal_append: {
    label: "Add to the journal",
    note: "Adds one short line (done, decision, blocker or note) to today's page, with the time and a link to the chat.",
  },
  journal_read: {
    label: "Read the journal",
    note: "Reads the project's pages for a day or up to 14 days, e.g. for “what did we do this week”.",
  },
  journal_write_section: {
    label: "Write a journal section",
    note: "Writes or replaces one named section of a day's page, such as Suggestions or Weekly review. Your text, the Summary and the Log stay as they are; every write can be undone in the page's history.",
  },
  work_stats: {
    label: "Work stats",
    note: "Facts from what PPM records: each chat's turns, active time, stops, errors, limit hits and cost; open, overdue, stuck and waiting tasks. Never reads a transcript.",
  },
  ppm_logs_search: {
    label: "Search PPM's logs",
    note: "Reads lines from PPM's own logs (ppm.log, the tunnel's and the browsers' console), at most 500. Secrets, home paths, e-mail addresses, project names and full chat ids are taken out first. Changes nothing.",
  },
  usage_breakdown: {
    label: "Token use breakdown",
    note: "An estimate of where Claude tokens went over the last hours, by project, chat, model or account, counted from this machine's Claude transcripts. Names only this project's chats; other projects show as one total line each. Reads files only.",
  },
  find_references: {
    label: "Find references",
    note: "Lists where a TypeScript function, method or type is declared and used, with test files apart. Only in your projects' folders and their worktrees. One process per checkout, about 1 to 2 GB of memory, closed after 3 quiet minutes; at most two at once.",
  },
  next_step: {
    label: "Next-step box",
    note: "At the end of a turn that leaves you a decision, the AI puts a short question and up to three reply buttons under its answer. A button sends its label as your message; Ctrl/⌘+Enter presses the first while the message box is empty.",
  },
};

const GROUPS: Array<{ title: string; intro: string; tools: readonly PpmTool[] }> = [
  { title: "Tabs", intro: "On the device you are chatting from.", tools: ["open_file", "open_preview", "open_url", "open_branch_review", "list_tabs", "close_tabs"] },
  { title: "Terminal", intro: "PPM's own terminals, on the machine PPM runs on.", tools: TERMINAL_TOOLS },
  {
    title: "Session history",
    intro: "Earlier chats of the chat's own project, read-only. Another project is reachable only through turn links you sent.",
    tools: SESSION_HISTORY_TOOLS,
  },
  {
    title: "Database",
    intro: "On the connections with “Available to the AI chat” on. The AI never sees their passwords.",
    tools: DB_TOOLS,
  },
  {
    title: "Session collaboration",
    intro: "Sessions of one project opening and messaging each other. Every session an AI creates is an ordinary one you can see, open and stop.",
    tools: SESSION_COLLAB_TOOLS,
  },
  {
    title: "Schedules",
    intro: "Prompts a chat schedules into itself, and script schedules it proposes for its project behind a card. Each one is listed in Settings → Schedules, where you can turn it off or delete it.",
    tools: SESSION_SCHEDULE_TOOLS,
  },
  {
    title: "Tasks",
    intro: "Every chat, including manager chats and the PPM Assistant, in projects with Tasks on. A chat started before a change gets it at its next start.",
    tools: PPM_TASK_TOOLS,
  },
  {
    title: "Vault",
    intro: "Your secret vault (Settings → Vault), for ordinary chats. Off until you turn them on here; the PPM Assistant always has them.",
    tools: VAULT_TOOLS,
  },
  {
    title: "Cards",
    intro: "The cards in “Waiting on you”. PPM never closes a card that waits on you by itself; with withdrawal on, the card's own manager may.",
    tools: CARD_TOOLS,
  },
  {
    title: "Chat modes",
    intro: "Ordinary chats never get this tool. Giving a chat more rights always waits for you; no AI can allow it.",
    tools: CHAT_MODE_TOOLS,
  },
  {
    title: "Opening for you",
    intro: "Manager chats only. It opens only on the device you last answered the manager from, never on every device.",
    tools: OPEN_FOR_USER_TOOLS,
  },
  {
    title: "Waiting for memory",
    intro: "How a chat waits for free memory on this machine. It only ever wakes the chat that asked.",
    tools: MEMORY_WAIT_TOOLS,
  },
  {
    title: "Work notes",
    intro: "Short notes the chats of one spec or parent task share. Off until you turn notes on in that project.",
    tools: WORK_NOTES_TOOLS,
  },
  {
    title: "Spec mode",
    intro: "Requirements, design and tasks you approve step by step. Thorough checks run the tests the design names, in the project folder.",
    tools: SPEC_TOOLS,
  },
  {
    title: "Journal",
    intro: "The project's daily journal (Journal in the sidebar). Chats add lines as they work; manager chats can write sections such as Suggestions.",
    tools: JOURNAL_TOOLS,
  },
  { title: "Memory", intro: "PPM's memory store, shared by Claude, Codex and Antigravity.", tools: MEMORY_TOOLS },
  { title: "Logs", intro: "PPM's own logs, as the Logs window shows them.", tools: [PPM_LOGS_SEARCH_TOOL] },
  { title: "Usage", intro: "Where Claude tokens went, counted from this machine's transcripts. A chat sees its own project's chats by name and other projects only as totals.", tools: [USAGE_BREAKDOWN_TOOL] },
  {
    title: "Code",
    intro: "Asks the TypeScript in a repository's own node_modules, on the machine PPM runs on, without asking first.",
    tools: [FIND_REFERENCES_TOOL],
  },
  { title: "Next step", intro: "Reply buttons under an answer, in PPM and on Telegram. Settings → AI Provider also has the fallback for when the AI does not fill it.", tools: [NEXT_STEP_TOOL] },
];

export function ToolsSettingsSection() {
  const [settings, setSettings] = useState<AISettings | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setSettings(await getAISettings());
      setLoadError(null);
    } catch (e) {
      setLoadError(errorText(e));
    }
  }, []);

  const newFeatures = useNewFeatures();
  const newTools = newFeatures.tools;

  useEffect(() => {
    void load();
    // A new-feature question answered on any device rewrites the switches it covers.
    const reload = () => void load();
    window.addEventListener(FEATURE_INTROS_CHANGED_EVENT, reload);
    return () => window.removeEventListener(FEATURE_INTROS_CHANGED_EVENT, reload);
  }, [load]);
  // The switches changed elsewhere (another device, `ppm ai set ppm_tools.<tool>`).
  useSettingsChanged("ai", () => void load());

  // Shown at once, as the server will store it; a refused save reloads what the server has.
  const toggle = useCallback(async (tool: PpmTool, on: boolean) => {
    setSettings((current) => (current ? { ...current, ppm_tools: patchPpmToolSwitches(current.ppm_tools, { [tool]: on }) } : current));
    try {
      setSettings(await updateAISettings({ ppm_tools: { [tool]: on } }));
    } catch (e) {
      toast.error("Could not save", { description: errorText(e) });
      await load();
    }
  }, [load]);

  const changeCollab = useCallback(async (patch: Partial<SessionCollabSettings>) => {
    setSettings((current) => (current ? { ...current, session_collab: { ...current.session_collab, ...patch } } : current));
    try {
      setSettings(await updateAISettings({ session_collab: patch }));
    } catch (e) {
      toast.error("Could not save", { description: errorText(e) });
      await load();
    }
  }, [load]);

  const changeFlag = useCallback(async (patch: Pick<AISettings, "hide_builtin_cron" | "feature_hints">) => {
    setSettings((current) => (current ? { ...current, ...patch } : current));
    try {
      setSettings(await updateAISettings(patch));
    } catch (e) {
      toast.error("Could not save", { description: errorText(e) });
      await load();
    }
  }, [load]);

  if (!settings) {
    return <p className="text-xs text-muted-foreground">{loadError ?? "Loading…"}</p>;
  }

  return (
    <div className="space-y-6">
      <p className="text-xs leading-relaxed text-muted-foreground">
        PPM's own tools for the AI chat, with Claude, Codex and Antigravity alike. New chats get the tools that are
        on; turning one off also stops it in chats already open.
      </p>
      <NewFeaturesSettingsBlock features={newFeatures.settings} />
      <div className="rounded-lg border border-border">
        <SwitchRow
          label="Tell chats which PPM features they have"
          note="Each project chat gets a short list of the PPM features it can use (designs, tasks, cards, schedules…) and when to use them, built from the tools that are on. Not the PPM Assistant or Design chats."
          checked={settings.feature_hints !== false}
          onChange={(on) => void changeFlag({ feature_hints: on })}
        />
      </div>
      {GROUPS.map((group) => (
        <section key={group.title} className="space-y-3">
          <SectionHeader title={group.title}>{group.intro}</SectionHeader>
          <div className="divide-y divide-border rounded-lg border border-border">
            {group.tools.map((tool) => (
              <SwitchRow
                key={tool}
                label={
                  <>
                    {TOOL_COPY[tool].label}
                    <code className="ml-2 font-mono text-[11px] text-muted-foreground">{tool}</code>
                    {newTools.has(tool) && (
                      <span data-new-tool={tool} className="ml-2 rounded bg-primary px-1.5 py-0.5 text-[10px] font-semibold uppercase text-primary-foreground">
                        New
                      </span>
                    )}
                  </>
                }
                note={TOOL_COPY[tool].note}
                checked={ppmToolOn(settings, tool)}
                onChange={(on) => void toggle(tool, on)}
              />
            ))}
          </div>
          {group.tools === SESSION_COLLAB_TOOLS && (
            <SessionCollabSettingsControls stored={settings.session_collab} onChange={changeCollab} />
          )}
          {group.tools === SESSION_SCHEDULE_TOOLS && (
            <div className="rounded-lg border border-border">
              <SwitchRow
                label="Hide Claude's built-in cron tools"
                note={ppmToolOn(settings, SESSION_SCHEDULE_CREATE_TOOL)
                  ? "Claude chats start without CronCreate, CronList and CronDelete, whose jobs end with the chat's process, so Claude schedules through PPM. /loop keeps working."
                  : "Takes effect while “Schedule prompts” is on. Claude only: Codex has no cron tools of its own."}
                checked={settings.hide_builtin_cron !== false}
                onChange={(on) => void changeFlag({ hide_builtin_cron: on })}
              />
            </div>
          )}
        </section>
      ))}
    </div>
  );
}
