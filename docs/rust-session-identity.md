# Rust session identity

PPM's chat row ID is durable. A provider may give the chat a second ID on its first turn. For Codex, `codex_sessions.id` remains PPM's original ID and `thread_id` is the runtime address. `session_migrated` announces the mapping; it does not rename every stored reference.

Use `basic::sessions::resolve_live_id` when comparing identities or sending work. Use `identity_ids` when reading durable references that may have been written before or after migration. The helper follows the shared provider maps in both directions. `live_id_for_server` also resolves an idle chat after restart, when no in-memory handle exists.

Never compare a resolved thread ID directly with an unresolved `org_members.session_id` or `manager_chats.session_id`. Resolve both sides, or query all aliases. Do not add another provider-specific resolver in a feature module.

## Rules

Rules hashes include the layer ID. Moving a stored layer from PPM ID to thread ID invalidates an already displayed approval, even when its text did not change.

`org::rules::identity::layer_id` selects the existing `self`/`reports` row across aliases. With no existing row it chooses the original PPM ID. Reads, proposals, history, limits and decisions use this same choice. It preserves both older original-ID rows and existing thread-ID rows. Conflicting rows under multiple aliases fail closed rather than silently replacing approved rules.

Select and write a layer inside the existing transaction. Compute proposal hashes from the selected storage ID. Preserve the stored card scope and hash when a provider starts a thread. Project, department, glossary and child-rule scopes are keyed by project/department, so they must not pass through a session-ID mapping.

## Other durable references

- Watches retain their stored IDs and resolve both owner and target when read, listed or handled.
- Card reply delivery and follow-up tracking resolve the runtime address, including after restart.
- Task permissions use the shared alias helper; task listing already resolves original/current working-session IDs.
- Session status discovers relationships under all caller aliases. Messaging keeps original IDs for relationship/permission checks and current IDs for delivery.
- Session schedules retain their existing migration/retarget lifecycle; delivery canonicalization uses the shared resolver.

Regression coverage lives in `org/rules/identity_tests.rs`, `org/rules/migrated_proposal_tests.rs` and adjacent watch, collaboration, manager-card and follow-up tests. `tests/e2e/rules-session-identity-api-smoke.py` exercises a real executable with a fresh `HOME` and `PPM_RS_HOME`, without browser or OS input.
