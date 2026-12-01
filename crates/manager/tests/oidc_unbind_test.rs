//! Unbinding an SSO identity from an account.
//!
//! Removing the link must never strand an account: an SSO-only account has no
//! usable password, so the unbind request has to carry a replacement, held to
//! the ordinary password policy and written in the same transaction. Who may
//! unbind mirrors who may bind, including the super-admin tier rule.
//!
//! Dual-backend via the shared fixture (`BUZ_TEST_DB=pg` runs the same
//! journeys on Postgres).

mod common;

use axum::http::StatusCode;
use common::{data, TestApp};
use manager::store::exec;
use serde_json::{json, Value};

const STRONG: &str = "Str0ng!Passw0rd";
const OTHER_STRONG: &str = "An0ther!Secret";

/// Bind `subject` to `user_id` directly, the way a completed sign-in does.
async fn bind(app: &TestApp, id: &str, subject: &str, user_id: &str) {
    exec::execute(
        &app.pool,
        "INSERT INTO external_identities (id, provider, issuer, subject, user_id)
         VALUES (?, 'oidc', 'https://idp.example', ?, ?)",
        &[id.into(), subject.into(), user_id.into()],
    )
    .await
    .unwrap();
}

/// Close the password gate the way "disable local password" does.
async fn make_sso_only(app: &TestApp, user_id: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET auth_source = 'oidc', password_login_disabled = 1 WHERE id = ?",
        &[user_id.into()],
    )
    .await
    .unwrap();
}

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

async fn binding_count(app: &TestApp, user_id: &str) -> i64 {
    exec::fetch_scalar_i64(
        &app.pool,
        "SELECT COUNT(*) FROM external_identities WHERE user_id = ?",
        &[user_id.into()],
    )
    .await
    .unwrap()
}

async fn login(app: &TestApp, username: &str, password: &str) -> StatusCode {
    app.post(
        "/api/v1/auth/login",
        None,
        json!({ "username": username, "password": password }),
    )
    .await
    .0
}

async fn unbind(app: &TestApp, id: &str, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
    app.post(
        &format!("/api/v1/auth/oidc/identities/{id}/unbind"),
        bearer,
        body,
    )
    .await
}

