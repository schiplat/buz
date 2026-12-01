//! The super-admin tier is managed by super admins, and "super" implies
//! "platform admin".
//!
//! The super tier is a widening of platform admin: it sees every audit record
//! and every administrator's API tokens. That makes a super admin's account
//! more powerful than a platform admin's, so a platform admin may not rewrite,
//! disable, delete or reset one — otherwise the tier protects nothing.
//!
//! Dual-backend via the shared fixture (`BUZ_TEST_DB=pg` runs the same
//! journeys on Postgres).

mod common;

use axum::http::StatusCode;
use common::{data, TestApp};
use manager::store::exec;
use manager::store::users::is_effective_super;
use serde_json::{json, Value};

const STRONG: &str = "Str0ng!Passw0rd";
const OTHER_STRONG: &str = "An0ther!Secret";

async fn set_password(app: &TestApp, user_id: &str, password: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET password_hash = ? WHERE id = ?",
        &[
            manager::password::hash_password(password).unwrap().into(),
            user_id.into(),
        ],
    )
    .await
    .unwrap();
}

async fn stored(app: &TestApp, column: &str, user_id: &str) -> String {
    let row = exec::fetch_optional(
        &app.pool,
        &format!("SELECT {column} FROM users WHERE id = ?"),
        &[user_id.into()],
    )
    .await
    .unwrap();
    row.map(|r| r.text_of(column)).expect("user row")
}

