//! Platform-level runtime settings (admin-editable, DB-backed).
//!
//! Precedence: **DB override > manager.toml default** — a missing row means
//! "use the default". Values are plain strings; interpretation and validation
//! live in [`setting_meta`]. Editing happens through the admin settings API;
//! resolver-affecting keys additionally push a runtime override into
//! `plugin_resolver` so changes take effect without a restart.

use std::collections::HashMap;

use crate::store::exec::DbPool;

pub use crate::store::platform_settings::{
    KEY_GRANTS_REQUIRE_APPROVAL, KEY_HEARTBEAT_TIMEOUT_SECONDS, KEY_JOB_LOG_RETENTION_DAYS,
    KEY_MARKETPLACE_URL, KEY_PLUGIN_INDEX_LOCAL_DIR, KEY_PLUGIN_INDEX_PUBLIC_KEY,
    KEY_PLUGIN_REQUIRE_SIGNED_INDEX, KEY_PLUGIN_REVIEWED_MANIFEST, KEY_PLUGIN_REVIEW_REQUIRED,
    KEY_PLUGIN_SYNC_TIMEOUT, KEY_RUNNER_REGISTER_TOKEN_TTL_HOURS, KEY_SANDBOX_CONFIG_POLL_SECONDS,
    KEY_SANDBOX_CONFIG_REQUIRE_APPROVAL, KEY_SANDBOX_CONFIG_RETENTION_DAYS,
    KEY_SANDBOX_CONFIG_STALE_SECONDS, KEY_SCHEDULER_STARVATION_SECONDS, KEY_SESSION_IDLE_MINUTES,
    KEY_SESSION_TTL_HOURS, KEY_STANDALONE_AUTO_APPROVE,
};

pub const DEFAULT_SANDBOX_CONFIG_RETENTION_DAYS: u64 = 30;
pub const DEFAULT_SANDBOX_CONFIG_POLL_SECONDS: u64 = 30;
pub const DEFAULT_SANDBOX_CONFIG_STALE_SECONDS: u64 = 300;
/// 10 minutes: long enough that bursty small-job streams still backfill,
/// short enough that a genuinely starved large job gets the next capacity.
pub const DEFAULT_SCHEDULER_STARVATION_SECONDS: u64 = 600;
pub const DEFAULT_JOB_LOG_RETENTION_DAYS: u64 = 30;

/// Default source-sync timeout (seconds) — the single source of truth: the
/// manager.toml serde default, the settings API default, and the HTTP client
/// construction all read this constant (DB override via the settings UI).
pub const DEFAULT_STEP_SYNC_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Url,
    Bool,
    Path,
    Number,
    /// Comma-separated runner names (standalone auto-approve). Empty = none.
    NameList,
    /// Base64 Ed25519 public key (empty = no trust anchor configured).
    PublicKey,
}

pub fn setting_kind(key: &str) -> Option<SettingKind> {
    match key {
        KEY_MARKETPLACE_URL => Some(SettingKind::Url),
        KEY_PLUGIN_REVIEW_REQUIRED => Some(SettingKind::Bool),
        KEY_PLUGIN_INDEX_LOCAL_DIR => Some(SettingKind::Path),
        KEY_PLUGIN_REVIEWED_MANIFEST => Some(SettingKind::Path),
        KEY_PLUGIN_SYNC_TIMEOUT => Some(SettingKind::Number),
        KEY_PLUGIN_REQUIRE_SIGNED_INDEX => Some(SettingKind::Bool),
        KEY_PLUGIN_INDEX_PUBLIC_KEY => Some(SettingKind::PublicKey),
        KEY_SANDBOX_CONFIG_REQUIRE_APPROVAL => Some(SettingKind::Bool),
        KEY_SANDBOX_CONFIG_RETENTION_DAYS => Some(SettingKind::Number),
        KEY_SANDBOX_CONFIG_POLL_SECONDS => Some(SettingKind::Number),
        KEY_SANDBOX_CONFIG_STALE_SECONDS => Some(SettingKind::Number),
        KEY_SCHEDULER_STARVATION_SECONDS => Some(SettingKind::Number),
        KEY_JOB_LOG_RETENTION_DAYS => Some(SettingKind::Number),
        KEY_GRANTS_REQUIRE_APPROVAL => Some(SettingKind::Bool),
        KEY_SESSION_TTL_HOURS => Some(SettingKind::Number),
        KEY_SESSION_IDLE_MINUTES => Some(SettingKind::Number),
        KEY_RUNNER_REGISTER_TOKEN_TTL_HOURS => Some(SettingKind::Number),
        KEY_HEARTBEAT_TIMEOUT_SECONDS => Some(SettingKind::Number),
        KEY_STANDALONE_AUTO_APPROVE => Some(SettingKind::NameList),
        _ => None,
    }
}

