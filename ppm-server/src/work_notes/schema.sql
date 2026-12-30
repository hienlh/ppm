CREATE TABLE IF NOT EXISTS work_notes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,
    work_kind TEXT NOT NULL CHECK (work_kind IN ('spec','task')),
    work_ref TEXT NOT NULL,
    item_ref TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('announce','finding','progress','verdict','blocker')),
    difficulty TEXT CHECK (difficulty IN ('easy','hard')),
    text TEXT NOT NULL,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('user','manager','chat','server')),
    session_id TEXT,
    created_at INTEGER NOT NULL
  );
CREATE INDEX IF NOT EXISTS idx_work_notes_batch ON work_notes(project, work_kind, work_ref, id);
