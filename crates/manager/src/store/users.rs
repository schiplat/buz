//! User administration (platform-admin plane): listing, creation, the
//! per-field update path with its last-admin guards, and deletion.
//!
//! On the dual-backend dispatcher (`store::exec`): statements travel as plain
//! SQLite-dialect strings with backend-neutral binds, rows decode by column
//! name. Strict one-row reads keep `fetch_one` semantics via
//! `ok_or(sqlx::Error::RowNotFound)`.

use crate::store::exec::{self, DbPool, SqlValue};

use shared::error::AppError;

/// One user row, list-page shape.
#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_platform_admin: bool,
    pub is_super_admin: bool,
    pub is_active: bool,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub is_ops: bool,
    /// Authentication origin: `local` (password) or `oidc` (SSO only).
    pub auth_source: String,
}

/// All users, username-ordered.
pub async fn list_all(pool: &DbPool) -> Result<Vec<UserRow>, AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, username, display_name, is_platform_admin, is_super_admin, is_active, created_at, updated_at, is_ops, auth_source
         FROM users ORDER BY username ASC",
        &[],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| UserRow {
            id: r.text_of("id"),
            username: r.text_of("username"),
            display_name: r.text_of("display_name"),
            is_platform_admin: r.i64_of("is_platform_admin") != 0,
            is_super_admin: r.i64_of("is_super_admin") != 0,
            is_active: r.i64_of("is_active") != 0,
            created_at: r.opt_text_of("created_at"),
            updated_at: r.opt_text_of("updated_at"),
            is_ops: r.i64_of("is_ops") != 0,
            auth_source: r.text_of("auth_source"),
        })
        .collect())
}

/// Insert one active user. A duplicate username (UNIQUE constraint)
/// surfaces as `Conflict` — the create path's contract.
#[allow(clippy::too_many_arguments)]
pub async fn insert(
    pool: &DbPool,
    id: &str,
    username: &str,
    password_hash: &str,
    display_name: &str,
    is_platform_admin: bool,
    is_super_admin: bool,
    is_ops: bool,
) -> Result<(), AppError> {
    exec::execute(
        pool,
        "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, is_super_admin, is_ops, is_active, auth_source)
         VALUES (?, ?, ?, ?, ?, ?, ?, 1, 'local')",
        &[
            id.into(),
            username.into(),
            password_hash.into(),
            display_name.into(),
            SqlValue::Int(if is_platform_admin { 1 } else { 0 }),
            SqlValue::Int(if is_super_admin { 1 } else { 0 }),
            SqlValue::Int(if is_ops { 1 } else { 0 }),
        ],
    )
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            AppError::Conflict("username already exists".into())
        } else {
            AppError::DatabaseError(e.to_string())
        }
    })?;
    Ok(())
}

/// Insert a JIT-provisioned OIDC user: plain (no admin/ops flags), no local
/// password, sign-in only through the provider. `password_hash` stays empty —
/// local login and password change refuse this account by construction.
pub async fn insert_oidc(
    pool: &DbPool,
    id: &str,
    username: &str,
    display_name: &str,
) -> Result<(), AppError> {
    exec::execute(
        pool,
        "INSERT INTO users
            (id, username, password_hash, display_name, is_platform_admin, is_super_admin,
             is_ops, is_active, auth_source, password_login_disabled)
         VALUES (?, ?, '', ?, 0, 0, 0, 1, 'oidc', 1)",
        &[id.into(), username.into(), display_name.into()],
    )
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            AppError::Conflict("username already exists".into())
        } else {
            AppError::DatabaseError(e.to_string())
        }
    })?;
    Ok(())
}

/// [`insert_oidc`] inside the caller's transaction (identity approval).
pub async fn insert_oidc_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    id: &str,
    username: &str,
    display_name: &str,
) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO users
            (id, username, password_hash, display_name, is_platform_admin, is_super_admin,
             is_ops, is_active, auth_source, password_login_disabled)
         VALUES (?, ?, '', ?, 0, 0, 0, 1, 'oidc', 1)",
        &[id.into(), username.into(), display_name.into()],
    )
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            AppError::Conflict("username already exists".into())
        } else {
            AppError::DatabaseError(e.to_string())
        }
    })?;
    Ok(())
}

/// What the approval flow needs to know about an existing account.
pub struct BindingFacts {
    pub username: String,
    pub auth_source: String,
    pub is_active: bool,
    pub is_platform_admin: bool,
    /// Effective super admin (the flag counts only together with platform
    /// admin — see [`is_effective_super`]).
    pub is_super_admin: bool,
    /// Whether local password login is closed on this account (every SSO-only
    /// account). Unbinding decides from this whether a replacement password
    /// is needed.
    pub password_login_disabled: bool,
}

