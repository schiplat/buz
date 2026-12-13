//! `GET /audit-logs/export` — CSV export of the audit trail.
//!
//! The export shares the list endpoint's WHERE builder; these tests pin the
//! parts that a shared builder alone does not guarantee: the response is real
//! CSV (not the JSON envelope), the visibility tier still applies, and the
//! export is itself audited.

mod common;

use axum::http::StatusCode;
use common::TestApp;

/// Seed one audit row through the real recorder, so the tests do not depend
/// on which API mutation happens to write one.
async fn seed_row(app: &TestApp, action: &str, actor_id: &str, username: &str) {
    use manager::audit::{Action, AuditEvent};
    // Actions are a closed enum; the CSV assertions only need a known one.
    let mapped = match action {
        "auth.login" => Action::AuthLogin,
        other => panic!("unmapped action {other}"),
    };
    let event = AuditEvent::actor(actor_id, username, mapped).resource("user", actor_id, username);
    manager::audit::record(&app.pool, event).await;
}

async fn export(
    app: &TestApp,
    bearer: &str,
    query: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let uri = if query.is_empty() {
        "/api/v1/audit-logs/export".to_string()
    } else {
        format!("/api/v1/audit-logs/export?{query}")
    };
    let (status, headers, body) = app.call_raw("GET", &uri, Some(bearer), &[], None).await;
    (
        status,
        headers,
        String::from_utf8(body.to_vec()).unwrap_or_default(),
    )
}

fn assert_csv_content_type(headers: &axum::http::HeaderMap) {
    let ctype = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(
        ctype, "text/csv; charset=utf-8",
        "export must answer CSV, not the JSON envelope"
    );
}

#[tokio::test]
async fn export_returns_csv_with_header_and_rows() {
    let app = TestApp::boot().await;
    seed_row(&app, "auth.login", common::ADMIN, "boss").await;

    let (status, headers, csv) = export(&app, &app.admin_jwt(), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_csv_content_type(&headers);
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "created_at,actor_username,action,resource_type,resource_name,resource_id,team_id,ip,before,after,meta"
    );
    assert!(
        lines.any(|l| l.contains("auth.login") && l.contains("boss")),
        "seeded row must appear: {csv}"
    );
}

#[tokio::test]
async fn export_applies_filters() {
    let app = TestApp::boot().await;
    seed_row(&app, "auth.login", common::ADMIN, "boss").await;

    let (status, headers, filtered) = export(&app, &app.admin_jwt(), "action=secret.delete").await;
    assert_eq!(status, StatusCode::OK);
    assert_csv_content_type(&headers);
    assert!(
        !filtered.contains("auth.login"),
        "a non-matching action filter must drop the row: {filtered}"
    );
    assert_eq!(filtered.lines().count(), 1, "header only");

    let (status, _, matched) = export(&app, &app.admin_jwt(), "action=auth.login").await;
    assert_eq!(status, StatusCode::OK);
    assert!(matched.contains("auth.login"));
}

#[tokio::test]
async fn export_is_itself_audited() {
    let app = TestApp::boot().await;
    let token = app.admin_jwt();

    let (status, _, _) = export(&app, &token, "").await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = app
        .get("/api/v1/audit-logs?action=audit.export", Some(&token))
        .await;
    assert_eq!(status, StatusCode::OK);
    let total = body["data"]["total"].as_i64().unwrap_or_default();
    assert_eq!(
        total, 1,
        "one export produces exactly one audit row: {body}"
    );
}

#[tokio::test]
async fn export_formula_injection_is_neutralised() {
    let app = TestApp::boot().await;
    // A resource name is user input; Excel would evaluate a leading `=`.
    seed_row(&app, "auth.login", common::ADMIN, "=cmd|'/c calc'!A1").await;

    let (status, headers, csv) = export(&app, &app.admin_jwt(), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_csv_content_type(&headers);
    let data_line = csv
        .lines()
        .find(|l| l.contains("auth.login"))
        .unwrap_or_else(|| panic!("seeded row missing: {csv}"));
    assert!(
        data_line.contains("'=cmd"),
        "leading = must be neutralised with an apostrophe: {data_line}"
    );
}

#[tokio::test]
async fn export_rejects_non_admins() {
    let app = TestApp::boot().await;
    let (status, _, _) = export(&app, &app.member_jwt(), "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
