import type { ReplyReference } from "./chat-reply";
import { decodeMessageBlocks } from "./chat-message-blocks";
import type { TurnReference } from "./chat-turn-ref";
import type { TaskReference } from "./chat-task-ref";
import type { FromSessionReference } from "./chat-from-session";
import type { AssistantProvenance } from "./assistant-provenance";
import type { UserWordsReference } from "./user-words-block";
import type { CardContextReference } from "./chat-card-context";
import { decodeScheduleRunInCommandArgs, type ScheduleRunReference } from "./chat-schedule-run";
/**
 * Parsing for stored user-message content.
 *
 * What lands in the transcript is not what the user typed: the composer and the
 * runtime wrap it with attachment markers, slash-command tags, an agent
 * delegation prefix, and IDE/system context tags. Both the transcript bubble and
 * the composer's history recall need the same decomposition, so it lives here.
 */

export interface SystemTag {
  name: string;
  label: string;
  content: string;
}

export interface SlashCommand {
  name: string;
  args?: string;
}

const TAG_LABELS: Record<string, string> = {
  "system-reminder": "Context",
  claudeMd: "CLAUDE.md",
  gitStatus: "Git Status",
  currentDate: "Date",
  fast_mode_info: "Fast Mode",
  "available-deferred-tools": "Tools",
  "task-notification": "Task Result",
  environment_details: "Environment",
  "local-command-caveat": "System",
};

/** Extract system-injected XML tags into structured objects + clean text */
export function extractSystemTags(text: string): { cleanText: string; tags: SystemTag[] } {
  const tags: SystemTag[] = [];
  const tagPattern = /<(system-reminder|available-deferred-tools|antml:[\w-]+|fast_mode_info|claudeMd|gitStatus|currentDate|task-notification|environment_details|local-command-caveat)[^>]*>([\s\S]*?)<\/\1>/g;
  let match;
  while ((match = tagPattern.exec(text)) !== null) {
    const name = match[1]!;
    tags.push({
      name,
      label: TAG_LABELS[name] ?? name.replace(/^antml:/, "").replace(/-/g, " "),
      content: match[2]!.trim(),
    });
  }
  const cleanText = text.replace(tagPattern, "").trim();
  return { cleanText, tags };
}

/** Extract slash command tags from user message content */
export function parseCommandTags(text: string): { command: SlashCommand | null; cleanText: string } {
  const nameMatch = text.match(/<command-name>([\s\S]*?)<\/command-name>/);
  if (!nameMatch) return { command: null, cleanText: text };
  const name = nameMatch[1]!.trim();
  const argsMatch = text.match(/<command-args>([\s\S]*?)<\/command-args>/);
  const args = argsMatch?.[1]?.trim() || undefined;
  // Strip all command tags regardless of order
  const cleanText = text
    .replace(/<command-name>[\s\S]*?<\/command-name>/g, "")
    .replace(/<command-message>[\s\S]*?<\/command-message>/g, "")
    .replace(/<command-args>[\s\S]*?<\/command-args>/g, "")
    .trim();
  return { command: { name, args }, cleanText };
}

/** Detect the leading "Use the <agent> agent to" delegation prompt, split off as a chip */
export function parseAgentTag(text: string): { agent: string | null; cleanText: string } {
  const m = text.match(/^Use the (\S+) agent to\s?/);
  if (!m) return { agent: null, cleanText: text };
  return { agent: m[1]!, cleanText: text.slice(m[0].length) };
}

/** Extract the IDE-injected <ide_opened_file> context tag — returns the open file path + cleaned text */
export function parseIdeOpenedFile(text: string): { idePath: string | null; cleanText: string } {
  const tagRe = /<ide_opened_file>([\s\S]*?)<\/ide_opened_file>/g;
  const m = tagRe.exec(text);
  if (!m) return { idePath: null, cleanText: text };
  // Inner format: "The user opened the file <path> in the IDE. ..."
  const pathMatch = m[1]!.match(/opened the file (.+?) in the IDE/);
  const idePath = pathMatch?.[1]?.trim() ?? null;
  const cleanText = text.replace(/<ide_opened_file>[\s\S]*?<\/ide_opened_file>/g, "").trim();
  return { idePath, cleanText };
}

/**
 * Parse user message content, extracting attached file paths and the actual text.
 *
 * Two markers mean the same thing to the reader and different things to the model. An image
 * sent inline says so — the payload is already in the message, and a bare path would invite
 * the model to spend a round trip opening what it was handed. Either way the path is what the
 * chat draws a thumbnail from, so both forms have to be recognised here.
 */
export function parseUserAttachments(content: string): { files: string[]; text: string } {
  // Trailing newlines are optional — an attachment-only message has the marker trimmed to the
  // end of the string (extractTerminalBlocks trims), so the separator newlines may be absent.
  const files: string[] = [];
  let rest = content;
  for (;;) {
    const inline = rest.match(/^\[Attached image \(contents included in this message\): (.+?)\]\n*/);
    if (inline) {
      files.push(inline[1]!);
      rest = rest.slice(inline[0].length);
      continue;
    }
    break;
  }
  if (files.length > 0) {
    // A message may pair inline images with plain file attachments.
    const tail = parseUserAttachments(rest);
    return { files: [...files, ...tail.files], text: tail.text };
  }

  const singleMatch = rest.match(/^\[Attached file: (.+?)\]\n*/);
  if (singleMatch) {
    return { files: [singleMatch[1]!], text: rest.slice(singleMatch[0].length) };
  }

  const multiMatch = rest.match(/^\[Attached files:\n([\s\S]+?)\]\n*/);
  if (multiMatch) {
    const list = multiMatch[1]!.split("\n").map((l) => l.trim()).filter(Boolean);
    return { files: list, text: rest.slice(multiMatch[0].length) };
  }

  return { files: [], text: rest };
}

