//! What the encryption settings page shows: the active key, the KEK source,
//! every key on record, and how much pre-envelope data sits in the database
//! unloaded.

use serde::{Deserialize, Serialize};

use shared::error::AppError;

use crate::store::crypto_keys;
use crate::store::exec::{self, DbPool};

use super::aead::Algorithm;
use super::format::{self, KeyInfo};
use super::keys::{KekSource, KeyRing};

/// Every column that holds `KeyRing::seal` output: `(table, column,
/// row-key expression)`, the key valid in both dialects. The migration
/// engine and the startup scan both walk this list — a new encrypted column
/// that is not listed here is invisible to both.
pub const ENCRYPTED_COLUMNS: &[(&str, &str, &str)] = &[
    ("secrets", "value", "id"),
    ("github_connections", "token_ciphertext", "id"),
    ("pipeline_git_hooks", "secret_ciphertext", "id"),
    (
        "environment_secret_overrides",
        "value",
        // composite primary key — the concat is dialect-neutral
        "environment_id || ':' || secret_id",
    ),
    ("hosts", "credential_data", "id"),
    ("hosts", "credential_passphrase", "id"),
    (
        "oidc_settings",
        "client_secret_ciphertext",
        // INTEGER singleton id — cast for the dialect-neutral row-key contract
        "CAST(id AS TEXT)",
    ),
    ("secret_github_binds", "override_value", "id"),
];

/// Masking values inside this JSON column carry the same `buzenc:v2:` prefix
/// on individual string values (see `KeyRing::seal_trigger_params`).
pub const TRIGGER_PARAMS: (&str, &str, &str) = ("jobs", "trigger_params", "id");

/// The prefix an older build wrote into `trigger_params`; the only legacy
/// marker that needs a LIKE scan to find.
const LEGACY_TRIGGER_PREFIX: &str = "buzenc:v1:";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnreadableSurface {
    /// `table.column`
    pub surface: String,
    pub rows: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct UnreadableReport {
    pub total: i64,
    pub surfaces: Vec<UnreadableSurface>,
    /// Jobs whose `trigger_params` still carry `buzenc:v1:` values.
    pub trigger_param_jobs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CryptoStatus {
    pub algorithm: Algorithm,
    pub active_key_id: String,
    pub kek_source: KekSource,
    pub keys: Vec<KeyInfo>,
    pub unreadable: UnreadableReport,
}

/// `YYYY-MM-DD HH:MM:SS`, the stamp format the rest of the schema uses.
pub fn now_stamp() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Count pre-envelope values per surface. Pure prefix test — nothing is
/// decrypted, so this is cheap enough for every startup and status poll.
pub async fn scan_unreadable(pool: &DbPool) -> Result<UnreadableReport, AppError> {
    let mut report = UnreadableReport::default();
    for (table, column, _) in ENCRYPTED_COLUMNS {
        let rows = exec::fetch_scalar_i64(
            pool,
            &format!(
                "SELECT COUNT(*) FROM {table} WHERE {column} IS NOT NULL AND {column} != '' \
                 AND {column} NOT LIKE '{current}%'",
                current = format::PREFIX
            ),
            &[],
        )
        .await?;
        if rows > 0 {
            report.total += rows;
            report.surfaces.push(UnreadableSurface {
                surface: format!("{table}.{column}"),
                rows,
            });
        }
    }
    report.trigger_param_jobs = exec::fetch_scalar_i64(
        pool,
        &format!(
            "SELECT COUNT(*) FROM {} WHERE {} LIKE '%{LEGACY_TRIGGER_PREFIX}%'",
            TRIGGER_PARAMS.0, TRIGGER_PARAMS.1
        ),
        &[],
    )
    .await?;
    report.total += report.trigger_param_jobs;
    Ok(report)
}

/// The full status: loads the ring if needed (which bootstraps the first key
/// on a fresh install), then reads key metadata and the unreadable counts.
pub async fn status(pool: &DbPool, ring: &KeyRing) -> Result<CryptoStatus, AppError> {
    let active = ring
        .active_key()
        .await
        .map_err(|e| AppError::Internal(format!("key ring: {e}")))?;
    let keys = crypto_keys::list(pool)
        .await?
        .into_iter()
        .map(|row| KeyInfo {
            id: row.id,
            algorithm: row.algorithm,
            status: row.status,
            created_at: row.created_at,
            retired_at: row.retired_at,
        })
        .collect();
    Ok(CryptoStatus {
        algorithm: active.algorithm,
        active_key_id: active.id.clone(),
        kek_source: ring.kek_source(),
        keys,
        unreadable: scan_unreadable(pool).await?,
    })
}

/// One startup line per surface with pre-envelope data, plus the total —
/// the operator's cue to run the migration script.
pub fn log_unreadable(report: &UnreadableReport) {
    if report.total == 0 {
        return;
    }
    for surface in &report.surfaces {
        tracing::warn!(
            surface = %surface.surface,
            rows = surface.rows,
            "pre-envelope ciphertext not loaded — run the migration script (docs: encryption at rest)"
        );
    }
    if report.trigger_param_jobs > 0 {
        tracing::warn!(
            jobs = report.trigger_param_jobs,
            "jobs with pre-envelope trigger params — their masking inputs will not open; run the migration script"
        );
    }
    tracing::warn!(
        total = report.total,
        "pre-envelope data is in the database; see Settings → Encryption in the dashboard"
    );
}
