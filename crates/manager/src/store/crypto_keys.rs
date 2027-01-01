//! Data keys of the at-rest cipher (`crypto::keys`): one row per key, exactly
//! one `active` at a time (a partial unique index enforces it on both
//! backends). `wrapped_key` is the key material sealed under the KEK and is
//! never logged or returned by any API.

use crate::store::exec::{self, DbPool, DbTx};

use shared::error::AppError;

pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_RETIRED: &str = "retired";

#[derive(Debug, Clone)]
pub struct KeyRow {
    pub id: String,
    pub algorithm: String,
    pub wrapped_key: String,
    pub status: String,
    pub created_by: String,
    pub created_at: String,
    pub retired_at: Option<String>,
}

/// A key about to be inserted by the migration engine (inside its
/// transaction, so the data rewrite and the key swap commit together).
pub struct NewKey<'a> {
    pub id: &'a str,
    pub algorithm: &'a str,
    pub wrapped_key: &'a str,
    pub created_by: &'a str,
    pub created_at: &'a str,
}

fn from_row(r: exec::GenericRow) -> KeyRow {
    KeyRow {
        id: r.text_of("id"),
        algorithm: r.text_of("algorithm"),
        wrapped_key: r.text_of("wrapped_key"),
        status: r.text_of("status"),
        created_by: r.text_of("created_by"),
        created_at: r.text_of("created_at"),
        retired_at: r.opt_text_of("retired_at"),
    }
}

/// All keys, oldest first.
pub async fn list(pool: &DbPool) -> Result<Vec<KeyRow>, AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, algorithm, wrapped_key, status, created_by, created_at, retired_at \
         FROM crypto_keys ORDER BY created_at, id",
        &[],
    )
    .await?;
    Ok(rows.into_iter().map(from_row).collect())
}

pub async fn active(pool: &DbPool) -> Result<Option<KeyRow>, AppError> {
    Ok(exec::fetch_optional(
        pool,
        "SELECT id, algorithm, wrapped_key, status, created_by, created_at, retired_at \
         FROM crypto_keys WHERE status = ?",
        &[STATUS_ACTIVE.into()],
    )
    .await?
    .map(from_row))
}

/// Insert inside the caller's transaction. The partial unique index turns a
/// second `active` insert into a constraint error rather than a split brain.
pub async fn insert_tx(tx: &mut DbTx<'_>, key: &NewKey<'_>) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO crypto_keys (id, algorithm, wrapped_key, status, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            key.id.into(),
            key.algorithm.into(),
            key.wrapped_key.into(),
            key.status().into(),
            key.created_by.into(),
            key.created_at.into(),
        ],
    )
    .await?;
    Ok(())
}

impl NewKey<'_> {
    fn status(&self) -> &'static str {
        STATUS_ACTIVE
    }
}

/// Retire whatever is active (the migration engine calls this right before
/// inserting the successor, in the same transaction).
pub async fn retire_active_tx(tx: &mut DbTx<'_>, retired_at: &str) -> Result<u64, AppError> {
    Ok(tx
        .execute(
            "UPDATE crypto_keys SET status = ?, retired_at = ? WHERE status = ?",
            &[
                STATUS_RETIRED.into(),
                retired_at.into(),
                STATUS_ACTIVE.into(),
            ],
        )
        .await?)
}

/// Re-wrap one key's material under the configured KEK (the self-heal path
/// after `master_key` is configured on an install that started without it).
pub async fn update_wrapped(pool: &DbPool, id: &str, wrapped_key: &str) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE crypto_keys SET wrapped_key = ? WHERE id = ?",
        &[wrapped_key.into(), id.into()],
    )
    .await?;
    Ok(())
}

/// Drop retired keys. Only safe once no ciphertext references them — the
/// migration engine re-seals every v2 value under the new key before it
/// calls this, and legacy rows never carry a v2 key id.
pub async fn delete_retired_tx(tx: &mut DbTx<'_>) -> Result<u64, AppError> {
    Ok(tx
        .execute(
            "DELETE FROM crypto_keys WHERE status = ?",
            &[STATUS_RETIRED.into()],
        )
        .await?)
}