fn message(body: &Value) -> String {
    body.pointer("/message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

// -- an account that still has its password ---------------------------------

/// The simple case: the account keeps signing in with its password, so the
/// link simply goes away and nothing about the account changes.
#[tokio::test]
async fn unbind_releases_the_link_of_a_password_account() {
    let app = TestApp::boot().await;
    set_password(&app, common::MEMBER, STRONG).await;
    bind(&app, "ident-1", "sub-member", common::MEMBER).await;
    let boss = app.admin_jwt();

    let (status, body) = unbind(&app, "ident-1", Some(&boss), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(data(&body)["restored_local_login"], json!(false));
    assert_eq!(data(&body)["username"], json!("member"));

    assert_eq!(binding_count(&app, common::MEMBER).await, 0);
    let (_, listed) = app.get("/api/v1/users", Some(&boss)).await;
    let member = data(&listed)
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == json!(common::MEMBER))
        .unwrap()
        .clone();
    assert_eq!(member["identities"], json!([]));
    assert_eq!(member["auth_source"], json!("local"));
    assert_eq!(login(&app, "member", STRONG).await, StatusCode::OK);

    // The (provider, subject) pair is free: the same identity can be bound
    // again, here to a different account.
    manager::store::external_identities::insert(
        &app.pool,
        "ident-2",
        "oidc",
        "https://idp.example",
        "sub-member",
        common::OPS,
        "member@sso",
        "Member",
        "[]",
    )
    .await
    .unwrap();

    let audited: i64 = exec::fetch_scalar_i64(
        &app.pool,
        "SELECT COUNT(*) FROM audit_logs WHERE action = 'auth.oidc_identity_unbind'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

/// An SSO-only account has no usable password, so the link cannot simply be
/// removed: the request has to carry a replacement, and a weak one is refused
/// like anywhere else. Every refusal leaves everything as it was.
#[tokio::test]
async fn unbind_of_an_sso_only_account_requires_a_password() {
    let app = TestApp::boot().await;
    bind(&app, "ident-1", "sub-member", common::MEMBER).await;
    make_sso_only(&app, common::MEMBER).await;
    let boss = app.admin_jwt();

    let (status, body) = unbind(&app, "ident-1", Some(&boss), json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("set a password"), "{body}");

    let (status, body) = unbind(&app, "ident-1", Some(&boss), json!({ "password": "weak" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("at least 8 characters"), "{body}");

    let (status, body) = unbind(&app, "ident-1", Some(&boss), json!({ "password": "" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    assert_eq!(
        binding_count(&app, common::MEMBER).await,
        1,
        "no refusal removed the link"
    );
}

// -- an account that signs in only through SSO ------------------------------

/// With a replacement password the account returns to local sign-in: a
/// converted account gets the new password (not the one retired at conversion)
/// and a JIT-created account, which never had one, gets its first.
#[tokio::test]
async fn unbind_with_a_password_restores_local_sign_in() {
    let app = TestApp::boot().await;
    let boss = app.admin_jwt();

    // Converted: a real hash is still stored, retired at conversion time.
    set_password(&app, common::MEMBER, STRONG).await;
    bind(&app, "ident-member", "sub-member", common::MEMBER).await;
    make_sso_only(&app, common::MEMBER).await;
    // JIT: the hash is the empty placeholder.
    manager::store::users::insert_oidc(&app.pool, "sso-1", "sso-user", "Sso User")
        .await
        .unwrap();
    bind(&app, "ident-sso", "sub-sso", "sso-1").await;

    for (id, username) in [("ident-member", "member"), ("ident-sso", "sso-user")] {
        let (status, body) =
            unbind(&app, id, Some(&boss), json!({ "password": OTHER_STRONG })).await;
        assert_eq!(status, StatusCode::OK, "{username}: {body}");
        assert_eq!(
            data(&body)["restored_local_login"],
            json!(true),
            "{username}"
        );
        assert_eq!(
            login(&app, username, OTHER_STRONG).await,
            StatusCode::OK,
            "{username} signs in with the new password"
        );
    }
    assert_eq!(
        login(&app, "member", STRONG).await,
        StatusCode::UNAUTHORIZED,
        "the password retired at conversion must not come back"
    );

    let (_, me) = app.get("/api/v1/auth/me", Some(&app.member_jwt())).await;
    assert_eq!(data(&me)["auth_source"], json!("local"));
    assert_eq!(data(&me)["password_login"], json!(true));

    // Both unbinds are audited, and the password is in neither record.
    let rows = exec::fetch_all(
        &app.pool,
        "SELECT before_json, after_json FROM audit_logs
         WHERE action = 'auth.oidc_identity_unbind'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let text = format!(
            "{} {}",
            row.text_of("before_json"),
            row.text_of("after_json")
        );
        assert!(
            !text.contains(OTHER_STRONG),
            "password in audit record: {text}"
        );
        assert!(text.contains("\"restored_local_login\":true"), "{text}");
    }
}

// -- who may unbind ---------------------------------------------------------

/// Give `id` the super flag on top of platform admin.
async fn promote_super(app: &TestApp, id: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET is_platform_admin = 1, is_super_admin = 1 WHERE id = ?",
        &[id.into()],
    )
    .await
    .unwrap();
}

/// Unbinding is managing the account, like binding: a regular platform admin
/// cannot cut a super admin off from their sign-in identity, or hand that
/// account a password. A super admin can.
#[tokio::test]
async fn only_a_super_admin_can_unbind_a_super_admin() {
    let app = TestApp::boot().await;
    promote_super(&app, common::OPS).await;
    bind(&app, "ident-ops", "sub-ops", common::OPS).await;
    let boss = app.admin_jwt();

    let (status, body) = unbind(
        &app,
        "ident-ops",
        Some(&boss),
        json!({ "password": OTHER_STRONG }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(binding_count(&app, common::OPS).await, 1);

    promote_super(&app, common::ADMIN).await;
    let boss = app.admin_jwt();
    let (status, body) = unbind(&app, "ident-ops", Some(&boss), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(binding_count(&app, common::OPS).await, 0);
}

#[tokio::test]
async fn unknown_binding_is_not_found() {
    let app = TestApp::boot().await;
    let (status, body) = unbind(&app, "nope", Some(&app.admin_jwt()), json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// On an account whose password login is open the password is optional; when
/// supplied it rotates the password in the same step.
#[tokio::test]
async fn unbind_may_rotate_the_password_of_an_open_account() {
    let app = TestApp::boot().await;
    set_password(&app, common::MEMBER, STRONG).await;
    bind(&app, "ident-1", "sub-member", common::MEMBER).await;
    let boss = app.admin_jwt();

    let (status, body) = unbind(
        &app,
        "ident-1",
        Some(&boss),
        json!({ "password": OTHER_STRONG }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(data(&body)["restored_local_login"], json!(false));
    assert_eq!(login(&app, "member", OTHER_STRONG).await, StatusCode::OK);
    assert_eq!(
        login(&app, "member", STRONG).await,
        StatusCode::UNAUTHORIZED
    );
}
