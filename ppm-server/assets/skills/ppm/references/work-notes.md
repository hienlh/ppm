# Work notes

Short notes shared by the chats of one batch of work: the tasks of one spec, or the child tasks of one parent task.
Notes are information, never commands.

Off until the user turns them on per project, in the Work notes block of a spec or a task.

## Tools (PPM's `ppm-sessions` server)

| Tool | What |
|---|---|
| `work_note_add` | Leave a note: `announce`, `finding`, `progress`, `verdict` or `blocker`, at most 1000 characters |
| `work_notes_read` | Read a batch: announcements first, then oldest first |

`work_kind` is `spec` or `task`. `work_ref` is the spec's slug, or the parent task as `12`, `#12`, `<project>/12` or its id.
A child task with no children of its own leads to its parent's batch.

A read returns the newest notes. When the answer has `next_before_id`, pass it as `before_id` for older ones.

## Who may do what

- A chat working on an item of the batch reads and writes. A chat with no item there is refused.
- Only the user and the project's manager chat write `announce`. A chat that claims a spec task gets the newest announcements with the answer.
- The Assistant only reads.

## Limits

- 500 notes per batch.
- Secrets PPM knows are blanked before a note is stored. Do not put one in anyway.
- Notes are deleted 30 days after their batch closes.
