//! Re-seal every at-rest value under a new data key — the engine behind
//! "switch algorithm" and "rotate key" on the encryption settings page.
//!
//! One transaction: retire the active key, insert the new one, rewrite every
//! `buzenc:v2:` value (each opened under the key its header names, re-sealed
//! under the new key), then re-open every rewritten value before commit.
//! Pre-envelope rows are left untouched and counted — the one-off script
//! owns those.
//!
//! The in-memory ring switches to the new key **before** the rewrite, so
//! values sealed concurrently already land under it; the previous key stays
//! in the ring as retired, so anything sealed between the rewrite's SELECT
//! and the commit still opens afterwards. Retired keys are therefore never
//! deleted by this engine.
//!
//! SQLite takes a `VACUUM INTO` snapshot first. Postgres relies on the
//! single transaction (a backup is the operator's job).

use serde::{Deserialize, Serialize};

use crate::crypto::aead::Algorithm;
use crate::crypto::format::{self, is_v2};
use crate::crypto::keys::{CryptoError, DataKey, KeyRing};
use crate::crypto::status::{now_stamp, ENCRYPTED_COLUMNS, TRIGGER_PARAMS};
use crate::store::crypto_keys::{self, NewKey};
use crate::store::exec::{DbPool, DbTx, GenericRow, SqlValue};

/// One surface's outcome — also the audit payload's detail.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SurfaceCount {
    /// `table.column`, or `jobs.trigger_params`.
    pub surface: String,
    /// Rows rewritten (for trigger params: jobs rewritten).
    pub resealed: i64,
}

/// What one run did — also the audit payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationReport {
    pub from_key_id: String,
    pub from_algorithm: Algorithm,
    pub to_key_id: String,
    pub to_algorithm: Algorithm,
    /// Rows rewritten, all surfaces together.
    pub resealed: i64,
    pub surfaces: Vec<SurfaceCount>,
    /// Non-empty values without the v2 prefix, left in place for the
    /// one-off migration script.
    pub skipped_legacy: i64,
    /// Path of the `VACUUM INTO` snapshot (SQLite only).
    pub snapshot: Option<String>,
}

/// `POST /api/v1/crypto/migrate` body.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct MigrateRequest {
    /// `aes-256-gcm` or `sm4-gcm`.
    #[schema(value_type = String, example = "sm4-gcm")]
    pub algorithm: Algorithm,
}

/// Switch every value to `target`. Refuses when the active key already uses
/// it — a new key of the same algorithm is [`rotate`].
pub async fn migrate(
    pool: &DbPool,
    ring: &KeyRing,
    target: Algorithm,
    created_by: &str,
) -> Result<MigrationReport, CryptoError> {
    let from = ring.active_key().await?;
    if from.algorithm == target {
        return Err(CryptoError::internal(format!(
            "already using {} — rotate for a new key of the same algorithm",
            target.id()
        )));
    }
    reseal(pool, ring, target, created_by).await
}

/// New key, same algorithm.
pub async fn rotate(
    pool: &DbPool,
    ring: &KeyRing,
    created_by: &str,
) -> Result<MigrationReport, CryptoError> {
    let from = ring.active_key().await?;
    reseal(pool, ring, from.algorithm, created_by).await
}

