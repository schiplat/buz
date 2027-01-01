use axum::{
    extract::{Path, State},
    Json,
};
use shared::error::AppError;
use shared::protocol::response::ApiResponse;
use shared::protocol::{CreateSecretRequest, UpdateSecretRequest};
use shared::rbac::Perm;
use shared::secret_kind::{normalize_secret_kind, validate_secret_name};
use uuid::Uuid;

use crate::audit::{self, secret_snapshot, Action, AuditEvent};
use crate::crypto::{self, CryptoError, KeyRing};
use crate::middleware::AuthUser;
use crate::rbac::{resolve_required_team_id, secret_team_id, team_in_clause};
use crate::state::AppState;

/// Display fields for one stored value: partial redaction when it opens;
/// otherwise a mask plus the reason. `reencrypt_required` covers every
/// unreadable value (operators re-save it); `legacy_format` narrows it to
/// pre-envelope data the one-off migration script converts.
struct ValueFields {
    value: String,
    reencrypt_required: bool,
    legacy_format: bool,
}

async fn value_fields_for_api(keys: &KeyRing, stored: &str) -> ValueFields {
    match keys.open(stored).await {
        Ok(plain) => ValueFields {
            value: crypto::mask_for_display(&plain),
            reencrypt_required: false,
            legacy_format: false,
        },
        Err(CryptoError::LegacyFormat) => ValueFields {
            value: "****".into(),
            reencrypt_required: true,
            legacy_format: true,
        },
        Err(_) => ValueFields {
            value: "****".into(),
            reencrypt_required: true,
            legacy_format: false,
        },
    }
}

fn share_with_team_from_row(v: i64) -> bool {
    v != 0
}

/// env_name no longer exists: the secret `name` IS the injected env key and
/// the `${secrets.NAME}` template reference, so it must be UPPER_SNAKE_CASE.
/// `name` is unique per owner team (create-time check below).
#[utoipa::path(
    get,
    path = "/api/v1/secrets",
    tag = "secrets",
    summary = "List secrets (names and metadata, never values)",
    responses(
        (status = 200, description = "Ok")
    )
)]
pub async fn list(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<Vec<serde_json::Value>>>, AppError> {
    let team_filter = team_in_clause(&auth, "team_id");
    let rows = crate::store::secrets::list(
        &state.db(),
        team_filter.as_ref().map(|(_, ids)| ids.as_slice()),
    )
    .await?;
    // Batch-load GitHub bind summaries so list rows can render bound repos.
    let secret_ids: Vec<String> = rows.iter().map(|s| s.id.clone()).collect();
    let binds_map = super::github_sync::secret_binds_map(&state, &secret_ids).await?;

    let mut secrets: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
    for s in rows {
        let fields = value_fields_for_api(&state.crypto, &s.value).await;
        let ValueFields {
            value,
            reencrypt_required,
            legacy_format,
        } = fields;
        let github_binds = binds_map.get(&s.id).cloned().unwrap_or_default();
        secrets.push(serde_json::json!({
                "id": s.id,
                "name": s.name,
                "value": value,
                "reencrypt_required": reencrypt_required,
                "legacy_format": legacy_format,
                "owner_group": s.owner_group,
                "team_id": s.team_id,
                "share_with_team": share_with_team_from_row(s.share_with_team),
                "kind": normalize_secret_kind(Some(&s.kind)),
                "updated_at": s.updated_at,
                "github_binds": github_binds,
        }));
    }

    Ok(Json(ApiResponse::success(secrets)))
}

pub async fn create(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CreateSecretRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::ValidationFailed("name is required".into()));
    }
    validate_secret_name(&name).map_err(AppError::ValidationFailed)?;
    if req.value.is_empty() {
        return Err(AppError::ValidationFailed("value is required".into()));
    }

    let (team_id, slug) = resolve_required_team_id(
        &state.db(),
        req.team_id.as_deref(),
        req.owner_group.as_deref(),
    )
    .await?;
    auth.check_team(&team_id, Perm::SecretManage)?;

    if crate::store::secrets::find_id_by_name(&state.db(), &team_id, &name)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(format!(
            "secret '{name}' already exists in this team"
        )));
    }

    let kind = normalize_secret_kind(req.kind.as_deref());

    let id = Uuid::new_v4().to_string();

    let encrypted = state
        .crypto
        .seal(&req.value)
        .await
        .map_err(|e| AppError::Internal(format!("secret encryption failed: {e}")))?;

    let share_with_team = req.share_with_team.unwrap_or(false);
    let share_with_team_i: i64 = if share_with_team { 1 } else { 0 };

    crate::store::secrets::insert(
        &state.db(),
        &id,
        &name,
        &encrypted,
        &team_id,
        share_with_team_i,
        kind,
    )
    .await?;

    tracing::info!(
        "Secret created: {name} ({id}) team={slug} kind={kind} share_with_team={share_with_team}"
    );

    let after = secret_snapshot(&id, &name, &slug, &team_id, share_with_team, kind);
    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::SecretCreate)
            .resource("secret", &id, &name)
            .team(Some(team_id.clone()))
            .after(Some(after)),
    )
    .await;

    Ok(Json(ApiResponse::success(serde_json::json!({
        "id": id,
        "name": name,
        "owner_group": slug,
        "team_id": team_id,
        "share_with_team": share_with_team,
        "kind": kind,
    }))))
}

