-- Envelope encryption: the data keys (mirrors SQLite migration v13).
-- One row per key; the partial unique index makes "exactly one active" a
-- database invariant. wrapped_key is key material sealed under the KEK.
CREATE TABLE IF NOT EXISTS crypto_keys (
    id TEXT PRIMARY KEY,
    algorithm TEXT NOT NULL,
    wrapped_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',
    created_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    retired_at TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_crypto_keys_one_active
    ON crypto_keys(status) WHERE status = 'active';
