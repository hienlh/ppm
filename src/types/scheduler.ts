/** Scheduled-agent types — rows in `schedules` / `schedule_runs` (snake_case mirrors SQLite). */

export type RunStatus = "running" | "done" | "error" | "skipped";

/**
 * `prompt`: a message sent to the schedule's own chat. `script`: JavaScript run in a child process.
 * `session`: a message delivered into an existing chat, on that chat's own settings, once it is idle.
 */
export type ScheduleKind = "prompt" | "script" | "session";
/** `tick`: one short run per cron fire. `always-on`: a daemon PPM keeps alive. A prompt is always `tick`. */
export type ScheduleMode = "tick" | "always-on";
export type ScheduleInputType = "text" | "number" | "boolean" | "secret";
export type ScheduleInputValue = string | number | boolean;

/** An input a script schedule declares. Its value is stored apart from the declaration. */
export interface ScheduleInputDecl {
  key: string;
  label: string;
  type: ScheduleInputType;
  required?: boolean;
  /** Never on a secret: a template carrying one would be sharing it. */
  default?: ScheduleInputValue;
  description?: string;
}

export interface Schedule {
  id: number;
  name: string;
  cron_expr: string;
  provider_id: string;
  project_path: string;
  prompt: string;
  permission_mode: string;
  max_turns: number | null;
  timeout_ms: number;
  enabled: number;
  session_id: string | null;
  last_run_at: string | null;
  next_fire_at: string | null;
  created_at: string;
  updated_at: string;
  kind: ScheduleKind;
  mode: ScheduleMode;
  description: string;
  /** Script source; null for a prompt schedule. */
  script: string | null;
  /** JSON array of {@link ScheduleInputDecl}. */
  inputs_json: string;
  /** JSON object of the non-secret input values. */
  input_values_json: string;
  /** The secret input values, encrypted. Never leaves the server. */
  secrets_enc: string | null;
  /** The script's `ctx.state`, as JSON. */
  state_json: string | null;
  /** The chat a session schedule delivers into; null for the other kinds. */
  target_session_id: string | null;
  /**
   * The chat whose AI created this schedule (any kind), so that chat's footer chip lists it; null
   * for one a person made in Settings or the CLI, or one older than the column that PPM could not
   * trace back to a chat.
   */
  created_by_session_id: string | null;
  /** IANA time zone the cron is read in; null is the machine's own. */
  timezone: string | null;
  /** 0: fires once, at the first match, and is deleted once that fire is delivered. */
  recurring: number;
  /** When a session schedule came due and is still waiting to be delivered (ISO). */
  pending_since: string | null;
  /** Why a session schedule stopped firing (its chat is gone, say); null while it can fire. */
  paused_reason: string | null;
  /** The task a session schedule reminds about; the task owns it and deletes it when closed. */
  task_id: string | null;
  /** Key of the problem the user dismissed in the Schedules window (`shared/schedule-attention.ts`). */
  attention_dismissed: string | null;
}

/**
 * What a script schedule's process is doing. `starting`: on, and not started yet (the server is
 * still settling what the previous one left). `blocked`: a previous process could not be stopped,
 * so this one is not started at all.
 */
export type ScheduleRunState = "idle" | "running" | "starting" | "stopping" | "restarting" | "failed" | "blocked" | "stopped";

export interface ScheduleStatusView {
  state: ScheduleRunState;
  pid: number | null;
  /** When the running process started. */
  since: string | null;
  /** When a crashed always-on process starts again. */
  restartAt: string | null;
  restarts: number;
  lastError: string | null;
}