/// Validate a candidate value. Empty string = "reset to default" for
/// [`SettingKind::Url`] (the built-in marketplace applies); paths and booleans
/// must be non-empty/valid.
pub fn validate_value(key: &str, value: &str) -> Result<(), String> {
    match setting_kind(key).ok_or_else(|| format!("unknown setting '{key}'"))? {
        SettingKind::Url => {
            if value.is_empty() {
                return Ok(());
            }
            let parsed = url::Url::parse(value)
                .map_err(|_| "marketplace_url must be an absolute http(s) URL".to_string())?;
            if parsed.scheme() != "http" && parsed.scheme() != "https" {
                return Err("marketplace_url must be an http(s) URL".into());
            }
            Ok(())
        }
        SettingKind::Bool => value
            .parse::<bool>()
            .map(|_| ())
            .map_err(|_| "plugin_review_required must be 'true' or 'false'".into()),
        SettingKind::Path => {
            // plugin_reviewed_manifest may be empty (= review gate disabled);
            // other paths must exist as a meaningful setting.
            if key == KEY_PLUGIN_REVIEWED_MANIFEST || !value.trim().is_empty() {
                Ok(())
            } else {
                Err("path must not be empty".into())
            }
        }
        SettingKind::PublicKey => {
            if value.trim().is_empty() {
                return Ok(()); // no trust anchor configured
            }
            use base64::Engine as _;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(value.trim())
                .map_err(|_| {
                    "plugin_index_public_key must be base64 (the `public_key` field from                      `buz-plugin keygen`)"
                        .to_string()
                })?;
            if decoded.len() != 32 {
                return Err(format!(
                    "plugin_index_public_key must decode to 32 bytes (got {})",
                    decoded.len()
                ));
            }
            Ok(())
        }
        SettingKind::Number => {
            // Per-key ranges: each Number setting carries its own domain.
            let parsed: u64 = value
                .trim()
                .parse()
                .map_err(|_| format!("{key} must be a whole number"))?;
            match key {
                KEY_PLUGIN_SYNC_TIMEOUT => {
                    // 0 disables the timeout entirely (reqwest semantics) — legal in
                    // a config file for special cases, but flagged loudly in the UI
                    // because a hung source then blocks pipeline saves indefinitely.
                    if parsed == 0 || (5..=300).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "plugin_sync_timeout must be 0 (disable) or between 5 and 300 seconds"
                                .into(),
                        )
                    }
                }
                KEY_SANDBOX_CONFIG_RETENTION_DAYS => {
                    if (1..=3650).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "sandbox_config_history_retention_days must be between 1 and 3650"
                                .into(),
                        )
                    }
                }
                KEY_SANDBOX_CONFIG_POLL_SECONDS => {
                    if (5..=600).contains(&parsed) {
                        Ok(())
                    } else {
                        Err("sandbox_config_poll_seconds must be between 5 and 600".into())
                    }
                }
                KEY_SANDBOX_CONFIG_STALE_SECONDS => {
                    if (60..=86400).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "sandbox_config_dispatch_stale_after_seconds must be between 60 and 86400"
                                .into(),
                        )
                    }
                }
                KEY_JOB_LOG_RETENTION_DAYS => {
                    // 0 = keep forever (retention disabled); otherwise 1..=10 years.
                    if parsed == 0 || (1..=3650).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "job_log_retention_days must be 0 (keep forever) or between 1 and 3650"
                                .into(),
                        )
                    }
                }
                KEY_SCHEDULER_STARVATION_SECONDS => {
                    if parsed == 0 || (60..=86400).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "scheduler_starvation_seconds must be 0 (disabled) or between 60 and 86400"
                                .into(),
                        )
                    }
                }
                KEY_RUNNER_REGISTER_TOKEN_TTL_HOURS => {
                    // Deliberately tolerant: the Runner refreshes its credential
                    // on schedule either way, so a short TTL (tight security)
                    // and a very long one (set-and-forget fleets) are both
                    // legitimate operator choices.
                    if (1..=87600).contains(&parsed) {
                        Ok(())
                    } else {
                        Err(
                            "runner_register_token_ttl_hours must be between 1 and 87600 hours"
                                .into(),
                        )
                    }
                }
                KEY_HEARTBEAT_TIMEOUT_SECONDS => {
                    // The sweep does more than flip a status: it FAILS the
                    // orphaned running/pending jobs of a dead runner and frees
                    // its slot budget — auto-offline must never be disabled.
                    // 30s is the heartbeat cadence itself (below it is
                    // flapping noise); a day is the loosest sane bound.
                    if (30..=86400).contains(&parsed) {
                        Ok(())
                    } else {
                        Err("heartbeat_timeout_seconds must be between 30 and 86400 seconds".into())
                    }
                }
                KEY_SESSION_TTL_HOURS => {
                    if (1..=720).contains(&parsed) {
                        Ok(())
                    } else {
                        Err("session_ttl_hours must be between 1 and 720 hours".into())
                    }
                }
                KEY_SESSION_IDLE_MINUTES => {
                    // 0 = no client-side idle sign-out.
                    if parsed <= 1440 {
                        Ok(())
                    } else {
                        Err(
                            "session_idle_minutes must be 0 (disabled) or at most 1440 minutes"
                                .into(),
                        )
                    }
                }
                _ => Err(format!("unknown numeric setting '{key}'")),
            }
        }
        SettingKind::NameList => {
            // Empty = no auto-approve (valid). Names follow the same loose
            // rule as the register path: trimmed, non-empty, no inner
            // whitespace, bounded length — registration matches by equality.
            let names: Vec<&str> = value.split(',').map(str::trim).collect();
            if names.len() > 50 {
                return Err("standalone_auto_approve: at most 50 names".into());
            }
            for name in &names {
                if name.is_empty() {
                    return Err("standalone_auto_approve: empty name (drop trailing commas)".into());
                }
                if name.len() > 100 {
                    return Err(format!(
                        "standalone_auto_approve: '{name}' exceeds 100 characters"
                    ));
                }
                if name.split_whitespace().count() != 1 {
                    return Err(format!(
                        "standalone_auto_approve: '{name}' must be a single name without spaces"
                    ));
                }
            }
            Ok(())
        }
    }
}

