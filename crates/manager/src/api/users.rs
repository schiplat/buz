use axum::{
    extract::{Path, State},
    Json,
};
use shared::error::AppError;
use shared::protocol::response::ApiResponse;
use shared::protocol::{CreateUserRequest, UpdateUserRequest};
use uuid::Uuid;

use crate::audit::{self, Action, AuditEvent};
use crate::middleware::PlatformAdmin;
use crate::password::{hash_password, validate_password_complexity};
use crate::state::AppState;
use crate::store::users::is_effective_super;

/// Why a platform admin who is not a super admin is turned away from a super
/// admin's account. The super tier sees every audit record and every API
/// token; if any platform admin could reset its password, disable it, or
/// delete it, the tier would protect nothing.
pub const SUPER_ACCOUNT_REFUSAL: &str = "only a super admin can manage a super admin account";

pub async fn list(
    _auth: PlatformAdmin,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<Vec<serde_json::Value>>>, AppError> {
    let rows = crate::store::users::list_all(&state.db()).await?;

    // Bindings grouped by account, fetched in one statement. `auth_source`
    // alone cannot say whether an account is linked to SSO: it only flips to
    // `oidc` when the local password is closed, so an account bound through
    // the approval queue *with* its password kept still reads `local`.
    let mut linked: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    for (user_id, identity) in crate::store::external_identities::list_all(&state.db()).await? {
        linked.entry(user_id).or_default().push(serde_json::json!({
            "id": identity.id,
            "provider": identity.provider,
            "email": identity.email,
            "display_name": identity.display_name,
            "last_login_at": identity.last_login_at,
        }));
    }

    let users = rows
        .into_iter()
        .map(|u| {
            serde_json::json!({
                "id": u.id,
                "username": u.username,
                "display_name": u.display_name,
                "is_platform_admin": u.is_platform_admin,
                // Effective: the flag counts only on a platform admin.
                "is_super_admin": is_effective_super(u.is_super_admin, u.is_platform_admin),
                "is_active": u.is_active,
                "created_at": u.created_at,
                "updated_at": u.updated_at,
                "is_ops": u.is_ops,
                "auth_source": u.auth_source,
                "identities": linked.remove(&u.id).unwrap_or_default(),
            })
        })
        .collect();

    Ok(Json(ApiResponse::success(users)))
}

pub async fn create(
    auth: PlatformAdmin,
    State(state): State<AppState>,
    Json(req): Json<CreateUserRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let username = req.username.trim();
    if username.is_empty() || req.password.is_empty() {
        return Err(AppError::ValidationFailed(
            "username and password are required".into(),
        ));
    }
    // The same policy as setup and self-service change: an administrator
    // handing out a password does not get to hand out a weak one.
    validate_password_complexity(&req.password).map_err(AppError::ValidationFailed)?;

    let is_admin = req.is_platform_admin.unwrap_or(false);
    let is_super = req.is_super_admin.unwrap_or(false);
    // The super tier is granted by a super admin, and only on top of platform
    // admin. Refused outright rather than quietly downgraded: a caller who
    // asked for a super admin must not believe they got one.
    if is_super && !auth.is_super_admin {
        return Err(AppError::Forbidden(
            "only super admins can create a super admin".into(),
        ));
    }
    if is_super && !is_admin {
        return Err(AppError::ValidationFailed(
            "a super admin must also be a platform admin".into(),
        ));
    }
    let is_ops = req.is_ops.unwrap_or(false);

    let id = Uuid::new_v4().to_string();
    let hash = hash_password(&req.password).map_err(AppError::Internal)?;
    let display = req.display_name.unwrap_or_else(|| username.to_string());

    crate::store::users::insert(
        &state.db(),
        &id,
        username,
        &hash,
        &display,
        is_admin,
        is_super,
        is_ops,
    )
    .await?;

    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::UserCreate)
            .resource("user", &id, username)
            .after(Some(serde_json::json!({
                "id": id,
                "username": username,
                "display_name": display,
                "is_platform_admin": is_admin,
                "is_super_admin": is_super,
                "is_ops": is_ops,
                "is_active": true,
            }))),
    )
    .await;

    Ok(Json(ApiResponse::success(serde_json::json!({
        "id": id,
        "username": username,
        "is_platform_admin": is_admin,
        "is_super_admin": is_super,
        "is_ops": is_ops,
    }))))
}