/** A schedule as the API answers it: never the secrets, not even encrypted, and not the state. */
export interface ScheduleView extends Omit<Schedule, "secrets_enc" | "state_json" | "inputs_json" | "input_values_json"> {
  inputs: ScheduleInputDecl[];
  /** The non-secret input values. */
  inputValues: Record<string, ScheduleInputValue>;
  /** Which secret inputs have a value saved. */
  secretsSet: string[];
  status: ScheduleStatusView;
  /** A session schedule's chat as the user knows it; null when it has no title (or is not a session schedule). */
  target_title?: string | null;
  /** The owning chat (`created_by_session_id`) as the user knows it; null when it has no title or no owner. */
  owner_title?: string | null;
  /** The owning chat's provider; null when PPM has none recorded for it. */
  owner_provider_id?: string | null;
  /** The owning chat is a PPM Assistant chat, which opens in the Assistant rather than in a project. */
  owner_is_assistant?: boolean;
  /**
   * A session schedule's pending fire held because the user stopped a turn in its chat: it goes once
   * that chat's next turn ends or the schedule's next fire comes due. Absent for other kinds.
   */
  held_after_stop?: boolean;
}

/** The newest run of a schedule that did something (a skipped tick is not one). */
export interface ScheduleLastRun {
  id: number;
  status: RunStatus;
  started_at: string;
  ended_at: string | null;
  error: string | null;
  session_id: string | null;
}

/** The task a reminder belongs to, as the Schedules window names it. */
export interface ScheduleTaskLink {
  id: string;
  /** `ppm/12`. */
  ref: string;
  title: string;
  project: string;
  closed: boolean;
}

/**
 * A schedule as the Schedules window lists it: the view plus what the window shows beside it,
 * read in one request so the window and the rail's count need nothing else.
 */
export interface ScheduleOverview extends ScheduleView {
  last_run: ScheduleLastRun | null;
  /** The registered project whose folder the schedule runs in; null when none is. */
  project_name: string | null;
  /**
   * The mode its turns really run in. A prompt schedule's own; a session schedule's is its chat's
   * (the stored column is unused for those), else the provider's default.
   */
  effective_permission_mode: string;
  /** The next fires (ISO, UTC) as the host computes them; empty when it is off or always on. */
  next_fires: string[];
  task: ScheduleTaskLink | null;
}

export interface ScheduleRun {
  id: number;
  schedule_id: number;
  session_id: string | null;
  rotated_to_session_id: string | null;
  /** The turn of `session_id` this run was, when the provider named it; null for older runs and script ticks. */
  turn_id?: string | null;
  status: RunStatus;
  output_truncated: string | null;
  context_window_pct: number | null;
  cost_usd: number | null;
  error: string | null;
  started_at: string;
  ended_at: string | null;
}

export interface NewSchedule {
  name: string;
  cron_expr: string;
  provider_id: string;
  project_path: string;
  prompt: string;
  permission_mode?: string;
  max_turns?: number | null;
  timeout_ms?: number;
  enabled?: boolean;
  next_fire_at?: string | null;
  kind?: ScheduleKind;
  mode?: ScheduleMode;
  description?: string;
  script?: string | null;
  inputs_json?: string;
  input_values_json?: string;
  secrets_enc?: string | null;
  target_session_id?: string | null;
  created_by_session_id?: string | null;
  timezone?: string | null;
  recurring?: boolean;
  task_id?: string | null;
}

/** Result of one schedule execution (returned by scheduler-runner). */
export interface RunResult {
  status: Extract<RunStatus, "done" | "error">;
  output: string;
  contextWindowPct?: number;
  costUsd?: number;
  error?: string;
  rotatedToSessionId?: string;
  /** The turn the run's prompt opened in its chat (`turn_started`), when the provider named it. */
  turnId?: string;
}

/** What the scheduler runs schedules with; constructor-injected (`scheduler.service.ts`). */
export interface SchedulerRunner {
  ensureScheduleSession(schedule: Schedule): Promise<string>;
  runScheduleOnce(schedule: Schedule, sessionId: string, onTurnStarted?: (turnId: string) => void): Promise<RunResult>;
  /** One tick of a script schedule, to the end of its process. */
  runScriptTick(schedule: Schedule): Promise<void>;
}

/** The processes of always-on script schedules (`schedule-script/always-on-supervisor.ts`). */
export interface AlwaysOnScripts {
  /** Settles what a previous server left behind; no script starts before it is done. */
  prepare(): Promise<void>;
  sync(): void;
  restart(id: number): Promise<void>;
  isRunning(id: number): boolean;
  stopAll(reason: string): void;
}
