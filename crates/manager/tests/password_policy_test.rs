//! One password policy, one "can this account use a password?" predicate.
//!
//! - An administrator creating a user or resetting a password is held to the
//!   same policy as setup and self-service change.
//! - An SSO-only account — created that way or converted from a local one —
//!   can neither be given nor change a local password, and `/auth/me` says so.
//! - Login refuses every failure that happens before a real password check
//!   identically, in body and in time, and says "user is disabled" only to
//!   someone who has just proven the password.
//!
//! Dual-backend via the shared fixture (`BUZ_TEST_DB=pg` runs the same
//! journeys on Postgres).

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{data, TestApp};
use manager::password::hash_password;
use manager::store::exec;
use serde_json::{json, Value};
use shared::auth::Role;

const STRONG: &str = "Str0ng!Passw0rd";
const OTHER_STRONG: &str = "An0ther!Secret";
const WRONG: &str = "Wr0ng!Password";

/// Give a seeded account a real, verifiable password (the cast ships with a
/// placeholder hash that never verifies).
async fn set_password(app: &TestApp, user_id: &str, password: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET password_hash = ? WHERE id = ?",
        &[hash_password(password).unwrap().into(), user_id.into()],
    )
    .await
    .unwrap();
}

/// Close the password gate the way converting an account to SSO-only does.
async fn close_password_gate(app: &TestApp, user_id: &str) {
    exec::execute(
        &app.pool,
        "UPDATE users SET auth_source = 'oidc', password_login_disabled = 1 WHERE id = ?",
        &[user_id.into()],
    )
    .await
    .unwrap();
}

async fn stored_hash(app: &TestApp, user_id: &str) -> String {
    exec::fetch_optional(
        &app.pool,
        "SELECT password_hash FROM users WHERE id = ?",
        &[user_id.into()],
    )
    .await
    .unwrap()
    .map(|r| r.text_of("password_hash"))
    .expect("user row")
}

async fn stored_display_name(app: &TestApp, user_id: &str) -> String {
    exec::fetch_optional(
        &app.pool,
        "SELECT display_name FROM users WHERE id = ?",
        &[user_id.into()],
    )
    .await
    .unwrap()
    .map(|r| r.text_of("display_name"))
    .expect("user row")
}

async fn login(app: &TestApp, username: &str, password: &str) -> (StatusCode, Value) {
    app.post(
        "/api/v1/auth/login",
        None,
        json!({ "username": username, "password": password }),
    )
    .await
}

