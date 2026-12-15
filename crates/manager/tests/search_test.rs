//! `GET /api/v1/search` — the topbar/⌘K search: scope transparency and
//! permission enforcement.
//!
//! The search is a shortcut, never a disclosure channel. These journeys pin
//! the contract: a member sees only their teams' pipelines/jobs plus global
//! environments (runner/host/audit types absent = no permission); an admin
//! sees all six types; short queries are rejected; the `types=` parameter
//! narrows the fan-out.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use manager::store::exec::{self, SqlValue};

async fn search(
    app: &TestApp,
    token: &str,
    q: &str,
    types: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut uri = format!("/api/v1/search?q={q}");
    if let Some(types) = types {
        uri.push_str(&format!("&types={types}"));
    }
    app.get(&uri, Some(token)).await
}

async fn seed(app: &TestApp) {
    exec::execute(
        &app.pool,
        "INSERT INTO pipelines (id, name, team_id) VALUES ('pipe-1', 'deploy-api', ?)",
        &[common::TEAM.into()],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, status, run_number) VALUES ('job-11111111', 'pipe-1', 'success', 7)",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO environments (id, name, slug) VALUES ('env-1', 'Staging', 'staging')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn member_gets_team_scoped_results_and_no_admin_types() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = search(&app, &app.member_jwt(), "deploy", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let searched = body["data"]["searched"].as_array().unwrap();
    assert!(
        !searched.iter().any(|t| t.as_str() == Some("runner")),
        "member must not search runners: {searched:?}"
    );
    assert!(!searched.iter().any(|t| t.as_str() == Some("audit")));

    let results = body["data"]["results"].as_array().unwrap();
    let hit = results
        .iter()
        .find(|r| r["type"] == "pipeline")
        .expect("pipeline hit");
    assert_eq!(hit["label"], "deploy-api");
    assert!(
        !results
            .iter()
            .any(|r| r["type"] == "runner" || r["type"] == "audit"),
        "admin types must never leak"
    );
}

#[tokio::test]
async fn admin_types_are_searched_for_platform_admins() {
    let app = TestApp::boot().await;
    seed(&app).await;
    exec::execute(
        &app.pool,
        "INSERT INTO runners (id, name, register_token, status) VALUES ('runner-9', 'lab-runner-09', 'tok', 'online')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();

    let (status, body) = search(&app, &app.admin_jwt(), "lab-runner", Some("runner")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{body}");
    assert_eq!(results[0]["type"], "runner");
    assert_eq!(results[0]["label"], "lab-runner-09");
}

#[tokio::test]
async fn job_id_prefix_finds_the_job() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = search(&app, &app.admin_jwt(), "job-1111", Some("job")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], "job-11111111");
}

#[tokio::test]
async fn short_or_missing_query_is_rejected() {
    let app = TestApp::boot().await;
    seed(&app).await;
    let token = &app.admin_jwt();

    let (status, _) = search(&app, token, "a", None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = search(&app, token, "", None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn types_parameter_narrows_the_fan_out() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = search(&app, &app.admin_jwt(), "deploy", Some("pipeline")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let searched = body["data"]["searched"].as_array().unwrap();
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0], "pipeline");
}

/// Matching must be case-insensitive on BOTH backends. SQLite's `LIKE` is
/// case-insensitive by default; Postgres's is case-sensitive, so the store's
/// portable `LOWER(col) LIKE LOWER(?)` spelling is what this pins — on a bare
/// `LIKE` this test fails exactly on the Postgres leg.
#[tokio::test]
async fn mixed_case_query_still_matches() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = search(&app, &app.member_jwt(), "DEPLOY", Some("pipeline")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["data"]["results"].as_array().unwrap();
    let hit = results
        .iter()
        .find(|r| r["type"] == "pipeline")
        .expect("mixed-case query must find 'deploy-api'");
    assert_eq!(hit["label"], "deploy-api");
}