/** Extract leading terminal code fences from message text */
export function extractTerminalBlocks(text: string): { blocks: string[]; remainingText: string } {
  const blocks: string[] = [];
  let remaining = text;
  const re = /^```(?:bash|sh|shell|zsh)\n([\s\S]*?)\n```\s*(?:\n\n?)?/;
  let match;
  while ((match = remaining.match(re)) !== null) {
    blocks.push(match[1]!);
    remaining = remaining.slice(match[0].length);
  }
  return { blocks, remainingText: remaining.trim() };
}

export interface ParsedUserMessage {
  replyTo: ReplyReference | null;
  /** Turns of other sessions the message points at (the chips under the bubble). */
  turnRefs: TurnReference[] | null;
  /** The PPM tasks the message is about (written by the server alone). */
  taskRefs: TaskReference[] | null;
  /** The session whose AI sent the message, when another session did. */
  fromSession: FromSessionReference | null;
  /** How the PPM Assistant's turn that sent it started, when the Assistant sent it to a manager chat. */
  provenance: AssistantProvenance | null;
  /** Set when PPM forwarded the user's own words from one of the Assistant's cards. */
  userWords: UserWordsReference | null;
  /** The card those words answer, paired with `userWords` by `cardId`. */
  cardContext: CardContextReference | null;
  /** Set when a session schedule sent it, PPM rather than the user typing it then. */
  scheduleRun: ScheduleRunReference | null;
  files: string[];
  /** Body text with the slash-command args folded in, for transcript display */
  text: string;
  /** Body text alone, with the command args kept separate — for recomposing input */
  body: string;
  tags: SystemTag[];
  command: SlashCommand | null;
  terminalBlocks: string[];
  idePath: string | null;
  agent: string | null;
}

/** How Claude Code opens its transcript record of a slash command it ran. */
const COMMAND_RECORD_START = /^<command-(?:message|name)>/;
const COMMAND_RECORD_ARGS = /<command-args>([\s\S]*?)<\/command-args>/;

/**
 * The run block a scheduled slash command carries in its args, read from the message exactly as
 * stored. Only a message that *is* Claude's record of a command counts, and the args are taken before
 * any other tag is stripped: the neutralizer breaks exact sentinels only, so a sentinel typed in two
 * halves around a tag the display strips (`<local-command-stdout>`) would join up after stripping.
 */
function scheduleRunInCommandRecord(raw: string): ScheduleRunReference | null {
  if (!COMMAND_RECORD_START.test(raw)) return null;
  const args = raw.match(COMMAND_RECORD_ARGS)?.[1]?.trim();
  return args ? decodeScheduleRunInCommandArgs(args).scheduleRun : null;
}

/** Full decomposition of a stored user message, outermost wrapper first. */
export function parseUserMessage(content: string): ParsedUserMessage {
  const decoded = decodeMessageBlocks(content);
  const { idePath, cleanText: afterIde } = parseIdeOpenedFile(decoded.content);
  const { blocks, remainingText: afterBlocks } = extractTerminalBlocks(afterIde);
  const parsed = parseUserAttachments(afterBlocks);
  // Strip local-command-stdout/stderr tags but keep their content as plain text
  const withoutCmdOutput = parsed.text
    .replace(/<local-command-(?:stdout|stderr)>([\s\S]*?)<\/local-command-(?:stdout|stderr)>/g, "$1");
  const { cleanText: noSysTags, tags } = extractSystemTags(withoutCmdOutput);
  const { command, cleanText } = parseCommandTags(noSysTags);
  // A scheduled slash command as Claude Code records it: its run block rides in the command's args.
  let scheduleRun = decoded.scheduleRun;
  if (!scheduleRun && command?.args && !decoded.fromSession && !decoded.userWords) {
    scheduleRun = scheduleRunInCommandRecord(decoded.content);
    if (scheduleRun) command.args = decodeScheduleRunInCommandArgs(command.args).args || undefined;
  }
  const { agent, cleanText: body } = parseAgentTag(cleanText);
  const text = command?.args ? (body ? `${command.args}\n\n${body}` : command.args) : body;
  return { files: parsed.files, text, body, tags, command, terminalBlocks: blocks, idePath, agent, replyTo: decoded.replyTo, turnRefs: decoded.turnRefs, taskRefs: decoded.taskRefs, fromSession: decoded.fromSession, provenance: decoded.provenance, userWords: decoded.userWords, cardContext: decoded.cardContext, scheduleRun };
}

/**
 * Rebuild what the user originally typed, for prefilling the composer on history
 * recall. Attachments, terminal blocks, and injected context are dropped — they
 * cannot be re-attached from a keystroke — while a slash command is restored to
 * its typed `/name args` form and the agent comes back as a chip.
 */
export function toComposerDraft(content: string): { agent: string | null; text: string } {
  const parsed = parseUserMessage(content);
  return { agent: parsed.agent, text: typedText(parsed) };
}

/** A parsed message's text as it was written: a slash command back in its `/name args` form. */
export function typedText(parsed: Pick<ParsedUserMessage, "body" | "command">): string {
  const { body, command } = parsed;
  if (!command) return body;
  // Stored names appear both with and without the leading slash — normalise to one.
  const name = command.name.replace(/^\/+/, "");
  const typed = `/${name}${command.args ? ` ${command.args}` : ""}`;
  return body ? `${typed}\n\n${body}` : typed;
}