/// One account's facts for binding an external identity (`None` = no user).
pub async fn binding_facts_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    user_id: &str,
) -> Result<Option<BindingFacts>, AppError> {
    Ok(tx
        .fetch_optional(
            "SELECT username, auth_source, is_active, is_platform_admin, is_super_admin,
                    password_login_disabled
             FROM users WHERE id = ?",
            &[user_id.into()],
        )
        .await?
        .map(|row| {
            let is_platform_admin = row.i64_of("is_platform_admin") != 0;
            BindingFacts {
                username: row.text_of("username"),
                auth_source: row.text_of("auth_source"),
                is_active: row.i64_of("is_active") != 0,
                is_platform_admin,
                is_super_admin: is_effective_super(
                    row.i64_of("is_super_admin") != 0,
                    is_platform_admin,
                ),
                password_login_disabled: row.i64_of("password_login_disabled") != 0,
            }
        }))
}

/// The super-admin flag only means something on a platform admin: the super
/// tier widens what a platform admin can see and manage, it is not a role of
/// its own. A row carrying the flag without platform admin (the dashboard used
/// to allow ticking only "Super admin") is a plain member, and is treated as
/// one everywhere — sign-in, the account list, the guards — so the stored flag
/// alone can never confer anything.
pub fn is_effective_super(is_super_admin: bool, is_platform_admin: bool) -> bool {
    is_super_admin && is_platform_admin
}

/// Convert an existing account to SSO-only: the origin flips and the local
/// password gate closes (the password hash itself is kept for audit).
pub async fn convert_to_oidc_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    user_id: &str,
) -> Result<(), AppError> {
    tx.execute(
        "UPDATE users SET auth_source = 'oidc', password_login_disabled = 1 WHERE id = ?",
        &[user_id.into()],
    )
    .await?;
    Ok(())
}

/// The inverse of [`convert_to_oidc_tx`], for when an account's SSO identity
/// is unbound and it would otherwise have no way in: the origin returns to
/// `local`, the password gate opens, and `password_hash` becomes the one the
/// administrator supplies in the same request. Never the hash retired at
/// conversion time — it predates the current password policy, and on a
/// JIT-created account there is nothing but the empty placeholder.
pub async fn restore_local_login_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    user_id: &str,
    password_hash: &str,
) -> Result<(), AppError> {
    tx.execute(
        "UPDATE users
         SET auth_source = 'local', password_login_disabled = 0, password_hash = ?,
             updated_at = datetime('now')
         WHERE id = ?",
        &[password_hash.into(), user_id.into()],
    )
    .await?;
    Ok(())
}

/// Replace a password hash inside the caller's transaction — an unbind that
/// also rotates the password of an account whose password login stays open.
pub async fn set_password_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    user_id: &str,
    password_hash: &str,
) -> Result<(), AppError> {
    tx.execute(
        "UPDATE users SET password_hash = ?, updated_at = datetime('now') WHERE id = ?",
        &[password_hash.into(), user_id.into()],
    )
    .await?;
    Ok(())
}

/// Active platform admins that would still have a local password login after
/// excluding `user_id` — the break-glass guard for converting an account.
pub async fn count_active_local_admins_excluding_tx(
    tx: &mut crate::store::exec::DbTx<'_>,
    user_id: &str,
) -> Result<i64, AppError> {
    Ok(tx
        .fetch_optional(
            "SELECT COUNT(*) FROM users
             WHERE is_platform_admin = 1 AND is_active = 1 AND auth_source = 'local' AND id != ?",
            &[user_id.into()],
        )
        .await?
        .map(|row| row.i64(0))
        .unwrap_or(0))
}

/// Pre-update facts (`None` = no such user) — the audit before-snapshot.
#[derive(Debug, Clone)]
pub struct UserUpdateBefore {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_platform_admin: bool,
    pub is_super_admin: bool,
    pub is_active: bool,
    /// Authentication origin and password gate — whether a password can be
    /// set on this account at all (see `store::auth::password_login_allowed`).
    pub auth_source: String,
    pub password_login_disabled: bool,
}

