CREATE TABLE IF NOT EXISTS memories (
  rid INTEGER PRIMARY KEY,
  id TEXT NOT NULL,
  scope TEXT NOT NULL,
  project_key TEXT NOT NULL,
  path TEXT NOT NULL,
  name TEXT NOT NULL,
  description TEXT NOT NULL,
  type TEXT NOT NULL,
  source TEXT NOT NULL,
  updated TEXT NOT NULL,
  archived INTEGER NOT NULL DEFAULT 0,
  mtime REAL NOT NULL,
  size INTEGER NOT NULL,
  revision TEXT NOT NULL,
  UNIQUE (project_key, id)
);
CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
  name, description, body,
  tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TABLE IF NOT EXISTS vectors (
  id TEXT NOT NULL,
  scope TEXT NOT NULL,
  project_key TEXT NOT NULL,
  model TEXT NOT NULL,
  revision TEXT NOT NULL,
  dims INTEGER NOT NULL,
  data BLOB NOT NULL,
  PRIMARY KEY (project_key, id, model)
);
-- Parts of notes too long for one vector. `chunk_sets` says a note's revision has been cut, even into none.
CREATE TABLE IF NOT EXISTS chunk_sets (
  project_key TEXT NOT NULL,
  id TEXT NOT NULL,
  model TEXT NOT NULL,
  revision TEXT NOT NULL,
  PRIMARY KEY (project_key, id, model)
);
CREATE TABLE IF NOT EXISTS chunks (
  project_key TEXT NOT NULL,
  id TEXT NOT NULL,
  model TEXT NOT NULL,
  start INTEGER NOT NULL,
  text TEXT NOT NULL,
  data BLOB NOT NULL,
  PRIMARY KEY (project_key, id, model, start)
);
