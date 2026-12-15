# Assistant card answers and agent rule suggestions

User card answers are silent news for the main Assistant's next direct user turn. Wake, schedule and other synthetic turns leave the notes queued. A failed render does not consume them. Rules approval/revert, structured questions and tool/script approvals from the originating chat are included alongside forwarded decisions, drafts and replies. Notes describe the decision, not proof that subsequent work completed.

Existing bounds remain: the latest 30 queued notes, with a 12,000-character context entry and a lookup notice when older details do not fit. Acknowledgement follows successful context rendering, not provider acceptance; a provider failure after rendering can still consume that turn's notes. The recent-answer query provides independent recovery from stored card metadata.

`chats_attention` adds read-only `recentlyAnswered`: card ID, kind, normalized outcome, answer time in epoch milliseconds and project. `answeredHours` is configurable per call, default 24, range 1–168. Each group remains bounded; use `card_lookup` for an individual card. No command arguments or card bodies enter the recent-answer metadata.

Held rules results include `cardId`, `appliedCounts` and `pending` (added, removed, nonblank proposed lines). `applied` remains a boolean for compatibility. A repeated held proposal returns its existing card ID. Pending text and the card remain transactional.

Manager done/failed reports already queue news to the Assistant. Failed wake attempts now persist across restart. Three failures set public `wakeStatus=exhausted`, leave the report open and exclude it from automatic expiry. Internally `wake=none` stops the legacy scheduler and `payload.wakeStatus=exhausted` preserves the distinct delivery outcome without rebuilding the card table. `card_lookup`, attention and the report UI expose it. No successful delivery is claimed.

Direct user messages beginning with explicit standing phrases (for example “từ giờ”, “đừng bao giờ”, “from now on”, “always”) can create a self-layer rules draft. Detection uses fixed phrases only, with no model call. It skips questions, quotes, markup/code, multiline or long messages, non-user origins, and layers already holding a draft. Replaying a source message does not suggest it twice. Automatic suggestions affect only the addressed agent; applying a rule to reports is a deliberate Assistant proposal.

Draft cards carry `sourceMessage` (session/message reference, optional project/provider) and `baseHash`. The source button opens the original message. Reading rules uses `agent_rules_get`, a read-only Assistant tool respecting Telegram detail restrictions. `agent_rules_propose` requires self/reports target, source reference and current base hash; it only creates a card. Every such draft requires user approval even in Full mode or with ordinary AI-rule auto-apply enabled. Stale bases are refused. `rules_change_decide` continues to ask the user before approving or reverting.

Validation: Rust tests cover decision kinds/channels, retained notes, recent-answer filtering, held-result receipts, stale bases, mandatory Full-mode approval and persistent wake exhaustion. `tests/e2e/rules-cards-entry-paths.mjs` also covers direct-message suggestions for managers and agents through the real Windows browser card.