/// All DB overrides for the known keys. Unknown rows are ignored (forward
/// compatibility with older Managers).
pub async fn fetch_overrides(pool: &DbPool) -> HashMap<String, String> {
    crate::store::platform_settings::overrides(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

pub async fn upsert(pool: &DbPool, key: &str, value: &str, updated_by: &str) -> anyhow::Result<()> {
    validate_value(key, value).map_err(|e| anyhow::anyhow!("{e}"))?;
    crate::store::platform_settings::upsert(pool, key, value, updated_by)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

pub async fn delete(pool: &DbPool, key: &str) -> anyhow::Result<()> {
    crate::store::platform_settings::delete(pool, key)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Effective value for one key: DB override, else `default`.
pub async fn effective(pool: &DbPool, key: &str, default: &str) -> String {
    let overrides = fetch_overrides(pool).await;
    overrides
        .get(key)
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

/// Effective user-JWT lifetime in hours. Malformed or out-of-range overrides
/// fall back to the manager.toml default — writes are validated, this is the
/// defensive read for rows written by another build.
/// Effective runner session TTL (hours): the DB override when valid, else the
/// manager.toml default. Read per registration, so changes apply to the next
/// enrollment without a restart.
pub async fn runner_register_token_ttl_hours(pool: &DbPool, fallback_hours: i64) -> i64 {
    crate::store::platform_settings::get(pool, KEY_RUNNER_REGISTER_TOKEN_TTL_HOURS)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|hours| (1..=720).contains(hours))
        .unwrap_or(fallback_hours)
}

/// Effective offline threshold (seconds). The runner monitor reads this every
/// sweep, so changes apply on the next 15s tick.
pub async fn heartbeat_timeout_seconds(pool: &DbPool, fallback_secs: i64) -> i64 {
    crate::store::platform_settings::get(pool, KEY_HEARTBEAT_TIMEOUT_SECONDS)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|secs| (30..=86400).contains(secs))
        .unwrap_or(fallback_secs)
}

/// Effective standalone auto-approve list. Falls back to the manager.toml
/// names when no override exists (or when the override is unreadable).
pub async fn standalone_auto_approve(pool: &DbPool, fallback: &[String]) -> Vec<String> {
    crate::store::platform_settings::get(pool, KEY_STANDALONE_AUTO_APPROVE)
        .await
        .ok()
        .flatten()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(|| fallback.to_vec())
}

pub async fn session_ttl_hours(pool: &DbPool, fallback_hours: i64) -> i64 {
    crate::store::platform_settings::get(pool, KEY_SESSION_TTL_HOURS)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|hours| (1..=720).contains(hours))
        .unwrap_or(fallback_hours)
}

/// Effective client-side idle timeout in minutes (0 = disabled). Applies to
/// the SPA only; it does not shorten the JWT's lifetime.
pub async fn session_idle_minutes(pool: &DbPool) -> i64 {
    crate::store::platform_settings::get(pool, KEY_SESSION_IDLE_MINUTES)
        .await
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|minutes| (0..=1440).contains(minutes))
        .unwrap_or(0)
}