fn message(body: &Value) -> String {
    body.pointer("/message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

async fn promote_super(app: &TestApp, id: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET is_platform_admin = 1, is_super_admin = 1 WHERE id = ?",
        &[id.into()],
    )
    .await
    .unwrap();
}

// -- the tier ---------------------------------------------------------------

/// A platform admin who is not a super admin cannot touch a super admin's
/// account: not its profile, not its password, not its active flag, not
/// delete.
#[tokio::test]
async fn a_platform_admin_cannot_manage_a_super_admin_account() {
    let app = TestApp::boot().await;
    promote_super(&app, common::OPS).await;
    set_password(&app, common::OPS, STRONG).await;
    let hash = stored(&app, "password_hash", common::OPS).await;
    let plain = app.admin_jwt();
    let uri = format!("/api/v1/users/{}", common::OPS);

    let (status, body) = app
        .put(&uri, Some(&plain), json!({ "display_name": "Renamed" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = app
        .put(&uri, Some(&plain), json!({ "password": OTHER_STRONG }))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a platform admin must not be able to reset a super admin's password: {body}"
    );

    let (status, body) = app
        .put(&uri, Some(&plain), json!({ "is_active": false }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "nor disable it: {body}");

    let (status, body) = app.delete(&uri, Some(&plain)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "nor delete it: {body}");

    // Nothing was applied on the way to any of those refusals.
    assert_eq!(stored(&app, "display_name", common::OPS).await, "opsone");
    assert_eq!(stored(&app, "password_hash", common::OPS).await, hash);
    assert_eq!(stored(&app, "is_active", common::OPS).await, "1");
}

/// The same operations go through for a caller who is a super admin: the rule
/// is a tier, not a wall.
#[tokio::test]
async fn a_super_admin_can_manage_another_super_admin() {
    let app = TestApp::boot().await;
    promote_super(&app, common::ADMIN).await;
    promote_super(&app, common::OPS).await;
    let boss = app.admin_jwt();
    let uri = format!("/api/v1/users/{}", common::OPS);

    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "display_name": "Ops Two" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_active": false }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_active": true }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = app.delete(&uri, Some(&boss)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// -- the flag couples to platform admin -------------------------------------

/// `super` is a widening of `platform admin`, never a role of its own: the
/// Manager refuses to create an account holding one without the other, and
/// refuses to drop platform admin from an account that is still super.
#[tokio::test]
async fn super_requires_platform_admin() {
    let app = TestApp::boot().await;
    promote_super(&app, common::ADMIN).await;
    let boss = app.admin_jwt();

    let (status, body) = app
        .post(
            "/api/v1/users",
            Some(&boss),
            json!({ "username": "lonely-super", "password": STRONG,
                    "is_platform_admin": false, "is_super_admin": true }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        message(&body).contains("also be a platform admin"),
        "{body}"
    );

    let (status, body) = app
        .post(
            "/api/v1/users",
            Some(&boss),
            json!({ "username": "temp-admin", "password": STRONG }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let coupled = data(&body)["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/users/{coupled}");

    // A member cannot be made super directly either.
    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_super_admin": true }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        message(&body).contains("also be a platform admin"),
        "{body}"
    );

    // Promote, then try to drop platform admin only: refused, still an admin.
    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_platform_admin": true }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_super_admin": true }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_platform_admin": false }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        message(&body).contains("remove the super admin flag"),
        "{body}"
    );
    assert_eq!(stored(&app, "is_platform_admin", &coupled).await, "1");
}

// -- the self-service guards (previously untested) --------------------------

/// The last super admin cannot drop their own super flag, and nobody can
/// deactivate themself.
#[tokio::test]
async fn the_last_admin_cannot_demote_themself() {
    let app = TestApp::boot().await;
    promote_super(&app, common::ADMIN).await;
    let boss = app.admin_jwt();
    let uri = format!("/api/v1/users/{}", common::ADMIN);

    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_super_admin": false }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("last super admin"), "{body}");

    let (status, body) = app
        .put(&uri, Some(&boss), json!({ "is_active": false }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("deactivate yourself"), "{body}");
}

// -- SSO binding is a second way in -----------------------------------------

/// Linking an SSO identity to an account is the same power as a password
/// reset, so a platform admin cannot do it to a super admin's account either.
#[tokio::test]
async fn a_platform_admin_cannot_link_sso_onto_a_super_admin() {
    let app = TestApp::boot().await;
    promote_super(&app, common::OPS).await;
    let boss = app.admin_jwt();

    manager::store::pending_identities::record_refused(
        &app.pool,
        "pending-1",
        "oidc",
        "https://idp.example",
        "sub-super-takeover",
        "attacker@example",
        "Attacker",
        "[]",
    )
    .await
    .unwrap();

    let (status, body) = app
        .post(
            "/api/v1/auth/oidc/identities/pending/pending-1/bind",
            Some(&boss),
            json!({ "user_id": common::OPS }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "binding an identity onto a super admin is a takeover: {body}"
    );

    let bindings = exec::fetch_optional(
        &app.pool,
        "SELECT COUNT(*) FROM external_identities WHERE user_id = ?",
        &[common::OPS.into()],
    )
    .await
    .unwrap()
    .map(|r| r.i64(0))
    .unwrap_or(0);
    assert_eq!(bindings, 0, "no binding was written");

    let (_, queue) = app
        .get("/api/v1/auth/oidc/identities/pending", Some(&boss))
        .await;
    assert_eq!(data(&queue)["items"].as_array().map(Vec::len), Some(1));
}

/// The predicate itself: a stored flag on a member row never confers the tier.
#[test]
fn the_flag_alone_is_not_a_super_admin() {
    assert!(is_effective_super(true, true));
    assert!(!is_effective_super(false, true));
    assert!(!is_effective_super(true, false));
    assert!(!is_effective_super(false, false));
}

/// A stale flag on a member row (written by an older dashboard that offered
/// "Super admin" without "Platform admin") grants nothing at the HTTP layer:
/// `/auth/me` and the account list both report it as false.
#[tokio::test]
async fn a_stale_super_flag_on_a_member_reads_false() {
    let app = TestApp::boot().await;
    exec::execute(
        &app.pool,
        "UPDATE users SET is_super_admin = 1 WHERE id = ?",
        &[common::MEMBER.into()],
    )
    .await
    .unwrap();
    let boss = app.admin_jwt();

    let (status, me) = app.get("/api/v1/auth/me", Some(&app.member_jwt())).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let me = data(&me);
    assert_eq!(me["is_platform_admin"], json!(false));
    assert_eq!(me["is_super_admin"], json!(false), "{me}");

    let (_, listed) = app.get("/api/v1/users", Some(&boss)).await;
    let row = data(&listed)
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == json!(common::MEMBER))
        .unwrap()
        .clone();
    assert_eq!(row["is_super_admin"], json!(false), "{row}");
}
