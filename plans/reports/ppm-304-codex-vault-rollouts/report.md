# ppm/304: vault values stayed in the history file of Codex chats on accounts PPM manages

Measured with made-up values in scratch homes on codex 0.177.3. No real rollout was read, scanned or changed.

**1. A managed account's rollout was never cleaned.** After a turn PPM looked for the rollout only in `$CODEX_HOME` or `~/.codex`.
A managed account writes to `<ppm>/codex-accounts/<id>/sessions`, so nothing was found, nothing was replaced and nothing was logged.
Now every copy of the thread in every account's home is cleaned, and a file that cannot be found or never comes to rest is a `WARN`
with the chat's id, never the value or its name.

**2. In the default home the cleaning lost answers.** Codex keeps its rollout open. PPM replaces the file by rename; when the next turn
had started meanwhile, everything that turn wrote went to the unlinked file and was gone, without an error. Now nothing is replaced while
a turn of the chat runs, a prompt schedule's turn included; the cleaning waits and runs once the turn is over.

`live.ts` in this folder shows both on the real codex: `env -i HOME=<scratch> PATH=/usr/bin:/bin bun live.ts <new folder> <ppm-server>
<codex> <free port> <default|managed> vault`.

## A vault value can still be in

- **Old rollouts**, written before this change. Not scanned, not touched. Proposal, needs the user's yes: a command the user starts,
  which first only counts (chat, number of hits, never the value) and then cleans chat by chat while none of them runs. It can only find
  values that are in the vault now, with their tier unlocked.
- **Codex's own databases**, beside the rollouts: `thread_history_1.sqlite` (and its `-wal`) holds the turns, `state_5.sqlite` the title
  and first message. PPM changes neither; nor does the reference. Measured: after
  the scratch runs `thread_history_1.sqlite-wal` held the value, in the default home and in the managed one.
- **A subagent's rollout** (a Codex thread the chat's AI opened). Claude's subagents are cleaned, Codex's are not.
- **The turns of a chat whose PPM stopped** before the cleaning ran: the values are held in memory only (the reference is the same).
