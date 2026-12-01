CREATE TABLE IF NOT EXISTS vault_keys (
  tier TEXT PRIMARY KEY CHECK (tier IN ('secure', 'sealed')),
  kdf TEXT NOT NULL,
  kdf_params TEXT NOT NULL,
  salt BLOB NOT NULL,
  dek_nonce BLOB NOT NULL,
  wrapped_dek BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  failed_attempts INTEGER NOT NULL DEFAULT 0,
  locked_until INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS vault_items (
  id TEXT PRIMARY KEY,
  tier TEXT NOT NULL CHECK (tier IN ('public', 'secure', 'sealed')),
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  value_plain TEXT,
  ciphertext BLOB,
  nonce BLOB,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  CHECK (
    (tier = 'public' AND value_plain IS NOT NULL AND ciphertext IS NULL AND nonce IS NULL)
    OR (tier <> 'public' AND value_plain IS NULL AND ciphertext IS NOT NULL AND nonce IS NOT NULL)
  )
);
CREATE INDEX IF NOT EXISTS idx_vault_items_tier ON vault_items(tier);

CREATE TABLE IF NOT EXISTS vault_attachments (
  id TEXT PRIMARY KEY,
  item_id TEXT NOT NULL,
  tier TEXT NOT NULL CHECK (tier IN ('secure', 'sealed')),
  label TEXT NOT NULL,
  mime TEXT NOT NULL,
  size INTEGER NOT NULL,
  file_id TEXT NOT NULL UNIQUE,
  meta_nonce BLOB NOT NULL,
  meta_ciphertext BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_vault_attachments_item ON vault_attachments(item_id);
