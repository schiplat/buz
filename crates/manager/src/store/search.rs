//! Global search (topbar / ⌘K panel): name and ID lookups across the object
//! types the caller may already open.
//!
//! The search is a **shortcut, never a disclosure channel**: every per-type
//! query applies the same authorization as its list endpoint (team scope for
//! pipelines/jobs, platform-admin for runners/hosts/audit), types the caller
//! cannot access are simply absent from the response, and only names/IDs are
//! searched — never job log contents or secret values.
//!
//! Matching is case-insensitive on BOTH backends via the portable
//! `LOWER(col) LIKE LOWER(?)` spelling — SQLite's `LIKE` is case-insensitive
//! by default but Postgres's is case-sensitive, so a bare `LIKE` would make
//! the same query behave differently per deployment. (The older audit-log
//! `q` filter still has a bare `LIKE`; search did not want to inherit that.)

use crate::store::exec::{self, DbPool, SqlValue};
use serde_json::json;
use shared::error::AppError;

/// Per-type result cap (search is a jump list, not a report).
const LIMIT_PER_TYPE: i64 = 5;

pub const TYPE_PIPELINE: &str = "pipeline";
pub const TYPE_JOB: &str = "job";
pub const TYPE_ENVIRONMENT: &str = "environment";
pub const TYPE_RUNNER: &str = "runner";
pub const TYPE_HOST: &str = "host";
pub const TYPE_AUDIT: &str = "audit";

pub const ALL_TYPES: &[&str] = &[
    TYPE_PIPELINE,
    TYPE_JOB,
    TYPE_ENVIRONMENT,
    TYPE_RUNNER,
    TYPE_HOST,
    TYPE_AUDIT,
];

pub struct SearchOutcome {
    /// Types that were actually searched (permission-filtered, `types=`-filtered).
    pub searched: Vec<&'static str>,
    pub results: Vec<serde_json::Value>,
}

/// `q` shorter than this returns an empty outcome (the client debounces; the
/// server never fans out for one character).
pub const MIN_QUERY_LEN: usize = 2;

/// Which types this caller may search: platform admins get all six; everyone
/// else gets the team-scoped trio (pipelines, jobs, environments).
fn allowed_types(is_platform_admin: bool) -> Vec<&'static str> {
    if is_platform_admin {
        ALL_TYPES.to_vec()
    } else {
        vec![TYPE_PIPELINE, TYPE_JOB, TYPE_ENVIRONMENT]
    }
}

pub async fn search(
    pool: &DbPool,
    q: &str,
    types: Option<&[String]>,
    team_scope: &crate::store::jobs::TeamScope,
    is_platform_admin: bool,
) -> Result<SearchOutcome, AppError> {
    let pattern = format!("%{}%", q.trim());
    let requested: Vec<&'static str> = match types {
        Some(list) => ALL_TYPES
            .iter()
            .copied()
            .filter(|t| list.iter().any(|r| r == t))
            .collect(),
        None => ALL_TYPES.to_vec(),
    };
    let allowed = allowed_types(is_platform_admin);
    let searched: Vec<&'static str> = requested
        .iter()
        .copied()
        .filter(|t| allowed.contains(t))
        .collect();

    let mut results = Vec::new();
    for t in &searched {
        let hits = match *t {
            TYPE_PIPELINE => search_pipelines(pool, &pattern, team_scope).await?,
            TYPE_JOB => search_jobs(pool, &pattern, team_scope).await?,
            TYPE_ENVIRONMENT => search_environments(pool, &pattern).await?,
            TYPE_RUNNER => search_runners(pool, &pattern).await?,
            TYPE_HOST => search_hosts(pool, &pattern).await?,
            TYPE_AUDIT => search_audit(pool, &pattern).await?,
            _ => Vec::new(),
        };
        results.extend(hits);
    }
    Ok(SearchOutcome { searched, results })
}

