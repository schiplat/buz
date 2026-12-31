//! Queue-promotion guard: `promote_queued_job` must only move a job out of
//! `queued`. A job cancelled (or re-statused) in the window between the
//! scheduler's SELECT and the promote UPDATE keeps its status instead of
//! being resurrected to `pending`. The batch variant
//! (`promote_dispatchable_jobs`) elects at most one — the oldest — queued
//! job per pipeline with no active job.

mod common;

use manager::store::exec;
use manager::store::scheduler::{promote_dispatchable_jobs, promote_queued_job};

async fn setup() -> exec::DbPool {
    let pool = common::test_db(4).await;
    exec::execute(
        &pool,
        "INSERT INTO pipelines (id, name) VALUES ('p1', 'demo')",
        &[],
    )
    .await
    .expect("seed pipeline");
    pool
}

async fn seed_job(pool: &exec::DbPool, id: &str, status: &str) {
    seed_job_on(pool, "p1", id, status).await;
}

async fn seed_job_on(pool: &exec::DbPool, pipeline: &str, id: &str, status: &str) {
    exec::execute(
        pool,
        "INSERT INTO jobs (id, pipeline_id, status, trigger_by, snapshot, debug_unredact)
         VALUES (?, ?, ?, 'test', '{}', 0)",
        &[id.into(), pipeline.into(), status.into()],
    )
    .await
    .expect("seed job");
}

async fn job_status(pool: &exec::DbPool, id: &str) -> String {
    exec::fetch_optional(pool, "SELECT status FROM jobs WHERE id = ?", &[id.into()])
        .await
        .expect("load job")
        .expect("row")
        .text(0)
}

#[tokio::test]
async fn queued_job_is_promoted() {
    let pool = setup().await;
    seed_job(&pool, "q1", "queued").await;

    assert!(
        promote_queued_job(&pool, "q1").await.expect("promote"),
        "a queued job promotes"
    );
    assert_eq!(job_status(&pool, "q1").await, "pending");
}

#[tokio::test]
async fn cancelled_job_is_not_resurrected() {
    let pool = setup().await;
    seed_job(&pool, "c1", "cancelled").await;

    assert!(
        !promote_queued_job(&pool, "c1").await.expect("promote"),
        "a cancelled job must not promote"
    );
    assert_eq!(
        job_status(&pool, "c1").await,
        "cancelled",
        "cancel wins over the racing promote"
    );
}

#[tokio::test]
async fn non_queued_statuses_are_untouched() {
    let pool = setup().await;
    for (id, status) in [
        ("p1-job", "pending"),
        ("r1", "running"),
        ("w1", "waiting_approval"),
    ] {
        seed_job(&pool, id, status).await;
        assert!(
            !promote_queued_job(&pool, id).await.expect("promote"),
            "{id} ({status}) must not promote"
        );
        assert_eq!(job_status(&pool, id).await, status, "{id} keeps its status");
    }
}

#[tokio::test]
async fn batch_promotes_oldest_per_pipeline_and_skips_busy_ones() {
    let pool = setup().await;
    // A second pipeline for the multi-pipeline case.
    exec::execute(
        &pool,
        "INSERT INTO pipelines (id, name) VALUES ('p2', 'demo-2')",
        &[],
    )
    .await
    .expect("seed pipeline 2");

    // p1: one running job blocks both of its queued jobs.
    seed_job(&pool, "busy", "running").await;
    seed_job(&pool, "q-old", "queued").await;
    seed_job(&pool, "q-new", "queued").await;
    // p2: only a cancelled job — its queued job promotes.
    seed_job_on(&pool, "p2", "gone", "cancelled").await;
    seed_job_on(&pool, "p2", "solo", "queued").await;

    let promoted = promote_dispatchable_jobs(&pool)
        .await
        .expect("batch promote");
    let mut promoted = promoted;
    promoted.sort();
    assert_eq!(
        promoted,
        vec!["solo".to_string()],
        "one job, from the idle pipeline"
    );

    assert_eq!(job_status(&pool, "solo").await, "pending");
    let expected = [
        ("busy", "running"),
        ("q-old", "queued"),
        ("q-new", "queued"),
        ("gone", "cancelled"),
    ];
    for (id, status) in expected {
        assert_eq!(job_status(&pool, id).await, status, "{id} keeps its status");
    }
}

#[tokio::test]
async fn batch_elects_only_the_oldest_of_several_queued() {
    let pool = setup().await;
    seed_job(&pool, "first", "queued").await;
    seed_job(&pool, "second", "queued").await;
    seed_job(&pool, "third", "queued").await;

    let promoted = promote_dispatchable_jobs(&pool)
        .await
        .expect("batch promote");
    assert_eq!(promoted, vec!["first".to_string()]);
    assert_eq!(job_status(&pool, "first").await, "pending");
    assert_eq!(job_status(&pool, "second").await, "queued");
    assert_eq!(job_status(&pool, "third").await, "queued");
}