pub async fn update(
    auth: PlatformAdmin,
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(req): Json<UpdateUserRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let facts = crate::store::users::update_facts(&state.db(), &id)
        .await?
        .ok_or_else(|| AppError::NotFound("user not found".into()))?;
    let username = facts.username.clone();
    let before = serde_json::json!({
        "id": facts.id,
        "username": facts.username,
        "display_name": facts.display_name,
        "is_platform_admin": facts.is_platform_admin,
        "is_super_admin": facts.is_super_admin,
        "is_active": facts.is_active,
    });

    // ── Phase 1: every check, before any write ─────────────────────────────
    // A request refused half-way must not leave half of itself applied (a
    // password reset that lands and then a "cannot deactivate yourself" that
    // refuses the rest).

    // A super admin account is managed by super admins only. Without this the
    // tier is decorative: any platform admin could reset a super admin's
    // password and sign in as them.
    let target_is_super = is_effective_super(facts.is_super_admin, facts.is_platform_admin);
    if target_is_super && !auth.is_super_admin {
        return Err(AppError::Forbidden(SUPER_ACCOUNT_REFUSAL.into()));
    }

    // The super tier is granted and revoked by super admins.
    if req.is_super_admin.is_some() && !auth.is_super_admin {
        return Err(AppError::Forbidden(
            "only super admins can change super admin status".into(),
        ));
    }

    // Flags as they will stand once this request is applied. The base for
    // "super" is the *effective* flag, so a stale stored flag on a non-admin
    // row never carries over into a promotion.
    let final_admin = req.is_platform_admin.unwrap_or(facts.is_platform_admin);
    let final_super = req.is_super_admin.unwrap_or(target_is_super);
    let flags_touched = req.is_platform_admin.is_some() || req.is_super_admin.is_some();
    if flags_touched && final_super && !final_admin {
        return Err(AppError::ValidationFailed(
            if req.is_super_admin == Some(true) {
                "a super admin must also be a platform admin"
            } else {
                "remove the super admin flag before removing platform admin"
            }
            .into(),
        ));
    }

    // Nobody locks themself — or the last holder of a tier — out.
    if req.is_platform_admin == Some(false) && id == auth.id {
        let admin_count = crate::store::users::count_active_platform_admins(&state.db()).await?;
        if admin_count <= 1 {
            return Err(AppError::ValidationFailed(
                "cannot remove the last platform admin".into(),
            ));
        }
    }
    if req.is_super_admin == Some(false) && id == auth.id {
        let super_count = crate::store::users::count_active_super_admins(&state.db()).await?;
        if super_count <= 1 {
            return Err(AppError::ValidationFailed(
                "cannot remove the last super admin".into(),
            ));
        }
    }
    if req.is_active == Some(false) && id == auth.id {
        return Err(AppError::ValidationFailed(
            "cannot deactivate yourself".into(),
        ));
    }

    let new_password_hash = match req.password.as_deref() {
        None => None,
        Some(pw) => {
            if pw.is_empty() {
                return Err(AppError::ValidationFailed(
                    "password cannot be empty".into(),
                ));
            }
            validate_password_complexity(pw).map_err(AppError::ValidationFailed)?;
            // An SSO-only account has no password to reset: its sign-in is the
            // provider's, and a hash written here could never be used — it
            // would only make the account look as if it had one.
            if !crate::store::auth::password_login_allowed(
                &facts.auth_source,
                facts.password_login_disabled,
            ) {
                return Err(AppError::ValidationFailed(
                    "this account signs in through SSO and has no local password to reset".into(),
                ));
            }
            Some(hash_password(pw).map_err(AppError::Internal)?)
        }
    };

    // ── Phase 2: apply ─────────────────────────────────────────────────────
    if let Some(hash) = new_password_hash {
        crate::store::users::update_password(&state.db(), &id, &hash).await?;
    }

    if let Some(ref dn) = req.display_name {
        crate::store::users::update_display_name(&state.db(), &id, dn).await?;
    }

    if let Some(is_admin) = req.is_platform_admin {
        crate::store::users::update_is_platform_admin(&state.db(), &id, is_admin).await?;
    }

    // Written whenever the stored flag would differ from where the request
    // leaves it — which also clears a stale flag left on a non-admin row.
    if flags_touched && final_super != facts.is_super_admin {
        crate::store::users::update_is_super_admin(&state.db(), &id, final_super).await?;
    }

    // Platform-ops flag: any platform admin may grant/revoke it.
    if let Some(is_ops) = req.is_ops {
        crate::store::users::update_is_ops(&state.db(), &id, is_ops).await?;
    }

    if let Some(active) = req.is_active {
        crate::store::users::update_is_active(&state.db(), &id, active).await?;
    }

    let after_facts = crate::store::users::update_after(&state.db(), &id).await?;
    let after = serde_json::json!({
        "id": after_facts.id,
        "username": after_facts.username,
        "display_name": after_facts.display_name,
        "is_platform_admin": after_facts.is_platform_admin,
        "is_super_admin": after_facts.is_super_admin,
        "is_active": after_facts.is_active,
        "is_ops": after_facts.is_ops,
    });
    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::UserUpdate)
            .resource("user", &id, &username)
            .before(Some(before))
            .after(Some(after))
            .meta(
                if req
                    .password
                    .as_ref()
                    .map(|p| !p.is_empty())
                    .unwrap_or(false)
                {
                    Some(serde_json::json!({ "password_changed": true }))
                } else {
                    None
                },
            ),
    )
    .await;

    Ok(Json(ApiResponse::success(serde_json::json!({ "id": id }))))
}

pub async fn delete(
    auth: PlatformAdmin,
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<()>>, AppError> {
    if id == auth.id {
        return Err(AppError::ValidationFailed("cannot delete yourself".into()));
    }
    let f = crate::store::users::delete_facts(&state.db(), &id)
        .await?
        .ok_or_else(|| AppError::NotFound("user not found".into()))?;
    // Only a super admin may remove a super admin. The caller is a different,
    // active super admin by construction (nobody deletes themself, and an
    // inactive account cannot authenticate), so the last active super admin
    // is never the one deleted.
    if is_effective_super(f.is_super_admin, f.is_platform_admin) && !auth.is_super_admin {
        return Err(AppError::Forbidden(SUPER_ACCOUNT_REFUSAL.into()));
    }
    let username = f.username.clone();
    let before = Some(serde_json::json!({
        "id": id,
        "username": username,
        "display_name": f.display_name,
        "is_platform_admin": f.is_platform_admin,
        "is_super_admin": f.is_super_admin,
        "is_active": f.is_active,
    }));
    let deleted = crate::store::users::delete(&state.db(), &id).await?;
    if !deleted {
        return Err(AppError::NotFound("user not found".into()));
    }
    audit::record(
        &state.pool,
        AuditEvent::from_auth(&auth, Action::UserDelete)
            .resource("user", &id, &username)
            .before(before),
    )
    .await;
    Ok(Json(ApiResponse::success(())))
}
