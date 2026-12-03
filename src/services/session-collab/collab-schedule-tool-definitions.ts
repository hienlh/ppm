/**
 * What the AI is told about scheduling prompts into its own chat. The shape follows Claude Code's
 * own CronCreate (a 5-field cron, `recurring` true by default, one-shots that delete themselves)
 * so a model that knows that tool needs nothing new; what differs is said plainly: the schedule is
 * PPM's, it survives restarts, and it waits for the chat to be idle.
 */
import { SCHEDULE_LIMITS } from "../../shared/schedule-definition.ts";
import { MAX_SCHEDULES_PER_SESSION } from "../../shared/session-schedule-input.ts";
import {
  SESSION_SCHEDULE_CREATE_TOOL, SESSION_SCHEDULE_DELETE_TOOL, SESSION_SCHEDULE_LIST_TOOL,
  SESSION_SCHEDULE_CLAIM_TOOL, SESSION_SCHEDULE_PROPOSE_SCRIPT_TOOL, SESSION_SCHEDULE_SET_ENABLED_TOOL,
} from "../../shared/session-schedule-tools.ts";

export function sessionScheduleToolDefinitions() {
  return [
    {
      name: SESSION_SCHEDULE_CREATE_TOOL,
      title: "Schedule a prompt in this chat",
      description:
        "Schedule a prompt to be sent into this chat later, on a cron: a reminder, a daily check, a follow-up at a set "
        + "time. When it fires, the prompt arrives in this chat as a message and you work on it then. PPM stores it, so "
        + "it survives PPM and this chat's process restarting; prefer it to any built-in scheduler (CronCreate, "
        + "durable or not) for anything that must still happen after a restart. It is delivered only while the chat "
        + "is idle: a running turn finishes first, and fires missed while waiting (or while PPM was off) arrive once, "
        + "not as a queue. When the user presses Stop in this chat, a fire waiting for it is held until the chat's next "
        + "turn ends or the schedule's next fire, so it does not start the moment the user stopped. A prompt that starts "
        + "with a slash command (\"/review-pr 42\") runs that command or skill in a Claude chat; PPM's note saying this is "
        + "a scheduled run then follows it and reaches the command as part of its arguments, so write the arguments so "
        + "that trailing text does not change what they mean. "
        + `A chat holds at most ${MAX_SCHEDULES_PER_SESSION} schedules; the user sees and can delete `
        + "them in PPM. The result gives the schedule's id and its next fire time.",
      inputSchema: {
        type: "object",
        properties: {
          cron: {
            type: "string",
            description: "Standard 5-field cron expression: \"M H DoM Mon DoW\" (e.g. \"*/30 * * * *\" = every 30 minutes, "
              + "\"0 9 * * 1-5\" = weekdays at 9:00, \"30 14 28 2 *\" = Feb 28 at 14:30). Read in `timezone` when given, "
              + "otherwise in the local time zone of the machine PPM runs on.",
          },
          prompt: { type: "string", description: `The message to deliver at each fire (at most ${SCHEDULE_LIMITS.prompt} characters). Write it so it stands on its own: it arrives later, maybe after this conversation was compacted.` },
          recurring: {
            type: "boolean",
            description: "true (default) = fire on every cron match until deleted. false = fire once at the next match, then "
              + "delete itself. Use false for \"remind me at X\" with a pinned minute, hour, day and month.",
          },
          timezone: { type: "string", description: "IANA time zone the cron is read in, e.g. \"Europe/London\". Leave out for the machine's own." },
          name: { type: "string", description: `A short name shown in PPM's schedule list (at most ${SCHEDULE_LIMITS.name} characters); the prompt's first line by default.` },
          task: {
            type: "string",
            description: "The PPM task this reminds about (\"ppm/12\", \"#12\"), an open task of this chat's project. The "
              + "reminder then shows on the task's page, and closing or deleting the task deletes it. Give it for every "
              + "reminder about a task.",
          },
        },
        required: ["cron", "prompt"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
    {
      name: SESSION_SCHEDULE_LIST_TOOL,
      title: "List this chat's schedules",
      description:
        "List the prompts scheduled into this chat: id, name, cron, time zone, whether it repeats, its next fire, whether a "
        + "fire is waiting for the chat to be idle (or held after the user pressed Stop, until the chat's next turn ends or "
        + "the next fire), and why one is paused. Only this chat's scheduled prompts are under `schedules`; "
        + "`projectSchedules` lists this project's script and prompt schedules (id, name, kind, cron, on or paused), "
        + "which session_schedule_set_enabled can pause or turn on behind a card.",
      inputSchema: { type: "object", properties: {}, additionalProperties: false },
      annotations: { readOnlyHint: true, openWorldHint: false },
    },
    {
      name: SESSION_SCHEDULE_DELETE_TOOL,
      title: "Delete one of this chat's schedules",
      description: "Delete a prompt scheduled into this chat, by the id session_schedule_create or session_schedule_list gave. "
        + "It will not fire again. Only this chat's schedules can be deleted.",
      inputSchema: {
        type: "object",
        properties: { id: { type: "integer", minimum: 1, description: "The schedule's id." } },
        required: ["id"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: true, openWorldHint: false },
    },
    {
      name: SESSION_SCHEDULE_SET_ENABLED_TOOL,
      title: "Pause or turn on a schedule",
      description: "Pause a schedule (enabled: false) or turn it back on (enabled: true) without deleting it, by the id "
        + "session_schedule_list gives. Pausing is done at once: this chat's own scheduled prompts and any script or "
        + "prompt schedule of this chat's project (listed under projectSchedules); the answer names what was paused, "
        + "so tell the user. Turning on is done at once for this chat's own prompts, and for the project's other "
        + "schedules only after the user allows a card in this chat; the call waits for the answer. Schedules of "
        + "other chats or projects are out of reach. Use this instead of deleting and creating a schedule again.",
      inputSchema: {
        type: "object",
        properties: {
          id: { type: "integer", minimum: 1, description: "The schedule's id." },
          enabled: { type: "boolean", description: "false pauses it, true turns it on again." },
        },
        required: ["id", "enabled"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
    {
      name: SESSION_SCHEDULE_PROPOSE_SCRIPT_TOOL,
      title: "Propose a script schedule",
      description:
        "Propose a script schedule for this chat's project: JavaScript that PPM runs in a child process on a cron, "
        + "with no AI turn unless the script asks for one (ctx.ai.chat to message a chat, ctx.notify to notify the "
        + "user). Use it for a watch that should only wake a chat when something changed. Nothing is created until "
        + "the user allows a card in this chat showing the whole script, the folder it runs in (this project's), the "
        + "cron with its time zone and next three runs, the timeout, every input value and the chats it names. The card "
        + "can only be allowed in PPM, so the call does NOT wait for it: it answers `pending` at once with the card's id. "
        + "Carry on; do not propose it again and do not ask the user whether they answered. PPM tells you in a message "
        + "when the user allows or denies it, or when a day passed with no answer. Give either `file`, the absolute path "
        + "of a .ppm-schedule.json template inside this project (read as is; if it changes before the user answers, "
        + "nothing is created), or the fields. A script is an ES module: `export default async function main(ctx)` "
        + "with ctx.inputs, ctx.state (kept between runs), ctx.log, ctx.notify, ctx.ai.chat(key, prompt, { sessionId, "
        + "wait }), ctx.signal. Secret inputs cannot be given here; the user sets them in Settings → Schedules.",
      inputSchema: {
        type: "object",
        properties: {
          file: { type: "string", description: "Absolute path of a .ppm-schedule.json template in this project. Give this or the fields below, not both." },
          name: { type: "string", description: `A short name (at most ${SCHEDULE_LIMITS.name} characters).` },
          description: { type: "string", description: "What it does and when it messages a chat, in a few sentences." },
          mode: { type: "string", enum: ["tick", "always-on"], description: "tick (default): one run per cron fire. always-on: one long-lived process." },
          cron: { type: "string", description: "For tick: 5 fields, or 6 with seconds first (\"0 */5 * * * *\" = every 5 minutes); at most every 5 seconds." },
          script: { type: "string", description: "The whole script, exactly as it will run." },
          inputs: {
            type: "array",
            description: "Inputs the script reads as ctx.inputs: { key, label, type: text|number|boolean|secret, required?, default?, description? }.",
            items: { type: "object" },
          },
          timeoutMinutes: { type: "number", description: "For tick: how long one run may take before it is stopped (default 5)." },
          permissionMode: { type: "string", enum: ["default", "acceptEdits", "plan", "bypassPermissions"], description: "The mode the chat turns it starts with ctx.ai.chat run in (default bypassPermissions, as the Settings form)." },
          timezone: { type: "string", description: "IANA time zone the cron is read in, e.g. \"Europe/London\" (with `file` too). Leave out for the machine's own." },
          inputValues: { type: "object", description: "Values for non-secret inputs, by key (with `file` too, where they override the file's own `values`); an input left out runs on its default." },
        },
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: true },
    },
    {
      name: SESSION_SCHEDULE_CLAIM_TOOL,
      title: "Claim a schedule for this chat",
      description: "Make this chat the owner of a script or prompt schedule of its project that no chat owns yet, so "
        + "this chat's footer chip lists it (session_schedule_list shows each project schedule's `owner`; null means "
        + "nobody). Use it for a schedule this chat runs or receives reports from. Owning changes nothing else: the "
        + "schedule runs as before. A schedule another chat owns is refused; only the user can move it, in Settings → Schedules.",
      inputSchema: {
        type: "object",
        properties: { id: { type: "integer", minimum: 1, description: "The schedule's id, from projectSchedules in session_schedule_list." } },
        required: ["id"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: false },
    },
  ];
}