async fn search_pipelines(
    pool: &DbPool,
    pattern: &str,
    team_scope: &crate::store::jobs::TeamScope,
) -> Result<Vec<serde_json::Value>, AppError> {
    let base = "SELECT p.id, p.name, p.team_id FROM pipelines p WHERE LOWER(p.name) LIKE LOWER(?)";
    let sql = match team_scope {
        None => format!("{base} ORDER BY name LIMIT {LIMIT_PER_TYPE}"),
        Some((clause, _)) => format!("{base} {clause} ORDER BY name LIMIT {LIMIT_PER_TYPE}"),
    };
    let mut binds: Vec<SqlValue> = vec![pattern.into()];
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    let rows = exec::fetch_all(pool, &sql, &binds).await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_PIPELINE,
                "id": r.text_of("id"),
                "label": r.text_of("name"),
                "sub": r.text_of("team_id"),
            })
        })
        .collect())
}

async fn search_jobs(
    pool: &DbPool,
    pattern: &str,
    team_scope: &crate::store::jobs::TeamScope,
) -> Result<Vec<serde_json::Value>, shared::error::AppError> {
    let base = "SELECT j.id, j.run_number, j.status, p.name AS pipeline_name, p.team_id
         FROM jobs j JOIN pipelines p ON j.pipeline_id = p.id WHERE LOWER(j.id) LIKE LOWER(?)";
    let sql = match team_scope {
        None => format!("{base} ORDER BY j.created_at DESC LIMIT {LIMIT_PER_TYPE}"),
        Some((clause, _)) => {
            format!("{base} {clause} ORDER BY j.created_at DESC LIMIT {LIMIT_PER_TYPE}")
        }
    };
    let mut binds: Vec<SqlValue> = vec![pattern.into()];
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    let rows = exec::fetch_all(pool, &sql, &binds).await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_JOB,
                "id": r.text_of("id"),
                "label": format!("Job #{}", r.i64_of("run_number")),
                "sub": format!("{} · {}", r.text_of("pipeline_name"), r.text_of("status")),
            })
        })
        .collect())
}

async fn search_environments(
    pool: &DbPool,
    pattern: &str,
) -> Result<Vec<serde_json::Value>, shared::error::AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, name, slug FROM environments WHERE LOWER(name) LIKE LOWER(?) OR LOWER(slug) LIKE LOWER(?) LIMIT 5",
        &[pattern.into(), pattern.into()],
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_ENVIRONMENT,
                "id": r.text_of("id"),
                "label": r.text_of("name"),
                "sub": r.text_of("slug"),
            })
        })
        .collect())
}

async fn search_runners(
    pool: &DbPool,
    pattern: &str,
) -> Result<Vec<serde_json::Value>, shared::error::AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, name, status FROM runners WHERE LOWER(name) LIKE LOWER(?) ORDER BY name LIMIT 5",
        &[pattern.into()],
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_RUNNER,
                "id": r.text_of("id"),
                "label": r.text_of("name"),
                "sub": r.text_of("status"),
            })
        })
        .collect())
}

async fn search_hosts(
    pool: &DbPool,
    pattern: &str,
) -> Result<Vec<serde_json::Value>, shared::error::AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, name FROM hosts WHERE LOWER(name) LIKE LOWER(?) ORDER BY name LIMIT 5",
        &[pattern.into()],
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_HOST,
                "id": r.text_of("id"),
                "label": r.text_of("name"),
                "sub": String::new(),
            })
        })
        .collect())
}

async fn search_audit(
    pool: &DbPool,
    pattern: &str,
) -> Result<Vec<serde_json::Value>, shared::error::AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, resource_name, actor_username, action FROM audit_logs \
         WHERE LOWER(resource_name) LIKE LOWER(?) OR LOWER(actor_username) LIKE LOWER(?) \
         ORDER BY created_at DESC LIMIT 5",
        &[pattern.into(), pattern.into()],
    )
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({
                "type": TYPE_AUDIT,
                "id": r.text_of("id"),
                "label": r.text_of("resource_name"),
                "sub": format!("{} · {}", r.text_of("action"), r.text_of("actor_username")),
            })
        })
        .collect())
}
