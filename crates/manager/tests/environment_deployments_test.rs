//! The environment deploy view: what reached this environment, by whom, when,
//! and which commit — plus the team scoping that keeps a shared environment
//! from leaking another team's pipeline names.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use manager::store::exec::{self, SqlValue};

async fn seed(app: &TestApp) {
    exec::execute(
        &app.pool,
        "INSERT INTO environments (id, name, slug) VALUES ('env-1', 'Prod', 'prod')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO pipelines (id, name, team_id) VALUES ('pipe-1', 'demo', ?)",
        &[common::TEAM.into()],
    )
    .await
    .unwrap();
    // Three attempts against the environment: an old success (the current
    // deployment), a later failure, and a job on another team's pipeline that
    // this caller must not see.
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, environment_id, status, trigger_by, run_number, snapshot, created_at)
         VALUES ('job-old', 'pipe-1', 'env-1', 'success', 'alice', 7, ?, '2026-12-13 09:00:00')",
        &[serde_json::json!({ "inputs": { "GIT_SHA": "abc1234def" } }).to_string().into()],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, environment_id, status, trigger_by, run_number, snapshot, created_at)
         VALUES ('job-new', 'pipe-1', 'env-1', 'failed', 'bob', 8, ?, '2026-12-13 10:00:00')",
        &["{}".into()],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO pipelines (id, name, team_id) VALUES ('pipe-other', 'other-team-pipeline', 'team-other')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, environment_id, status, trigger_by, created_at)
         VALUES ('job-hidden', 'pipe-other', 'env-1', 'success', 'carol', '2026-12-13 11:00:00')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn admin_sees_every_team_and_current_is_the_newest_success() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = app
        .get(
            "/api/v1/environments/env-1/deployments",
            Some(&app.admin_jwt()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Current = the newest SUCCESSFUL attempt across every team (job-hidden,
    // 11:00), not the newest attempt (job-new, failed at 10:00).
    assert_eq!(body["data"]["current"]["id"], "job-hidden");
    // Latest = the newest attempt regardless of outcome.
    assert_eq!(body["data"]["latest"]["id"], "job-hidden");
    assert!(
        body["data"]["latest"]["git_sha"].is_null(),
        "manual runs have no sha"
    );

    let jobs = body["data"]["jobs"].as_array().expect("history");
    assert_eq!(jobs.len(), 3, "admins see every team: {jobs:?}");
    assert_eq!(jobs[0]["id"], "job-hidden", "newest first");
    assert_eq!(jobs[1]["id"], "job-new");
    assert_eq!(jobs[2]["id"], "job-old");
}

#[tokio::test]
async fn member_only_sees_their_teams_pipelines() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let (status, body) = app
        .get(
            "/api/v1/environments/env-1/deployments",
            Some(&app.member_jwt()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let jobs = body["data"]["jobs"].as_array().expect("history");
    assert_eq!(jobs.len(), 2, "other team's rows are scoped away: {jobs:?}");
    assert!(
        !serde_json::to_string(&jobs)
            .unwrap()
            .contains("other-team-pipeline"),
        "another team's pipeline name must not leak: {jobs:?}"
    );
    // The member's own current deployment is the older success, with its sha.
    assert_eq!(body["data"]["current"]["id"], "job-old");
    assert_eq!(body["data"]["current"]["git_sha"], "abc1234def");
}

#[tokio::test]
async fn missing_environment_answers_404() {
    let app = TestApp::boot().await;
    let (status, _) = app
        .get(
            "/api/v1/environments/nope/deployments",
            Some(&app.admin_jwt()),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deployments_require_a_session() {
    let app = TestApp::boot().await;
    seed(&app).await;
    let (status, _) = app
        .get("/api/v1/environments/env-1/deployments", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
