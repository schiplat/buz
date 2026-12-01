//! Identity plane: user counts, first-admin provisioning, login lookup and
//! password changes. The first-admin setup transaction is owned by the
//! handler (it carries the audit record); these tx-internal steps speak SQL
//! inside it.
//!
//! Every function here runs on the dual-backend dispatcher (`store::exec`);
//! the `*_tx` helpers take [`DbTx`](crate::store::exec::DbTx) and share the
//! setup transaction with `crate::audit::record_in_tx`.

use crate::store::exec::{self, DbPool};

use shared::error::AppError;

/// Total user count — the "is this instance initialized" fact.
pub async fn count_users(pool: &DbPool) -> Result<i64, AppError> {
    Ok(exec::fetch_scalar_i64(pool, "SELECT COUNT(*) FROM users", &[]).await?)
}

/// Total user count inside the caller's transaction (setup's re-check).
pub async fn count_users_tx(tx: &mut exec::DbTx<'_>) -> Result<i64, AppError> {
    Ok(tx
        .fetch_optional("SELECT COUNT(*) FROM users", &[])
        .await?
        .map(|r| r.i64(0))
        .unwrap_or(0))
}

/// Insert the first platform admin (super admin, active).
pub async fn insert_first_admin_tx(
    tx: &mut exec::DbTx<'_>,
    user_id: &str,
    username: &str,
    password_hash: &str,
) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, is_super_admin, is_active)
         VALUES (?, ?, ?, ?, 1, 1, 1)",
        &[
            user_id.into(),
            username.into(),
            password_hash.into(),
            username.into(),
        ],
    )
    .await?;
    Ok(())
}

/// Id of the bootstrap default team, if it exists.
pub async fn default_team_id_tx(tx: &mut exec::DbTx<'_>) -> Result<Option<String>, AppError> {
    Ok(tx
        .fetch_optional("SELECT id FROM teams WHERE slug = 'default'", &[])
        .await?
        .map(|r| r.text(0)))
}

/// Attach a user to a team as owner (no-op when already a member).
pub async fn attach_team_owner_tx(
    tx: &mut exec::DbTx<'_>,
    team_id: &str,
    user_id: &str,
) -> Result<(), AppError> {
    tx.execute(
        "INSERT INTO team_members (team_id, user_id, role) VALUES (?, ?, 'owner')
         ON CONFLICT DO NOTHING",
        &[team_id.into(), user_id.into()],
    )
    .await?;
    Ok(())
}

/// One user's login facts by username (`None` = no such user). The password
/// hash is needed for verification only — never log it.
#[derive(Debug, Clone)]
pub struct LoginUser {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub is_platform_admin: bool,
    pub is_active: bool,
    pub is_ops: bool,
    /// Authentication origin: `local` (password) or `oidc` (SSO only).
    pub auth_source: String,
    /// Closed for every SSO-only account (JIT, approval-created, or converted
    /// from a local one). See [`password_login_allowed`].
    pub password_login_disabled: bool,
}

impl LoginUser {
    /// Whether this account may sign in with a local password at all.
    pub fn password_login_allowed(&self) -> bool {
        password_login_allowed(&self.auth_source, self.password_login_disabled)
    }
}

/// Whether an account of this origin may authenticate — and therefore set or
/// change — a local password.
///
/// The one predicate behind every place that must agree: the login gate,
/// self-service password change, an administrator's reset, and the
/// `password_login` flag `/auth/me` reports to the dashboard. An account
/// *linked* to SSO with its password kept is `local` and open; an SSO-only one
/// is closed whether it was created that way (empty hash) or converted from a
/// local account (old hash retained for audit, but dead).
pub fn password_login_allowed(auth_source: &str, password_login_disabled: bool) -> bool {
    auth_source == "local" && !password_login_disabled
}

pub async fn find_login_by_username(
    pool: &DbPool,
    username: &str,
) -> Result<Option<LoginUser>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT id, username, password_hash, is_platform_admin, is_active, is_ops,
                auth_source, password_login_disabled
         FROM users WHERE username = ?",
        &[username.into()],
    )
    .await?;
    Ok(row.map(|r| LoginUser {
        id: r.text_of("id"),
        username: r.text_of("username"),
        password_hash: r.text_of("password_hash"),
        is_platform_admin: r.i64_of("is_platform_admin") != 0,
        is_active: r.i64_of("is_active") != 0,
        is_ops: r.i64_of("is_ops") != 0,
        auth_source: r.text_of("auth_source"),
        password_login_disabled: r.i64_of("password_login_disabled") != 0,
    }))
}

/// Whether `username` is already taken (the tx-side deconflict loop for
/// creating a user during identity approval).
pub async fn username_taken_tx(tx: &mut exec::DbTx<'_>, username: &str) -> Result<bool, AppError> {
    Ok(tx
        .fetch_optional(
            "SELECT id FROM users WHERE username = ?",
            &[username.into()],
        )
        .await?
        .is_some())
}

/// What decides whether one account can use a local password.
#[derive(Debug, Clone)]
pub struct PasswordState {
    pub password_hash: String,
    pub auth_source: String,
    pub password_login_disabled: bool,
}

impl PasswordState {
    /// The account can sign in with a password *and* has one to change: the
    /// origin gate is open and the stored hash is not the empty placeholder.
    pub fn can_use_password(&self) -> bool {
        password_login_allowed(&self.auth_source, self.password_login_disabled)
            && !self.password_hash.is_empty()
    }
}

/// Password facts of one user (`None` = no such user).
pub async fn password_state_of(
    pool: &DbPool,
    user_id: &str,
) -> Result<Option<PasswordState>, AppError> {
    Ok(exec::fetch_optional(
        pool,
        "SELECT password_hash, auth_source, password_login_disabled FROM users WHERE id = ?",
        &[user_id.into()],
    )
    .await?
    .map(|r| PasswordState {
        password_hash: r.text_of("password_hash"),
        auth_source: r.text_of("auth_source"),
        password_login_disabled: r.i64_of("password_login_disabled") != 0,
    }))
}

/// Replace one user's password hash.
pub async fn update_password(
    pool: &DbPool,
    user_id: &str,
    password_hash: &str,
) -> Result<(), AppError> {
    exec::execute(
        pool,
        "UPDATE users SET password_hash = ?, updated_at = datetime('now') WHERE id = ?",
        &[password_hash.into(), user_id.into()],
    )
    .await?;
    Ok(())
}