async fn reseal(
    pool: &DbPool,
    ring: &KeyRing,
    target: Algorithm,
    created_by: &str,
) -> Result<MigrationReport, CryptoError> {
    let _operation = ring.operation.lock().await;
    ring.load().await?;
    let from = ring.active_key().await?;

    let snapshot = snapshot_sqlite(pool).await?;
    let (new_key, wrapped) = ring.generate(target)?;
    let stamp = now_stamp();

    let mut tx = pool
        .begin_immediate()
        .await
        .map_err(|e| CryptoError::internal(format!("begin: {e}")))?;
    let outcome: Result<(i64, Vec<SurfaceCount>, i64), CryptoError> = async {
        crypto_keys::retire_active_tx(&mut tx, &stamp)
            .await
            .map_err(|e| CryptoError::internal(format!("retire data key: {e}")))?;
        crypto_keys::insert_tx(
            &mut tx,
            &NewKey {
                id: &new_key.id,
                algorithm: target.id(),
                wrapped_key: &wrapped,
                created_by,
                created_at: &stamp,
            },
        )
        .await
        .map_err(|e| CryptoError::internal(format!("insert data key: {e}")))?;
        // From here on, concurrent seals use the new key.
        ring.stage(new_key.clone()).await?;
        rewrite_all(pool, &mut tx, ring, &new_key).await
    }
    .await;

    match outcome {
        Ok((resealed, surfaces, skipped_legacy)) => {
            tx.commit()
                .await
                .map_err(|e| CryptoError::internal(format!("commit: {e}")))?;
            tracing::info!(
                from = %from.id,
                to = %new_key.id,
                algorithm = target.id(),
                resealed,
                skipped_legacy,
                "re-sealed at-rest values under a new data key"
            );
            Ok(MigrationReport {
                from_key_id: from.id.clone(),
                from_algorithm: from.algorithm,
                to_key_id: new_key.id.clone(),
                to_algorithm: target,
                resealed,
                surfaces,
                skipped_legacy,
                snapshot,
            })
        }
        Err(error) => {
            let _ = tx.rollback().await;
            // The ring was staged onto the new key; put it back.
            ring.load().await?;
            tracing::error!(error = %error, "re-seal failed — rolled back, nothing written");
            Err(error)
        }
    }
}

/// `(resealed, per-surface, skipped_legacy)`. Reads go through the pool:
/// SQLite's BEGIN IMMEDIATE holds the writer lock; on Postgres the staged
/// ring makes any interleaved write land under the new key anyway.
async fn rewrite_all(
    pool: &DbPool,
    tx: &mut DbTx<'_>,
    ring: &KeyRing,
    new_key: &DataKey,
) -> Result<(i64, Vec<SurfaceCount>, i64), CryptoError> {
    let mut surfaces = Vec::new();
    let mut resealed = 0i64;
    let mut skipped_legacy = 0i64;

    for (table, column, key_expr) in ENCRYPTED_COLUMNS {
        let rows = fetch(
            pool,
            &format!(
                "SELECT {key_expr} AS row_key, {column} AS value FROM {table} \
                 WHERE {column} IS NOT NULL AND {column} != ''"
            ),
        )
        .await?;
        let mut done = 0i64;
        for row in rows {
            let row_key = row.text(0);
            let stored = row.text(1);
            if !is_v2(&stored) {
                skipped_legacy += 1;
                continue;
            }
            let plain = ring.open(&stored).await?;
            let fresh = new_key.seal(plain.as_bytes())?;
            // Roundtrip before the write: the new blob must open under the
            // new key or nothing is committed.
            new_key.open(&format::parse(&fresh)?)?;
            tx.execute(
                &format!("UPDATE {table} SET {column} = ? WHERE {key_expr} = ?"),
                &[SqlValue::Text(fresh), SqlValue::Text(row_key)],
            )
            .await
            .map_err(|e| CryptoError::internal(format!("update {table}.{column}: {e}")))?;
            done += 1;
        }
        if done > 0 {
            surfaces.push(SurfaceCount {
                surface: format!("{table}.{column}"),
                resealed: done,
            });
            resealed += done;
        }
    }

    // jobs.trigger_params: sealed strings nested in a JSON document.
    let (table, column, key_expr) = TRIGGER_PARAMS;
    let jobs = fetch(
        pool,
        &format!(
            "SELECT {key_expr} AS row_key, {column} AS value FROM {table} \
             WHERE {column} LIKE '%buzenc:v2:%'"
        ),
    )
    .await?;
    let mut done = 0i64;
    for row in jobs {
        let row_key = row.text(0);
        let stored = row.text(1);
        let updated = rewalk_trigger_params(&stored, ring, new_key).await?;
        tx.execute(
            &format!("UPDATE {table} SET {column} = ? WHERE {key_expr} = ?"),
            &[SqlValue::Text(updated), SqlValue::Text(row_key)],
        )
        .await
        .map_err(|e| CryptoError::internal(format!("update {table}.{column}: {e}")))?;
        done += 1;
    }
    if done > 0 {
        surfaces.push(SurfaceCount {
            surface: format!("{table}.{column}"),
            resealed: done,
        });
        resealed += done;
    }

    Ok((resealed, surfaces, skipped_legacy))
}

