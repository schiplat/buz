//! `GET /jobs` carries the scheduler's wait reason.
//!
//! `dispatch_reason` is written by the claim path when a poller skips a pending
//! job. The detail endpoint always returned it; the list projection dropped it,
//! which hid the only explanation the queue ever offers behind a per-job click.
//! Pin the projection: seed a pending job with a reason, read the list.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use manager::store::exec::{self, SqlValue};

#[tokio::test]
async fn jobs_list_carries_dispatch_reason() {
    let app = TestApp::boot().await;
    exec::execute(
        &app.pool,
        "INSERT INTO pipelines (id, name, team_id) VALUES ('pipe-1', 'demo', ?)",
        &[common::TEAM.into()],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, status, dispatch_reason)
         VALUES ('job-1', 'pipe-1', 'pending', 'waiting for 2 slot(s) on sandbox host h1 (3/4 in use)')",
        &[] as &[SqlValue],
    )
    .await
    .unwrap();

    let (status, body) = app.get("/api/v1/jobs", Some(&app.admin_jwt())).await;
    assert_eq!(status, StatusCode::OK);
    let jobs = body["data"].as_array().expect("jobs array");
    let job = jobs
        .iter()
        .find(|j| j["id"] == "job-1")
        .unwrap_or_else(|| panic!("seeded job missing: {body}"));
    assert_eq!(
        job["dispatch_reason"], "waiting for 2 slot(s) on sandbox host h1 (3/4 in use)",
        "the list projection must carry the wait reason"
    );
}