pub async fn update_facts(pool: &DbPool, id: &str) -> Result<Option<UserUpdateBefore>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT id, username, display_name, is_platform_admin, is_super_admin, is_active,
                auth_source, password_login_disabled
         FROM users WHERE id = ?",
        &[id.into()],
    )
    .await?;
    Ok(row.map(|r| UserUpdateBefore {
        id: r.text_of("id"),
        username: r.text_of("username"),
        display_name: r.text_of("display_name"),
        is_platform_admin: r.i64_of("is_platform_admin") != 0,
        is_super_admin: r.i64_of("is_super_admin") != 0,
        is_active: r.i64_of("is_active") != 0,
        auth_source: r.text_of("auth_source"),
        password_login_disabled: r.i64_of("password_login_disabled") != 0,
    }))
}

/// Auth facts of one user (`None` = no such row) — the login/session load.
pub struct AuthFactsRow {
    pub id: String,
    pub username: String,
    pub is_platform_admin: bool,
    pub is_super_admin: bool,
    pub is_active: bool,
    pub is_ops: bool,
    /// Unix second of the last IdP-initiated account-wide revocation
    /// (back-channel logout); `0` = never. Compared against the JWT `iat`.
    pub sessions_revoked_epoch: i64,
}

pub async fn auth_facts(pool: &DbPool, user_id: &str) -> Result<Option<AuthFactsRow>, AppError> {
    Ok(exec::fetch_optional(
        pool,
        "SELECT id, username, is_platform_admin, is_super_admin, is_active, is_ops,
                sessions_revoked_epoch
         FROM users WHERE id = ?",
        &[user_id.into()],
    )
    .await?
    .map(|r| AuthFactsRow {
        id: r.text_of("id"),
        username: r.text_of("username"),
        is_platform_admin: r.i64_of("is_platform_admin") != 0,
        is_super_admin: r.i64_of("is_super_admin") != 0,
        is_active: r.i64_of("is_active") != 0,
        is_ops: r.i64_of("is_ops") != 0,
        sessions_revoked_epoch: r.i64_of("sessions_revoked_epoch"),
    }))
}

/// Revoke every user-JWT session of one account: stamp `sessions_revoked_epoch`
/// with the current Unix second (monotonic — a stale concurrent event cannot
/// move it backwards). Returns rows affected (`0` = no such user).
///
/// Only user JWTs consult this stamp; API tokens are Buz-owned credentials and
/// are deliberately unaffected (see `platform/oidc-sso.md`).
pub async fn revoke_sessions(pool: &DbPool, user_id: &str) -> Result<u64, AppError> {
    use crate::store::exec::SqlValue;
    use crate::store::sql::Sql;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(exec::execute_sql(
        pool,
        Sql::Dual {
            sqlite: "UPDATE users SET sessions_revoked_epoch = MAX(sessions_revoked_epoch, ?) WHERE id = ?",
            pg: "UPDATE users SET sessions_revoked_epoch = GREATEST(sessions_revoked_epoch, $1) WHERE id = $2",
        },
        &[SqlValue::Int(now), user_id.into()],
    )
    .await?)
}

/// `(team_id, slug, name, role)` of one user's memberships, team-name ordered.
pub async fn memberships(
    pool: &DbPool,
    user_id: &str,
) -> Result<Vec<(String, String, String, String)>, AppError> {
    Ok(exec::fetch_all(
        pool,
        "SELECT tm.team_id, t.slug, t.name, tm.role
         FROM team_members tm
         JOIN teams t ON t.id = tm.team_id
         WHERE tm.user_id = ?
         ORDER BY t.name ASC",
        &[user_id.into()],
    )
    .await?
    .into_iter()
    .map(|r| (r.text(0), r.text(1), r.text(2), r.text(3)))
    .collect())
}

/// Ids of active platform admins (bootstrap attaches them to the default team).
pub async fn active_platform_admin_ids(pool: &DbPool) -> Result<Vec<String>, AppError> {
    Ok(exec::fetch_all(
        pool,
        "SELECT id FROM users WHERE is_platform_admin = 1 AND is_active = 1",
        &[],
    )
    .await?
    .into_iter()
    .map(|r| r.text(0))
    .collect())
}

/// Replace one user's password hash.
pub async fn update_password(pool: &DbPool, id: &str, password_hash: &str) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET password_hash = ?, updated_at = datetime('now') WHERE id = ?",
        &[password_hash.into(), id.into()],
    )
    .await?;
    Ok(())
}

/// Replace one user's display name.
pub async fn update_display_name(
    pool: &DbPool,
    id: &str,
    display_name: &str,
) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET display_name = ?, updated_at = datetime('now') WHERE id = ?",
        &[display_name.into(), id.into()],
    )
    .await?;
    Ok(())
}