async fn fetch(pool: &DbPool, sql: &str) -> Result<Vec<GenericRow>, CryptoError> {
    crate::store::exec::fetch_all(pool, sql, &[])
        .await
        .map_err(|e| CryptoError::internal(format!("read: {e}")))
}

/// Every `buzenc:v2:` string in the document is opened and re-sealed; the
/// result is verified to open under the new key before it is written.
async fn rewalk_trigger_params(
    stored: &str,
    ring: &KeyRing,
    new_key: &DataKey,
) -> Result<String, CryptoError> {
    let mut value: serde_json::Value = serde_json::from_str(stored)
        .map_err(|e| CryptoError::internal(format!("trigger_params is not JSON: {e}")))?;
    reseal_walk(&mut value, ring, new_key).await?;
    verify_walk(&mut value, new_key).await?;
    serde_json::to_string(&value).map_err(|e| CryptoError::internal(format!("serialize: {e}")))
}

async fn reseal_walk(
    value: &mut serde_json::Value,
    ring: &KeyRing,
    new_key: &DataKey,
) -> Result<(), CryptoError> {
    match value {
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                Box::pin(reseal_walk(item, ring, new_key)).await?;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                Box::pin(reseal_walk(item, ring, new_key)).await?;
            }
        }
        serde_json::Value::String(s) if is_v2(s) => {
            let plain = ring.open(s).await?;
            *s = new_key.seal(plain.as_bytes())?;
        }
        _ => {}
    }
    Ok(())
}

async fn verify_walk(value: &mut serde_json::Value, new_key: &DataKey) -> Result<(), CryptoError> {
    match value {
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                Box::pin(verify_walk(item, new_key)).await?;
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                Box::pin(verify_walk(item, new_key)).await?;
            }
        }
        serde_json::Value::String(s) if is_v2(s) => {
            new_key.open(&format::parse(s)?)?;
        }
        _ => {}
    }
    Ok(())
}

/// `VACUUM INTO` beside the database file before any write.
async fn snapshot_sqlite(pool: &DbPool) -> Result<Option<String>, CryptoError> {
    let Some(sqlite) = pool.as_sqlite() else {
        return Ok(None);
    };
    // PRAGMA database_list: (seq, name, file) — `main` is the second row.
    let path = sqlx::query_scalar::<_, String>(
        "SELECT file FROM pragma_database_list WHERE name = 'main'",
    )
    .fetch_optional(sqlite)
    .await
    .map_err(|e| CryptoError::internal(format!("resolve SQLite path: {e}")))?
    .filter(|path| !path.is_empty());
    // An in-memory database (tests, `sqlite::memory:`) has no file to copy.
    let Some(path) = path else {
        return Ok(None);
    };
    // One snapshot per run: VACUUM INTO refuses to overwrite an existing file.
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let backup = format!(
        "{path}.pre-crypto-migrate-{stamp}-{:04x}",
        rand::random::<u16>()
    );
    sqlx::query("VACUUM INTO ?")
        .bind(&backup)
        .execute(sqlite)
        .await
        .map_err(|e| CryptoError::internal(format!("snapshot to {backup} failed: {e}")))?;
    Ok(Some(backup))
}
