//! Integration tests for the remote Runner restart flow:
//!   POST /runners/{id}/restart  → sets restart_requested (admin only, no running jobs)
//!   POST /runners/heartbeat     → serves the flag once, then clears it
//!   GET  /runners/poll         → blocks dispatch while restart_requested

mod common;

use axum::{
    body::Body,
    http::{header::AUTHORIZATION, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use manager::store::exec;
use shared::auth::{Role, TokenManager};

use tower::ServiceExt;

use manager::api;
use manager::config::AuthConfig;
use manager::config::Config;
use manager::config::PipelineConfig;
use manager::config::RunnerConfig;
use manager::config::ServerConfig;
use manager::services::log_broadcast::LogBroadcaster;
use manager::state::AppState;

/// Form retirement: create/update write a YAML file under `yaml_scan_dir`.
/// Tests in one binary run in parallel, so each gets its own directory (leaked
/// on purpose — the process exits after the test binary finishes).
fn isolated_pipeline_config() -> PipelineConfig {
    let path = tempfile::tempdir().expect("temp scan dir").keep();
    PipelineConfig {
        yaml_scan_dir: path.to_string_lossy().into_owned(),
        ..PipelineConfig::default()
    }
}

const JWT_SECRET: &str = "test-secret-0123456789-abcdefghijklmnop";

const ADMIN_ID: &str = "admin-1";
const MEMBER_ID: &str = "member-1";
const RUNNER_ID: &str = "runner-1";

fn test_config() -> Config {
    Config {
        server: ServerConfig::default(),
        database: Default::default(),
        cluster: Default::default(),
        auth: AuthConfig {
            jwt_secret: JWT_SECRET.into(),
            jwt_ttl_hours: 24,
            runner_register_token_ttl_hours: 24,
            oidc: Default::default(),
        },
        runner: RunnerConfig::default(),
        pipeline: isolated_pipeline_config(),
        standalone: Default::default(),
        plugin_index: Default::default(),
        storage: Default::default(),
        logging: Default::default(),
        marketplace_url: String::new(),
        crypto: Default::default(),
    }
}

async fn test_app() -> (Router, exec::DbPool) {
    let pool = common::test_db(4).await;

    // Platform admin.
    exec::execute(&pool,
        "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, is_super_admin, is_active)
         VALUES (?, ?, 'hash', ?, 1, 1, 1)",
        &[ADMIN_ID.into(), "boss".into(), "boss".into()],
    )
    .await
    .expect("seed admin");

    // Regular platform user (not admin).
    exec::execute(&pool,
        "INSERT INTO users (id, username, password_hash, display_name, is_platform_admin, is_super_admin, is_active)
         VALUES (?, ?, 'hash', ?, 0, 0, 1)",
        &[MEMBER_ID.into(), "dev".into(), "dev".into()],
    )
    .await
    .expect("seed member");

    // Runner with matching label.
    exec::execute(
        &pool,
        "INSERT INTO runners (id, name, register_token, labels, status, max_concurrent_jobs)
         VALUES (?, 'r1', 'tok', '[\"linux-x64\"]', 'online', 2)",
        &[RUNNER_ID.into()],
    )
    .await
    .expect("seed runner");

    let state = AppState {
        pool: pool.clone(),
        config: test_config(),
        log_broadcast: LogBroadcaster::new(),
        oidc: manager::state::no_oidc(),
        crypto: manager::state::test_keyring(pool.clone(), &test_config()),
    };
    (Router::new().nest("/api/v1", api::router(state)), pool)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn admin_jwt() -> String {
    TokenManager::new(JWT_SECRET)
        .create_token(ADMIN_ID, Role::Admin, 1)
        .expect("mint admin jwt")
}

fn member_jwt() -> String {
    TokenManager::new(JWT_SECRET)
        .create_token(MEMBER_ID, Role::User, 0)
        .expect("mint member jwt")
}

fn runner_jwt() -> String {
    TokenManager::new(JWT_SECRET)
        .create_token(RUNNER_ID, Role::Runner, 1)
        .expect("mint runner jwt")
}

async fn read_body(response: axum::response::Response) -> serde_json::Value {
    let body = response
        .into_body()
        .collect()
        .await
        .expect("read body")
        .to_bytes();
    serde_json::from_slice(&body).expect("json body")
}

async fn request_restart(app: &Router, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/runners/{RUNNER_ID}/restart"))
                .header(AUTHORIZATION, bearer(token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, read_body(resp).await)
}

async fn heartbeat(app: &Router) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/runners/heartbeat")
                .header(AUTHORIZATION, bearer(&runner_jwt()))
                .header("Content-Type", "application/json")
                .body(Body::from(r#"{"status":"online"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "heartbeat succeeds");
    read_body(resp).await
}

async fn poll(app: &Router) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/runners/poll")
                .header(AUTHORIZATION, bearer(&runner_jwt()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "poll succeeds");
    read_body(resp).await
}

#[tokio::test]
async fn restart_requires_platform_admin() {
    let (app, _pool) = test_app().await;

    let (status, _) = request_restart(&app, &member_jwt()).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "non-admin restart is rejected"
    );

    // Admin path is accepted (flag is set).
    let (status, body) = request_restart(&app, &admin_jwt()).await;
    assert_eq!(status, StatusCode::OK, "admin restart succeeds");
    assert_eq!(body["data"]["restart_requested"], true);
}

#[tokio::test]
async fn heartbeat_serves_restart_once_then_clears() {
    let (app, pool) = test_app().await;

    // No pending restart → heartbeat reports restart=false.
    let body = heartbeat(&app).await;
    assert_eq!(body["data"]["restart"], false);

    // Request restart → flag set in DB.
    let (status, _) = request_restart(&app, &admin_jwt()).await;
    assert_eq!(status, StatusCode::OK);
    let flag: i64 = exec::fetch_optional(
        &pool,
        "SELECT restart_requested FROM runners WHERE id = ?",
        &[RUNNER_ID.into()],
    )
    .await
    .unwrap()
    .expect("read flag")
    .i64(0);
    assert_eq!(flag, 1, "flag persisted after restart request");

    // First heartbeat serves the command and clears it.
    let body = heartbeat(&app).await;
    assert_eq!(
        body["data"]["restart"], true,
        "first heartbeat serves restart"
    );
    let flag: i64 = exec::fetch_optional(
        &pool,
        "SELECT restart_requested FROM runners WHERE id = ?",
        &[RUNNER_ID.into()],
    )
    .await
    .unwrap()
    .expect("read flag")
    .i64(0);
    assert_eq!(flag, 0, "flag cleared after being served");

    // Second heartbeat → no longer restarting.
    let body = heartbeat(&app).await;
    assert_eq!(
        body["data"]["restart"], false,
        "second heartbeat has no restart"
    );
}

#[tokio::test]
async fn restart_refused_while_running_jobs() {
    let (app, pool) = test_app().await;

    // Seed a running job on this runner.
    exec::execute(
        &pool,
        "INSERT INTO pipelines (id, name, trigger_type, runner_labels, input_defs, is_active)
         VALUES ('p1', 'restart-block', 'manual', '[\"linux-x64\"]', '[]', 1)",
        &[],
    )
    .await
    .expect("seed pipeline");

    exec::execute(
        &pool,
        "INSERT INTO jobs (id, pipeline_id, runner_id, status)
         VALUES ('job-1', 'p1', ?, 'running')",
        &[RUNNER_ID.into()],
    )
    .await
    .expect("seed running job");

    let (status, body) = request_restart(&app, &admin_jwt()).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "restart blocked while running"
    );
    assert!(
        body["message"].as_str().unwrap_or("").contains("running"),
        "conflict message names running jobs: {body}"
    );

    // No flag was set.
    let flag: i64 = exec::fetch_optional(
        &pool,
        "SELECT restart_requested FROM runners WHERE id = ?",
        &[RUNNER_ID.into()],
    )
    .await
    .unwrap()
    .expect("read flag")
    .i64(0);
    assert_eq!(flag, 0, "flag must not be set when restart is refused");
}

#[tokio::test]
async fn poll_is_blocked_while_restart_pending() {
    let (app, _pool) = test_app().await;

    // Request restart (no running jobs → accepted).
    let (status, _) = request_restart(&app, &admin_jwt()).await;
    assert_eq!(status, StatusCode::OK);

    // Poll must return no task while the flag is set.
    let body = poll(&app).await;
    assert!(
        body["data"]["job_id"].is_null(),
        "dispatch blocked while restart pending: {body}"
    );
}
