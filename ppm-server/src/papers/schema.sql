-- The paper book (`papers/store.rs`): what the user signed in advance, and every time a paper was shown or spent.
CREATE TABLE IF NOT EXISTS approval_papers(
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  target_json TEXT NOT NULL,
  target_sha256 TEXT NOT NULL,
  label TEXT NOT NULL,
  chat_id TEXT NOT NULL,
  valid_from INTEGER NOT NULL,
  valid_until INTEGER NOT NULL,
  uses_total INTEGER NOT NULL,
  uses_left INTEGER NOT NULL,
  reason TEXT,
  proposed_by TEXT NOT NULL,
  signed_by TEXT NOT NULL,
  signed_via TEXT NOT NULL,
  signed_at INTEGER NOT NULL,
  request_id TEXT,
  status TEXT NOT NULL DEFAULT 'active',
  revoked_at INTEGER,
  revoked_by TEXT,
  CHECK(uses_total BETWEEN 1 AND 5 AND uses_left BETWEEN 0 AND uses_total AND valid_from < valid_until)
);
CREATE INDEX IF NOT EXISTS idx_approval_papers_chat ON approval_papers(chat_id, status);
CREATE TABLE IF NOT EXISTS approval_paper_uses(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  paper_id TEXT NOT NULL REFERENCES approval_papers(id) ON DELETE CASCADE,
  chat_id TEXT NOT NULL,
  at INTEGER NOT NULL,
  event TEXT NOT NULL,
  call_json TEXT,
  note TEXT
);
CREATE INDEX IF NOT EXISTS idx_approval_paper_uses_paper ON approval_paper_uses(paper_id, at);
-- Blind checks (`papers/blind.rs`): a chat's independent verdict on one pull request at one commit, which a merge
-- paper for a pull request touching money or rules needs before it is used.
CREATE TABLE IF NOT EXISTS approval_blind_checks(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  repo TEXT NOT NULL,
  pr INTEGER NOT NULL,
  commit_sha TEXT NOT NULL,
  verdict TEXT NOT NULL CHECK(verdict IN ('match','differs','unsure')),
  checker_chat TEXT NOT NULL,
  cases_json TEXT,
  sources_json TEXT,
  note TEXT,
  at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_approval_blind_checks_pr ON approval_blind_checks(repo, pr, commit_sha);
