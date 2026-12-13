//! A failed job carries its cause: derived once at the terminal transition from
//! the step statuses and the stored log rows, then served to every reader.
//!
//! The point is that a reader (person or agent) does not have to page through
//! megabytes of log to learn what broke. These pin the write path end to end
//! through the Runner's status endpoint, not just the pure extractor.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use manager::store::exec;
use shared::auth::{Role, TokenManager};

const JWT_SECRET: &str = "test-secret-0123456789-abcdefghijklmnop";

/// TestApp already seeds admin-1 / team-1 / runner-1. Add the pipeline and the
/// running job, and point the seeded runner at the JWT the test presents.
async fn seed(app: &TestApp) {
    exec::execute(
        &app.pool,
        "UPDATE runners SET token = ? WHERE id = ?",
        &[
            shared::api_token::hash_token(&runner_jwt()).into(),
            common::RUNNER.into(),
        ],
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
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, runner_id, status, step_statuses)
         VALUES ('job-1', 'pipe-1', ?, 'running', ?)",
        &[
            common::RUNNER.into(),
            serde_json::json!([{ "step_order": 0, "status": "failed", "name": "build" }])
                .to_string()
                .into(),
        ],
    )
    .await
    .unwrap();
}

fn runner_jwt() -> String {
    TokenManager::new(JWT_SECRET)
        .create_token(common::RUNNER, Role::Runner, 24)
        .unwrap()
}

async fn report_status(app: &TestApp, body: serde_json::Value) -> StatusCode {
    app.call(
        "PATCH",
        "/api/v1/jobs/job-1/status",
        Some(&runner_jwt()),
        Some(body),
    )
    .await
    .0
}

#[tokio::test]
async fn a_failed_job_stores_and_serves_its_cause() {
    let app = TestApp::boot().await;
    seed(&app).await;
    exec::execute(
        &app.pool,
        "INSERT INTO job_logs (id, job_id, chunk_index, step_order, log_content)
         VALUES ('c1', 'job-1', 0, 0, ?)",
        &["==> ERROR\n\
           step 'build' failed (exit 101)\n  \
           command  cargo build\n  \
           hint     command not found in the execution environment.\n"
            .into()],
    )
    .await
    .unwrap();

    let status = report_status(&app, serde_json::json!({ "status": "failed" })).await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = app.get("/api/v1/jobs/job-1", Some(&app.admin_jwt())).await;
    let summary = &body["data"]["failure_summary"];
    assert_eq!(summary["headline"], "build: failed (exit 101)", "{body}");
    assert_eq!(summary["causes"][0]["step_name"], "build");
    assert_eq!(summary["causes"][0]["step_order"], 0);
    assert!(summary["causes"][0]["evidence"][0]
        .as_str()
        .unwrap()
        .contains("command not found"));

    // The list carries the headline only — one line, no evidence arrays.
    let (_, list) = app.get("/api/v1/jobs", Some(&app.admin_jwt())).await;
    let job = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "job-1")
        .expect("job in list");
    assert_eq!(job["failure_headline"], "build: failed (exit 101)");
}

#[tokio::test]
async fn a_successful_job_stores_no_cause() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let status = report_status(&app, serde_json::json!({ "status": "success" })).await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = app.get("/api/v1/jobs/job-1", Some(&app.admin_jwt())).await;
    assert!(
        body["data"]["failure_summary"].is_null(),
        "success must not carry a cause: {body}"
    );
    let (_, list) = app.get("/api/v1/jobs", Some(&app.admin_jwt())).await;
    let job = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == "job-1")
        .expect("job in list");
    assert!(job["failure_headline"].is_null(), "{job}");
}

#[tokio::test]
async fn a_failure_with_no_evidence_still_names_the_step() {
    let app = TestApp::boot().await;
    seed(&app).await;

    let status = report_status(&app, serde_json::json!({ "status": "failed" })).await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = app.get("/api/v1/jobs/job-1", Some(&app.admin_jwt())).await;
    assert_eq!(
        body["data"]["failure_summary"]["headline"],
        "build: step failed"
    );
    assert_eq!(
        body["data"]["failure_summary"]["causes"][0]["evidence"],
        serde_json::json!([])
    );
}