pub async fn get_one(
    auth: AuthUser,
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let team_id = secret_team_id(&state.db(), &id).await?;
    auth.check_team(&team_id, Perm::TeamView)?;

    let s = crate::store::secrets::find_by_id(&state.db(), &id)
        .await?
        .ok_or_else(|| AppError::NotFound("secret not found".into()))?;

    let ValueFields {
        value,
        reencrypt_required,
        legacy_format,
    } = value_fields_for_api(&state.crypto, &s.value).await;

    Ok(Json(ApiResponse::success(serde_json::json!({
        "id": s.id,
        "name": s.name,
        "value": value,
        "reencrypt_required": reencrypt_required,
        "legacy_format": legacy_format,
        "owner_group": s.owner_group,
        "team_id": s.team_id,
        "share_with_team": share_with_team_from_row(s.share_with_team),
        "kind": normalize_secret_kind(Some(&s.kind)),
        "updated_at": s.updated_at,
    }))))
}

pub async fn update(
    auth: AuthUser,
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(req): Json<UpdateSecretRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let team_id = secret_team_id(&state.db(), &id).await?;
    auth.check_team(&team_id, Perm::SecretManage)?;

    let (new_team_id, slug) = if req.team_id.is_some() || req.owner_group.is_some() {
        let resolved = resolve_required_team_id(
            &state.db(),
            req.team_id.as_deref(),
            req.owner_group.as_deref(),
        )
        .await?;
        auth.check_team(&resolved.0, Perm::SecretManage)?;
        resolved
    } else {
        let slug = crate::store::secrets::owner_group_of(&state.db(), &id).await?;
        (team_id, slug)
    };

    let facts = crate::store::secrets::update_facts(&state.db(), &id).await?;
    let before_name = facts.name;
    let before_slug = facts.owner_group;
    let before_team = facts.team_id.clone();

    // A team move would leave existing `pipeline_secrets` rows pointing at a
    // secret the runtime deliberately ignores across teams (same-team join) —
    // the pipeline would silently lose the secret at claim time. Refuse and
    // name the pipelines so the caller can unbind first.
    if new_team_id != before_team {
        let bound = crate::store::secrets::bound_pipeline_names(&state.db(), &id).await?;
        if !bound.is_empty() {
            let preview = bound.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            let suffix = if bound.len() > 5 {
                format!(" (+{} more)", bound.len() - 5)
            } else {
                String::new()
            };
            return Err(AppError::Conflict(format!(
                "secret is bound to {} pipeline(s) [{}{}]; unbind it from those pipelines before moving it to another team",
                bound.len(),
                preview,
                suffix
            )));
        }
    }

    let current_shared = facts.share_with_team;
    let current_kind = facts.kind;
    let current_value = facts.value;
    let before = secret_snapshot(
        &id,
        &before_name,
        &before_slug,
        &before_team,
        current_shared != 0,
        normalize_secret_kind(Some(&current_kind)),
    );

    let share_with_team_i = req
        .share_with_team
        .map(|v| if v { 1 } else { 0 })
        .unwrap_or(current_shared);
    let kind = req
        .kind
        .as_deref()
        .map(|k| normalize_secret_kind(Some(k)).to_string())
        .unwrap_or_else(|| normalize_secret_kind(Some(&current_kind)).to_string());

    if req.value.is_empty() {
        crate::store::secrets::update_metadata(
            &state.db(),
            &id,
            &new_team_id,
            share_with_team_i,
            &kind,
        )
        .await?;
    } else {
        let encrypted = state
            .crypto
            .seal(&req.value)
            .await
            .map_err(|e| AppError::Internal(format!("secret encryption failed: {e}")))?;
        crate::store::secrets::update_value_and_metadata(
            &state.db(),
            &id,
            &encrypted,
            &new_team_id,
            share_with_team_i,
            &kind,
        )
        .await?;
    }

    // Dirty-mark inherit GitHub binds when the platform default value actually changed.
    // Custom-override binds are intentionally left alone (their effective push value
    // does not depend on the platform default).
    let mut github_binds_stale: u64 = 0;
    if !req.value.is_empty() {
        let value_changed = match state.crypto.open(&current_value).await {
            Ok(plain) => plain != req.value,
            Err(_) => true, // corrupt / legacy plaintext — treat as a real change
        };
        if value_changed {
            github_binds_stale =
                crate::store::github_binds::mark_secret_binds_stale_on_default_change(
                    &state.db(),
                    &id,
                )
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(
                        secret_id = %id,
                        error = %e,
                        "github-sync: failed to mark secret binds stale"
                    );
                    0
                });
        }
    }

    let after = secret_snapshot(
        &id,
        &before_name,
        &slug,
        &new_team_id,
        share_with_team_i != 0,
        &kind,
    );
    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::SecretUpdate)
            .resource("secret", &id, &before_name)
            .team(Some(new_team_id.clone()))
            .before(Some(before))
            .after(Some(after)),
    )
    .await;

    Ok(Json(ApiResponse::success(serde_json::json!({
        "id": id,
        "updated": true,
        "team_id": new_team_id,
        "share_with_team": share_with_team_i != 0,
        "kind": kind,
        "github_binds_stale": github_binds_stale,
    }))))
}

pub async fn delete(
    auth: AuthUser,
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    let team_id = secret_team_id(&state.db(), &id).await?;
    auth.check_team(&team_id, Perm::SecretManage)?;

    let facts = crate::store::secrets::delete_facts(&state.db(), &id).await?;
    let name = facts.name;
    let slug = facts.owner_group;
    let tid = facts.team_id;
    let shared = facts.share_with_team;
    let kind = facts.kind;
    let before = secret_snapshot(
        &id,
        &name,
        &slug,
        &tid,
        shared != 0,
        normalize_secret_kind(Some(&kind)),
    );

    crate::store::secrets::delete(&state.db(), &id).await?;

    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::SecretDelete)
            .resource("secret", &id, &name)
            .team(Some(tid))
            .before(Some(before)),
    )
    .await;

    tracing::info!("Secret deleted: {name} ({id})");
    Ok(Json(ApiResponse::success(())))
}