fn message(body: &Value) -> String {
    body.pointer("/message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn admin_created_passwords_follow_the_policy() {
    let app = TestApp::boot().await;
    let admin = app.admin_jwt();

    for (weak, why) in [
        ("Sh0rt!", "too short"),
        ("alllowercase1!", "no uppercase"),
        ("ALLUPPERCASE1!", "no lowercase"),
        ("NoDigitsHere!!", "no digit"),
        ("NoSymbol12345", "no symbol"),
        ("Has Space1!x", "whitespace"),
    ] {
        let (status, body) = app
            .post(
                "/api/v1/users",
                Some(&admin),
                json!({ "username": "weak-user", "password": weak }),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{why}: {body}");
    }
    let (_, users) = app.get("/api/v1/users", Some(&admin)).await;
    assert!(
        !data(&users)
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["username"] == "weak-user"),
        "a refused password must not leave the account behind"
    );

    let (status, body) = app
        .post(
            "/api/v1/users",
            Some(&admin),
            json!({ "username": "fresh", "password": STRONG }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, session) = login(&app, "fresh", STRONG).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the new password signs in: {session}"
    );
}

#[tokio::test]
async fn admin_reset_follows_the_policy_and_applies_nothing_when_refused() {
    let app = TestApp::boot().await;
    let admin = app.admin_jwt();
    set_password(&app, common::MEMBER, STRONG).await;
    let before = stored_hash(&app, common::MEMBER).await;
    let uri = format!("/api/v1/users/{}", common::MEMBER);

    // A weak password is refused, and the rest of the same request is not
    // applied either — the check runs before any write.
    let (status, body) = app
        .put(
            &uri,
            Some(&admin),
            json!({ "password": "weak", "display_name": "Renamed" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(stored_hash(&app, common::MEMBER).await, before);
    assert_eq!(stored_display_name(&app, common::MEMBER).await, "member");

    let (status, body) = app
        .put(&uri, Some(&admin), json!({ "password": OTHER_STRONG }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        login(&app, "member", STRONG).await.0,
        StatusCode::UNAUTHORIZED,
        "the old password stops working"
    );
    assert_eq!(login(&app, "member", OTHER_STRONG).await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_sso_only_account_cannot_be_given_a_local_password() {
    let app = TestApp::boot().await;
    let admin = app.admin_jwt();

    // Created SSO-only (JIT / approval): the hash is the empty placeholder.
    manager::store::users::insert_oidc(&app.pool, "sso-1", "sso-user", "Sso User")
        .await
        .unwrap();
    // Converted from a local account: a real hash, kept for audit, now dead.
    set_password(&app, common::MEMBER, STRONG).await;
    close_password_gate(&app, common::MEMBER).await;
    let kept = stored_hash(&app, common::MEMBER).await;

    for id in ["sso-1", common::MEMBER] {
        let (status, body) = app
            .put(
                &format!("/api/v1/users/{id}"),
                Some(&admin),
                json!({ "password": OTHER_STRONG }),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{id}: {body}");
        assert!(message(&body).contains("no local password"), "{id}: {body}");
    }
    assert_eq!(stored_hash(&app, "sso-1").await, "", "still no password");
    assert_eq!(stored_hash(&app, common::MEMBER).await, kept);

    // Everything that is not a password stays editable.
    let (status, body) = app
        .put(
            "/api/v1/users/sso-1",
            Some(&admin),
            json!({ "display_name": "Renamed" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored_display_name(&app, "sso-1").await, "Renamed");
}

#[tokio::test]
async fn change_password_is_refused_wherever_password_login_is_closed() {
    let app = TestApp::boot().await;
    set_password(&app, common::MEMBER, STRONG).await;
    let member = app.member_jwt();

    let (status, body) = app
        .post(
            "/api/v1/auth/change-password",
            Some(&member),
            json!({ "current_password": STRONG, "new_password": OTHER_STRONG }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a local account may change it: {body}"
    );

    // Converted to SSO-only the account keeps its old hash. Knowing that
    // password must not let it set a new one: nothing could sign in with it.
    close_password_gate(&app, common::MEMBER).await;
    let kept = stored_hash(&app, common::MEMBER).await;
    let (status, body) = app
        .post(
            "/api/v1/auth/change-password",
            Some(&member),
            json!({ "current_password": OTHER_STRONG, "new_password": STRONG }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("no local password"), "{body}");
    assert_eq!(stored_hash(&app, common::MEMBER).await, kept);
}

#[tokio::test]
async fn me_reports_whether_the_account_can_use_a_password() {
    let app = TestApp::boot().await;

    set_password(&app, common::ADMIN, STRONG).await;
    let (status, body) = app.get("/api/v1/auth/me", Some(&app.admin_jwt())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(data(&body)["auth_source"], "local");
    assert_eq!(data(&body)["password_login"], true);

    manager::store::users::insert_oidc(&app.pool, "sso-1", "sso-user", "Sso User")
        .await
        .unwrap();
    let (status, body) = app
        .get("/api/v1/auth/me", Some(&app.jwt("sso-1", Role::User)))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(data(&body)["auth_source"], "oidc");
    assert_eq!(
        data(&body)["password_login"],
        false,
        "an SSO-only account has no password to change"
    );

    // Converted, hash retained: the old hash must not read as "has a password".
    set_password(&app, common::MEMBER, STRONG).await;
    close_password_gate(&app, common::MEMBER).await;
    let (_, body) = app.get("/api/v1/auth/me", Some(&app.member_jwt())).await;
    assert_eq!(data(&body)["password_login"], false);
}

#[tokio::test]
async fn login_discloses_a_disabled_account_only_after_the_password_checked_out() {
    let app = TestApp::boot().await;
    set_password(&app, common::MEMBER, STRONG).await;
    exec::execute(
        &app.pool,
        "UPDATE users SET is_active = 0 WHERE id = ?",
        &[common::MEMBER.into()],
    )
    .await
    .unwrap();
    manager::store::users::insert_oidc(&app.pool, "sso-1", "sso-user", "Sso User")
        .await
        .unwrap();

    // Without the password a disabled account looks exactly like a username
    // that does not exist, and like an SSO-only account.
    let (s_unknown, unknown) = login(&app, "nobody", STRONG).await;
    let (s_disabled, disabled) = login(&app, "member", WRONG).await;
    let (s_sso, sso) = login(&app, "sso-user", STRONG).await;
    for status in [s_unknown, s_disabled, s_sso] {
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(message(&unknown).contains("invalid username or password"));
    assert_eq!(message(&unknown), message(&disabled));
    assert_eq!(message(&unknown), message(&sso));

    // Someone who knows the password may be told why it does not work.
    let (status, body) = login(&app, "member", STRONG).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(message(&body).contains("user is disabled"), "{body}");
}

/// The response *body* being identical is not enough: a refusal that skips the
/// password hash returns in microseconds while a wrong password costs an
/// Argon2 round, and the clock then says which usernames exist and which
/// accounts are SSO-only. Interleaved best-of-N keeps scheduler noise out of
/// it; the gap being closed is two orders of magnitude, the bar is one half.
#[tokio::test]
async fn refusals_before_verification_cost_a_verification() {
    let app = TestApp::boot().await;
    set_password(&app, common::MEMBER, STRONG).await;
    manager::store::users::insert_oidc(&app.pool, "sso-1", "sso-user", "Sso User")
        .await
        .unwrap();

    let mut wrong = Duration::MAX;
    let mut unknown = Duration::MAX;
    let mut sso_only = Duration::MAX;
    for _ in 0..2 {
        for (username, best) in [
            ("member", &mut wrong),
            ("nobody", &mut unknown),
            ("sso-user", &mut sso_only),
        ] {
            let started = Instant::now();
            let (status, _) = login(&app, username, WRONG).await;
            let took = started.elapsed();
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            *best = (*best).min(took);
        }
    }

    assert!(
        unknown * 2 >= wrong,
        "unknown username answered in {unknown:?} against {wrong:?} for a wrong password"
    );
    assert!(
        sso_only * 2 >= wrong,
        "SSO-only account answered in {sso_only:?} against {wrong:?} for a wrong password"
    );
}