/// Active platform-admin count — the "cannot remove the last platform
/// admin" guard reads this.
pub async fn count_active_platform_admins(pool: &DbPool) -> Result<i64, AppError> {
    Ok(exec::fetch_scalar_i64(
        pool,
        "SELECT COUNT(*) FROM users WHERE is_platform_admin = 1 AND is_active = 1",
        &[],
    )
    .await?)
}

/// Set one user's platform-admin flag.
pub async fn update_is_platform_admin(pool: &DbPool, id: &str, flag: bool) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET is_platform_admin = ?, updated_at = datetime('now') WHERE id = ?",
        &[SqlValue::Int(if flag { 1 } else { 0 }), id.into()],
    )
    .await?;
    Ok(())
}

/// Active super-admin count — the "cannot remove the last super admin"
/// guard reads this. Counts *effective* super admins (flag + platform admin),
/// the same predicate as [`is_effective_super`].
pub async fn count_active_super_admins(pool: &DbPool) -> Result<i64, AppError> {
    Ok(exec::fetch_scalar_i64(
        pool,
        "SELECT COUNT(*) FROM users
         WHERE is_super_admin = 1 AND is_platform_admin = 1 AND is_active = 1",
        &[],
    )
    .await?)
}

/// Set one user's super-admin flag.
pub async fn update_is_super_admin(pool: &DbPool, id: &str, flag: bool) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET is_super_admin = ?, updated_at = datetime('now') WHERE id = ?",
        &[SqlValue::Int(if flag { 1 } else { 0 }), id.into()],
    )
    .await?;
    Ok(())
}

/// Set one user's platform-ops flag.
pub async fn update_is_ops(pool: &DbPool, id: &str, flag: bool) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET is_ops = ?, updated_at = datetime('now') WHERE id = ?",
        &[SqlValue::Int(if flag { 1 } else { 0 }), id.into()],
    )
    .await?;
    Ok(())
}

/// Set one user's active flag.
pub async fn update_is_active(pool: &DbPool, id: &str, flag: bool) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET is_active = ?, updated_at = datetime('now') WHERE id = ?",
        &[SqlValue::Int(if flag { 1 } else { 0 }), id.into()],
    )
    .await?;
    Ok(())
}

/// Post-update facts (all seven columns, including `is_ops`) — the audit
/// after-snapshot.
#[derive(Debug, Clone)]
pub struct UserUpdateAfter {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub is_platform_admin: bool,
    pub is_super_admin: bool,
    pub is_active: bool,
    pub is_ops: bool,
}

pub async fn update_after(pool: &DbPool, id: &str) -> Result<UserUpdateAfter, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT id, username, display_name, is_platform_admin, is_super_admin, is_active, is_ops FROM users WHERE id = ?",
        &[id.into()],
    )
    .await?
    .ok_or(sqlx::Error::RowNotFound)?;
    Ok(UserUpdateAfter {
        id: row.text_of("id"),
        username: row.text_of("username"),
        display_name: row.text_of("display_name"),
        is_platform_admin: row.i64_of("is_platform_admin") != 0,
        is_super_admin: row.i64_of("is_super_admin") != 0,
        is_active: row.i64_of("is_active") != 0,
        is_ops: row.i64_of("is_ops") != 0,
    })
}

/// Pre-delete facts (`None` = no such user) — the audit before-snapshot.
#[derive(Debug, Clone)]
pub struct UserDeleteBefore {
    pub username: String,
    pub display_name: String,
    pub is_platform_admin: bool,
    pub is_super_admin: bool,
    pub is_active: bool,
}

pub async fn delete_facts(pool: &DbPool, id: &str) -> Result<Option<UserDeleteBefore>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT username, display_name, is_platform_admin, is_super_admin, is_active FROM users WHERE id = ?",
        &[id.into()],
    )
    .await?;
    Ok(row.map(|r| UserDeleteBefore {
        username: r.text_of("username"),
        display_name: r.text_of("display_name"),
        is_platform_admin: r.i64_of("is_platform_admin") != 0,
        is_super_admin: r.i64_of("is_super_admin") != 0,
        is_active: r.i64_of("is_active") != 0,
    }))
}

/// Delete one user; returns `false` when nothing matched (caller surfaces
/// `NotFound`).
pub async fn delete(pool: &DbPool, id: &str) -> Result<bool, AppError> {
    let n = exec::execute(pool, "DELETE FROM users WHERE id = ?", &[id.into()]).await?;
    Ok(n > 0)
}
