CREATE TABLE IF NOT EXISTS proxy_requests (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  endpoint TEXT NOT NULL,
  model TEXT,
  account_id TEXT,
  account_label TEXT,
  caller_ip TEXT,
  caller_ua TEXT,
  status TEXT NOT NULL,
  duration_ms INTEGER,
  created_at TEXT DEFAULT (datetime('now'))
);
CREATE INDEX IF NOT EXISTS idx_proxy_req_created ON proxy_requests(created_at);
CREATE INDEX IF NOT EXISTS idx_proxy_req_caller ON proxy_requests(caller_ip);
