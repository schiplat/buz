//! `GET /api/v1/search` — the topbar / ⌘K search endpoint.
//!
//! The search is a shortcut, never a disclosure channel: per-type queries
//! reuse the same authorization as their list endpoints (team scope via
//! `team_in_clause`, platform-admin gates for runners/hosts/audit), types the
//! caller cannot access are absent from the response (and from the `searched`
//! list the UI renders its scope chips from), and only names/IDs are searched
//! — never job log contents or secret values.

use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use shared::error::AppError;
use shared::protocol::response::ApiResponse;

use crate::middleware::AuthUser;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct SearchQuery {
    q: Option<String>,
    /// Comma-separated subset of types (default: everything allowed).
    types: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/search",
    tag = "search",
    summary = "Global search across pipelines, jobs, environments (admin: runners, hosts, audit)",
    responses(
        (status = 200, description = "Ok"),
        (status = 422, description = "q shorter than 2 characters")
    )
)]
pub async fn search(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let term = q.q.as_deref().unwrap_or("").trim().to_string();
    if term.chars().count() < crate::store::search::MIN_QUERY_LEN {
        return Err(AppError::ValidationFailed(
            "q must be at least 2 characters".into(),
        ));
    }
    let types: Vec<String> = q
        .types
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let types = (!types.is_empty()).then_some(&types[..]);

    let is_platform_admin = auth.is_platform_admin;
    let team_scope = crate::rbac::team_in_clause(&auth, "p.team_id");

    let outcome =
        crate::store::search::search(&state.db(), &term, types, &team_scope, is_platform_admin)
            .await?;

    Ok(Json(ApiResponse::success(serde_json::json!({
        // The types actually searched — the UI renders its scope chips from
        // this list, so the user always sees what their search covers.
        "searched": outcome.searched,
        "results": outcome.results,
    }))))
}
