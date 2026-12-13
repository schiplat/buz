//! Platform-admin audit log listing and CSV export.

use axum::{
    extract::{Query, State},
    http::header::{self, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use shared::error::AppError;
use shared::protocol::response::ApiResponse;

use crate::audit::{self, Action, AuditEvent};
use crate::middleware::PlatformAdmin;
use crate::state::AppState;
use crate::store::audit_logs::{export_rows, search, AuditLogFilter};

#[derive(Debug, serde::Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub resource_type: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

fn default_page() -> u32 {
    1
}
fn default_page_size() -> u32 {
    20
}

/// GET /audit-logs
///
/// Access tiers:
/// - Super admin: sees every audit record.
/// - Regular platform admin: only records where they are the actor
///   (`actor_user_id = own id`). Non-admins are rejected by the extractor.
#[utoipa::path(
    get,
    path = "/api/v1/audit-logs",
    tag = "audit",
    summary = "Query the audit trail",
    responses(
        (status = 200, description = "Ok")
    )
)]
pub async fn list(
    auth: PlatformAdmin,
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);

    let filter = AuditLogFilter {
        // Tiered visibility — regular admins only see their own actions.
        restrict_actor_user_id: if auth.is_super_admin {
            None
        } else {
            Some(auth.id.clone())
        },
        action: q.action,
        actor: q.actor,
        resource_type: q.resource_type,
        q: q.q,
        from: q.from,
        to: q.to,
        limit: page_size,
        offset: (page - 1) * page_size,
    };

    let (items, total) = search(&state.pool, &filter).await?;

    Ok(Json(ApiResponse::success(serde_json::json!({
        "items": items,
        "total": total,
        "page": page,
        "page_size": page_size,
    }))))
}

/// Hard ceiling on one export. Roughly 20× a page, small enough that one
/// request cannot pull the whole trail, large enough for a quarter's
/// incident review in a couple of files.
const EXPORT_MAX_ROWS: u32 = 2000;

/// Escape one CSV field. Audit values are attacker-influenced (a resource
/// name is user input), so a leading `=`, `+`, `-` or `@` — Excel/LibreOffice
/// formula injection — is prefixed with an apostrophe, and quotes/commas/
/// newlines are quoted per RFC 4180.
fn csv_field(raw: &str) -> String {
    let needs_formula_guard = raw
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let mut value = String::with_capacity(raw.len() + 2);
    if needs_formula_guard {
        value.push('\'');
    }
    value.push_str(raw);

    if value.contains(['"', ',', '\n', '\r']) {
        let escaped = value.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        value
    }
}

fn json_or_empty(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// GET /audit-logs/export?format=csv
///
/// Same filters as the list endpoint, capped at [`EXPORT_MAX_ROWS`] newest
/// rows. Platform-admin only, with the same visibility tier as the list (a
/// regular admin exports only their own actions). The export itself is
/// audited: pulling the trail in bulk is an event on the trail.
#[utoipa::path(
    get,
    path = "/api/v1/audit-logs/export",
    tag = "audit",
    summary = "Export the audit trail as CSV",
    responses(
        (status = 200, description = "Ok")
    )
)]
pub async fn export(
    auth: PlatformAdmin,
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let filter = AuditLogFilter {
        restrict_actor_user_id: if auth.is_super_admin {
            None
        } else {
            Some(auth.id.clone())
        },
        action: q.action,
        actor: q.actor,
        resource_type: q.resource_type,
        q: q.q,
        from: q.from,
        to: q.to,
        limit: EXPORT_MAX_ROWS,
        offset: 0,
    };
    let filters_for_audit = serde_json::json!({
        "action": filter.action,
        "actor": filter.actor,
        "resource_type": filter.resource_type,
        "q": filter.q,
        "from": filter.from,
        "to": filter.to,
    });

    let rows = export_rows(&state.pool, &filter, EXPORT_MAX_ROWS).await?;

    let mut csv = String::from(
        "created_at,actor_username,action,resource_type,resource_name,resource_id,team_id,ip,before,after,meta\n",
    );
    for row in &rows {
        let get = |k: &str| row.get(k).map(json_or_empty).unwrap_or_default();
        let mut line = String::new();
        for (i, field) in [
            get("created_at"),
            get("actor_username"),
            get("action"),
            get("resource_type"),
            get("resource_name"),
            get("resource_id"),
            get("team_id"),
            get("ip"),
            get("before"),
            get("after"),
            get("meta"),
        ]
        .iter()
        .enumerate()
        {
            if i > 0 {
                line.push(',');
            }
            line.push_str(&csv_field(field));
        }
        line.push('\n');
        csv.push_str(&line);
    }

    let exported = rows.len();
    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::AuditExport).meta(Some(serde_json::json!({
            "rows": exported,
            "capped": exported >= EXPORT_MAX_ROWS as usize,
            "filters": filters_for_audit,
        }))),
    )
    .await;

    let filename = format!(
        "audit-logs-{}.csv",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let mut response = csv.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    // `attachment` so a browser saves the file instead of rendering it.
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
