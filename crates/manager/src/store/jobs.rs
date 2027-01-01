//! Job state transitions.
//!
//! Transaction-internal cores: the caller opens `BEGIN IMMEDIATE`, these
//! functions do the guarded writes, and the caller handles post-commit
//! fan-out (notify, WebSocket, `wake_all`).
//!
//! Every statement runs on the dual-backend dispatcher (`store::exec`):
//! SQLite-dialect SQL with backend-neutral binds, rows decoded by column name,
//! transactions opened through [`DbPool::begin_immediate`].

use crate::store::exec::{self, DbPool, DbTx, SqlValue};
use uuid::Uuid;

use shared::error::AppError;

/// Current UTC timestamp in SQLite format ("2026-07-27 10:30:00").
pub(crate) fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// A job flipped to `cancelled` inside the caller's transaction.
#[derive(Debug)]
pub struct CancelledJob {
    pub old_status: String,
}

/// Transaction-internal core of job cancellation: flips one non-terminal job
/// (`pending` / `running` / `queued` / `waiting_approval`) to `cancelled`,
/// marks the currently running step cancelled and records the approval
/// outcome for `waiting_approval` jobs. Returns `None` when the job is
/// missing or already terminal, so batch callers can skip instead of fail.
pub(crate) async fn cancel_job_in_tx(
    tx: &mut DbTx<'_>,
    job_id: &str,
    operator_id: &str,
    operator_username: &str,
) -> Result<Option<CancelledJob>, AppError> {
    // Lock before reading: the snapshot rewrite below must not race a
    // concurrent approve/reject promotion. SQLite's writer lock serialises
    // this; Postgres needs the job row lock, otherwise the read can observe
    // `waiting_approval`, wait behind the approver's commit, and overwrite the
    // promoted `approved` outcome with `cancelled`.
    crate::store::locks::lock_job_tx(tx, job_id).await?;
    let current = tx
        .fetch_optional(
            "SELECT status, step_statuses, snapshot FROM jobs WHERE id = ?",
            &[job_id.into()],
        )
        .await?;
    let Some(current) = current else {
        return Ok(None);
    };
    let old_status: String = current.text(0);
    if !matches!(
        old_status.as_str(),
        "pending" | "running" | "queued" | "waiting_approval"
    ) {
        return Ok(None);
    }
    let step_statuses_str: String = current.text(1);
    let mut snapshot: serde_json::Value =
        serde_json::from_str(&current.text(2)).unwrap_or(serde_json::json!({}));

    // If a step is currently "running" in step_statuses, flip it to "cancelled".
    let mut step_statuses: Vec<serde_json::Value> =
        serde_json::from_str(&step_statuses_str).unwrap_or_default();
    for s in &mut step_statuses {
        if s["status"].as_str() == Some("running") {
            s["status"] = serde_json::json!("cancelled");
            s["finished_at"] = serde_json::json!(now_utc());
            break;
        }
    }
    if old_status == "waiting_approval" {
        let received = snapshot
            .get("approval")
            .and_then(|approval| approval.get("received"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        set_snapshot_approval(&mut snapshot, received, Some("cancelled"));
    }

    let result = tx
        .execute(
            "UPDATE jobs SET status = 'cancelled', step_statuses = ?, snapshot = ?,
         cancel_ack_pending = ?,
         end_time = datetime('now'), updated_at = datetime('now')
         WHERE id = ? AND status IN ('pending', 'running', 'queued', 'waiting_approval')",
            &[
                serde_json::to_string(&step_statuses)
                    .unwrap_or_else(|_| "[]".into())
                    .into(),
                serde_json::to_string(&snapshot)
                    .unwrap_or_else(|_| "{}".into())
                    .into(),
                SqlValue::Int(i64::from(old_status == "running")),
                job_id.into(),
            ],
        )
        .await?;

    if result == 0 {
        return Ok(None);
    }
    if old_status == "waiting_approval" {
        tx.execute(
            "INSERT INTO job_approvals (id, job_id, user_id, username, action, comment)
             VALUES (?, ?, ?, ?, 'cancel', '')
             ON CONFLICT DO NOTHING",
            &[
                Uuid::new_v4().to_string().into(),
                job_id.into(),
                operator_id.into(),
                operator_username.into(),
            ],
        )
        .await?;
    }
    Ok(Some(CancelledJob { old_status }))
}

/// Shape the job snapshot's `approval` block for the given outcome.
///
/// Shared by the cancel / approve / reject transaction cores, which all
/// rewrite the same snapshot field.
pub(crate) fn set_snapshot_approval(
    snapshot: &mut serde_json::Value,
    received: i64,
    outcome: Option<&str>,
) {
    let mut approval = serde_json::json!({
        "required": true,
        "received": received,
    });
    if let Some(o) = outcome {
        if let Some(map) = approval.as_object_mut() {
            map.insert("outcome".into(), serde_json::json!(o));
        }
    }
    if let Some(map) = snapshot.as_object_mut() {
        map.insert("approval".into(), approval);
    }
}

/// Approval-gate shaping helpers + the approve/reject transaction cores.
///
/// The caller (api handler) does the HTTP surface; these functions own the
/// `BEGIN IMMEDIATE` scope and the audit row. Post-commit fan-out: the store
/// wakes pollers when a promotion releases a slot; WebSocket status broadcast
/// stays with the caller (needs `AppState`).
use shared::rbac::TeamRole;

fn parse_min_approve_role(snapshot: &serde_json::Value) -> TeamRole {
    snapshot
        .get("protection")
        .and_then(|p| p.get("min_approve_role"))
        .and_then(|v| v.as_str())
        .and_then(TeamRole::parse)
        .unwrap_or(TeamRole::Maintainer)
}

fn protection_require_approvals(snapshot: &serde_json::Value) -> i64 {
    snapshot
        .get("protection")
        .and_then(|p| p.get("require_approvals"))
        .and_then(|v| v.as_i64())
        .unwrap_or(1)
        .max(1)
}

fn protection_forbid_self_approve(snapshot: &serde_json::Value) -> bool {
    snapshot
        .get("protection")
        .and_then(|p| p.get("forbid_self_approve"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Result of a successful approval record.
pub struct ApproveOutcome {
    pub new_status: String,
    pub received: i64,
    pub required: i64,
    pub pipeline_id: String,
    pub pipeline_name: String,
    pub team_id: String,
    /// True when the threshold was met and the job left `waiting_approval`.
    pub promoted: bool,
}

/// Record an approval; promote when threshold met.
///
/// Authorization (min approve role, self-approve ban) runs before any write;
/// the status re-check happens inside the transaction so a concurrent
/// reject/cancel wins. The audit row is best effort after the commit (the
/// approval already committed; a failed insert only logs).
/// Shared gate prologue for approve/reject: load the job+pipeline row,
/// verify it is still waiting for approval, then apply the team-role gate
/// and the self-approve ban. The two paths used to run these ~50 lines as
/// near-identical copies that drifted (approve additionally reads the
/// concurrency columns for its re-check at promotion).
struct ApprovalGate {
    status: String,
    team_id: String,
    pipeline_id: String,
    pipeline_name: String,
    snapshot: serde_json::Value,
    concurrency_group: Option<String>,
    concurrency_mode: String,
    concurrency_max_queue: i64,
}

async fn approval_gate(
    pool: &DbPool,
    auth: &crate::middleware::AuthUser,
    job_id: &str,
) -> Result<ApprovalGate, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT j.status, j.pipeline_id, j.snapshot, j.trigger_user_id, p.team_id, p.name,
                p.concurrency_group, p.concurrency_mode, p.concurrency_max_queue
         FROM jobs j
         JOIN pipelines p ON p.id = j.pipeline_id
         WHERE j.id = ?",
        &[job_id.into()],
    )
    .await?
    .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    let status: String = row.text(0);
    if status != "waiting_approval" {
        return Err(AppError::Conflict(format!(
            "job is not waiting for approval (status={status})"
        )));
    }

    let pipeline_id: String = row.text(1);
    let snapshot_raw: String = row.text(2);
    let trigger_user_id: Option<String> = row.opt_text(3);
    let team_id: String = row.text(4);
    let pipeline_name: String = row.text(5);
    let concurrency_group: Option<String> = row.opt_text(6);
    let concurrency_mode: String = row.text(7);
    let concurrency_max_queue: i64 = row.i64(8);

    let snapshot: serde_json::Value =
        serde_json::from_str(&snapshot_raw).unwrap_or(serde_json::json!({}));
    let min_approve = parse_min_approve_role(&snapshot);
    auth.check_team_role(&team_id, min_approve)?;

    if !auth.is_platform_admin
        && protection_forbid_self_approve(&snapshot)
        && trigger_user_id.as_deref() == Some(auth.id.as_str())
    {
        return Err(AppError::Forbidden(
            "self-approval is forbidden for this environment".into(),
        ));
    }

    Ok(ApprovalGate {
        status,
        team_id,
        pipeline_id,
        pipeline_name,
        snapshot,
        concurrency_group,
        concurrency_mode,
        concurrency_max_queue,
    })
}

pub async fn approve(
    pool: &DbPool,
    auth: &crate::middleware::AuthUser,
    job_id: &str,
    comment: &str,
) -> Result<ApproveOutcome, AppError> {
    let gate = approval_gate(pool, auth, job_id).await?;
    let status = gate.status;
    let team_id = gate.team_id;
    let pipeline_id = gate.pipeline_id;
    let pipeline_name = gate.pipeline_name;
    let mut snapshot = gate.snapshot;
    let concurrency_group = gate.concurrency_group;
    let concurrency_mode = gate.concurrency_mode;
    let concurrency_max_queue = gate.concurrency_max_queue;

    let approval_id = Uuid::new_v4().to_string();
    let mut approval_tx = pool.begin_immediate().await?;
    // Lock order: pipeline, then job. Holding the job row serialises the
    // count-then-promote decision across concurrent approvers on Postgres.
    crate::store::locks::lock_pipeline_tx(&mut approval_tx, &pipeline_id).await?;
    crate::store::locks::lock_job_tx(&mut approval_tx, job_id).await?;
    let current_status = approval_tx
        .fetch_optional("SELECT status FROM jobs WHERE id = ?", &[job_id.into()])
        .await?
        .map(|r| r.text(0));
    if current_status.as_deref() != Some("waiting_approval") {
        approval_tx.rollback().await?;
        return Err(AppError::Conflict(
            "job is no longer waiting for approval".into(),
        ));
    }
    let insert = approval_tx
        .execute(
            "INSERT INTO job_approvals (id, job_id, user_id, username, action, comment)
         VALUES (?, ?, ?, ?, 'approve', ?)",
            &[
                approval_id.as_str().into(),
                job_id.into(),
                auth.id.as_str().into(),
                auth.username.as_str().into(),
                comment.into(),
            ],
        )
        .await;

    if let Err(e) = insert {
        if let sqlx::Error::Database(db) = &e {
            if db.message().contains("UNIQUE") {
                return Err(AppError::Conflict(
                    "you have already approved this job".into(),
                ));
            }
        }
        return Err(e.into());
    }

    let received = approval_tx
        .fetch_optional(
            "SELECT COUNT(*) FROM job_approvals WHERE job_id = ? AND action = 'approve'",
            &[job_id.into()],
        )
        .await?
        .map(|r| r.i64(0))
        .unwrap_or(0);

    let required = protection_require_approvals(&snapshot);
    let mut new_status = status.clone();
    let mut promoted = false;

    if received >= required {
        match super::pipelines::resolve_concurrency_status_in_tx(
            &mut approval_tx,
            &pipeline_id,
            concurrency_group.as_deref(),
            &concurrency_mode,
            concurrency_max_queue,
        )
        .await
        {
            Ok(next) => {
                set_snapshot_approval(&mut snapshot, received, Some("approved"));
                let snapshot_str = serde_json::to_string(&snapshot).unwrap_or_default();
                let affected = approval_tx
                    .execute(
                        "UPDATE jobs SET status = ?, snapshot = ?, updated_at = datetime('now')
                     WHERE id = ? AND status = 'waiting_approval'",
                        &[next.into(), snapshot_str.as_str().into(), job_id.into()],
                    )
                    .await?;
                if affected == 0 {
                    approval_tx.rollback().await?;
                    return Err(AppError::Conflict(
                        "job is no longer waiting for approval".into(),
                    ));
                }
                approval_tx.commit().await?;
                promoted = next != "waiting_approval";
                if next == "pending" {
                    crate::services::poll_events::wake_all();
                }
                new_status = next.to_string();
            }
            Err(AppError::Conflict(msg)) => {
                // Keep waiting_approval; approval is recorded but concurrency blocked.
                set_snapshot_approval(&mut snapshot, received, None);
                let snapshot_str = serde_json::to_string(&snapshot).unwrap_or_default();
                let affected = approval_tx
                    .execute(
                        "UPDATE jobs SET snapshot = ?, updated_at = datetime('now') \
                     WHERE id = ? AND status = 'waiting_approval'",
                        &[snapshot_str.as_str().into(), job_id.into()],
                    )
                    .await?;
                if affected == 0 {
                    approval_tx.rollback().await?;
                    return Err(AppError::Conflict(
                        "job is no longer waiting for approval".into(),
                    ));
                }
                approval_tx.commit().await?;
                tracing::warn!(
                    job_id = %job_id,
                    pipeline = %pipeline_name,
                    error = %msg,
                    "environments: approve recorded but concurrency blocked"
                );
                return Err(AppError::Conflict(msg));
            }
            Err(e) => return Err(e),
        }
    } else {
        set_snapshot_approval(&mut snapshot, received, None);
        let snapshot_str = serde_json::to_string(&snapshot).unwrap_or_default();
        let affected = approval_tx
            .execute(
                "UPDATE jobs SET snapshot = ?, updated_at = datetime('now') \
             WHERE id = ? AND status = 'waiting_approval'",
                &[snapshot_str.as_str().into(), job_id.into()],
            )
            .await?;
        if affected == 0 {
            approval_tx.rollback().await?;
            return Err(AppError::Conflict(
                "job is no longer waiting for approval".into(),
            ));
        }
        approval_tx.commit().await?;
    }

    crate::audit::record(
        pool,
        crate::audit::AuditEvent::from_auth(auth, crate::audit::Action::JobApprove)
            .resource("job", job_id, &pipeline_name)
            .team(Some(team_id.clone()))
            .after(Some(serde_json::json!({
                "received": received,
                "required": required,
                "status": new_status,
            }))),
    )
    .await;

    tracing::info!(
        job_id = %job_id,
        actor = %auth.username,
        received,
        required,
        status = %new_status,
        "environments: approve complete"
    );

    Ok(ApproveOutcome {
        new_status,
        received,
        required,
        pipeline_id,
        pipeline_name,
        team_id,
        promoted,
    })
}

/// Record a rejection: the job goes to `cancelled`, re-reading the snapshot
/// inside the transaction so a concurrent approval is not clobbered. The
/// audit row is best effort after the commit.
pub async fn reject(
    pool: &DbPool,
    auth: &crate::middleware::AuthUser,
    job_id: &str,
    comment: &str,
) -> Result<(), AppError> {
    let gate = approval_gate(pool, auth, job_id).await?;
    let team_id = gate.team_id;
    let pipeline_id = gate.pipeline_id;
    let pipeline_name = gate.pipeline_name;

    let mut reject_tx = pool.begin_immediate().await?;
    // Same lock order as approve: pipeline first, then the job row.
    crate::store::locks::lock_pipeline_tx(&mut reject_tx, &pipeline_id).await?;
    crate::store::locks::lock_job_tx(&mut reject_tx, job_id).await?;
    let current = reject_tx
        .fetch_optional(
            "SELECT status, snapshot FROM jobs WHERE id = ?",
            &[job_id.into()],
        )
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;
    let current_status = current.opt_text(0);
    if current_status.as_deref() != Some("waiting_approval") {
        reject_tx.rollback().await?;
        return Err(AppError::Conflict(
            "job is no longer waiting for approval".into(),
        ));
    }
    // Re-read the snapshot inside the transaction: an approval recorded after
    // our first read must not be clobbered by the reject.
    let mut snapshot: serde_json::Value =
        serde_json::from_str(&current.text(1)).unwrap_or(serde_json::json!({}));
    let received: i64 = snapshot
        .get("approval")
        .and_then(|approval| approval.get("received"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    set_snapshot_approval(&mut snapshot, received, Some("rejected"));
    let snapshot_str = serde_json::to_string(&snapshot).unwrap_or_default();
    let affected = reject_tx
        .execute(
            "UPDATE jobs SET status = 'cancelled', snapshot = ?,
                end_time = datetime('now'), updated_at = datetime('now')
         WHERE id = ? AND status = 'waiting_approval'",
            &[snapshot_str.as_str().into(), job_id.into()],
        )
        .await?;
    if affected == 0 {
        reject_tx.rollback().await?;
        return Err(AppError::Conflict(
            "job is no longer waiting for approval".into(),
        ));
    }

    let approval_id = Uuid::new_v4().to_string();
    let insert = reject_tx
        .execute(
            "INSERT INTO job_approvals (id, job_id, user_id, username, action, comment)
         VALUES (?, ?, ?, ?, 'reject', ?)",
            &[
                approval_id.as_str().into(),
                job_id.into(),
                auth.id.as_str().into(),
                auth.username.as_str().into(),
                comment.into(),
            ],
        )
        .await;
    if let Err(e) = insert {
        if let sqlx::Error::Database(db) = &e {
            if db.message().contains("UNIQUE") {
                reject_tx.rollback().await?;
                return Err(AppError::Conflict(
                    "you have already acted on this job".into(),
                ));
            }
        }
        return Err(e.into());
    }
    reject_tx.commit().await?;
    crate::services::poll_events::wake_all();

    crate::audit::record(
        pool,
        crate::audit::AuditEvent::from_auth(auth, crate::audit::Action::JobReject)
            .resource("job", job_id, &pipeline_name)
            .team(Some(team_id))
            .after(Some(
                serde_json::json!({ "status": "cancelled", "outcome": "rejected" }),
            )),
    )
    .await;

    tracing::info!(
        job_id = %job_id,
        actor = %auth.username,
        "environments: reject complete"
    );

    let _ = pipeline_id;
    Ok(())
}

/// Pipeline id for a job — enough to scope a post-commit status broadcast.
pub async fn job_pipeline_id(pool: &DbPool, job_id: &str) -> Result<String, AppError> {
    exec::fetch_optional(
        pool,
        "SELECT pipeline_id FROM jobs WHERE id = ?",
        &[job_id.into()],
    )
    .await?
    .map(|r| r.text_of("pipeline_id"))
    .ok_or_else(|| AppError::NotFound("job not found".into()))
}

/// Runner status report: one job, one status, optional per-step order.
pub struct RunnerStatusReport {
    pub status: String,
    pub step_order: Option<i32>,
    pub truncated_steps: Vec<i32>,
}

/// Outcome of a runner status report.
pub struct StatusReportOutcome {
    /// False when the report was silently ignored — a terminal state already
    /// won (manual cancel/completion), or the row flipped underneath us.
    pub applied: bool,
    /// True when the reported status itself is terminal.
    pub terminal: bool,
}

/// Transaction-internal core of the Runner status report (`update_status`).
///
/// Invariants, all under one `BEGIN IMMEDIATE`:
/// - only the runner the job was dispatched to may write it;
/// - terminal states win — a manual cancel or a finished job is never
///   overwritten (an ignored report is `Ok(applied=false)`, not an error);
/// - per-step updates upsert into `step_statuses` with started/finished stamps;
/// - a job-level `failed` sweeps any still-running step to `failed` so the UI
///   never hangs;
/// - `truncated_steps` is a union, never an assignment (DAG steps report
///   concurrently; a late per-step report must not erase earlier ones).
///
/// Post-commit fan-out (poller wake, announce) stays with the caller.
pub async fn apply_runner_status(
    pool: &DbPool,
    runner_id: &str,
    job_id: &str,
    report: &RunnerStatusReport,
) -> Result<StatusReportOutcome, AppError> {
    let mut tx = pool.begin_immediate().await?;
    // Serialise with operator cancellation: the terminal-state read below and
    // the step-status update are one decision (SQLite's writer lock does this
    // on the other backend).
    crate::store::locks::lock_job_tx(&mut tx, job_id).await?;
    let row = tx
        .fetch_optional(
            "SELECT status, runner_id FROM jobs WHERE id = ?",
            &[job_id.into()],
        )
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;

    // Runner↔job binding: only the runner poll() dispatched the job to may
    // update it — a leaked runner JWT must not be able to touch other jobs.
    let owner: Option<String> = row.opt_text(1);
    if owner.as_deref() != Some(runner_id) {
        tx.rollback().await?;
        return Err(AppError::Forbidden(
            "job is not assigned to this runner".into(),
        ));
    }

    let current_status: String = row.text(0);

    // Terminal states win — don't let the Runner overwrite a cancellation or completion.
    if matches!(
        current_status.as_str(),
        "cancelled" | "success" | "failed" | "timeout"
    ) {
        tx.rollback().await?;
        return Ok(StatusReportOutcome {
            applied: false,
            terminal: true,
        });
    }

    if let Some(step_order) = report.step_order {
        // Per-step status update
        let row2 = tx
            .fetch_optional(
                "SELECT step_statuses FROM jobs WHERE id = ?",
                &[job_id.into()],
            )
            .await?
            .ok_or_else(|| AppError::NotFound("job not found".into()))?;

        let raw: String = row2.text(0);
        let mut statuses: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap_or_default();
        let now = now_utc();

        // Upsert
        if let Some(existing) = statuses
            .iter_mut()
            .find(|s| s["step_order"].as_i64() == Some(step_order as i64))
        {
            existing["status"] = serde_json::json!(&report.status);
            // Record started_at when a step transitions to "running"
            if report.status == "running" {
                existing["started_at"] = serde_json::json!(now);
            }
            // Record finished_at when a step reaches a terminal state
            if matches!(report.status.as_str(), "success" | "failed" | "cancelled") {
                existing["finished_at"] = serde_json::json!(now);
            }
        } else {
            let mut entry = serde_json::json!({
                "step_order": step_order,
                "status": &report.status,
            });
            if report.status == "running" {
                entry["started_at"] = serde_json::json!(now);
            }
            if matches!(report.status.as_str(), "success" | "failed" | "cancelled") {
                entry["finished_at"] = serde_json::json!(now);
            }
            statuses.push(entry);
        }

        let updated = serde_json::to_string(&statuses).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "UPDATE jobs SET step_statuses = ?, updated_at = datetime('now') WHERE id = ?",
            &[updated.into(), job_id.into()],
        )
        .await?;
    } else {
        // Overall status update
        let now = "datetime('now')";
        let end_expr = if matches!(
            report.status.as_str(),
            "success" | "failed" | "cancelled" | "timeout"
        ) {
            format!("end_time = {now},")
        } else {
            String::new()
        };

        let query = format!(
            "UPDATE jobs SET status = ?, {end_expr} updated_at = {now}, retry_times = retry_times + 1 \
             WHERE id = ? AND status NOT IN ('cancelled', 'success', 'failed', 'timeout')"
        );

        let affected = tx
            .execute(&query, &[report.status.as_str().into(), job_id.into()])
            .await?;

        if affected == 0 {
            tx.rollback().await?;
            return Ok(StatusReportOutcome {
                applied: false,
                terminal: true,
            });
        }

        // Safety net: if the job transitions to a terminal state, mark any
        // step still reported as "running" as "failed" so the UI never hangs.
        if report.status == "failed" {
            let row3 = tx
                .fetch_optional(
                    "SELECT step_statuses FROM jobs WHERE id = ?",
                    &[job_id.into()],
                )
                .await?;
            if let Some(row3) = row3 {
                let raw: String = row3.text(0);
                let mut step_statuses: Vec<serde_json::Value> =
                    serde_json::from_str(&raw).unwrap_or_default();
                let mut changed = false;
                for s in &mut step_statuses {
                    if s.get("status").and_then(|v| v.as_str()) == Some("running") {
                        s["status"] = serde_json::json!("failed");
                        s["finished_at"] = serde_json::json!(now_utc());
                        changed = true;
                    }
                }
                if changed {
                    let updated = serde_json::to_string(&step_statuses).unwrap_or_default();
                    tx.execute(
                        "UPDATE jobs SET step_statuses = ? WHERE id = ?",
                        &[updated.into(), job_id.into()],
                    )
                    .await?;
                }
            }
        }

        // Failure cause, computed once from what is already stored: the step
        // statuses plus the log rows the Runner uploaded before reporting the
        // terminal status. Inside the transaction, so the verdict and the cause
        // cannot disagree; only for a failure — success and cancel carry none.
        if matches!(report.status.as_str(), "failed" | "timeout") {
            if let Some(summary) = failure_summary_in_tx(&mut tx, job_id, &report.status).await? {
                tx.execute(
                    "UPDATE jobs SET failure_summary = ? WHERE id = ?",
                    &[
                        serde_json::to_string(&summary).unwrap_or_default().into(),
                        job_id.into(),
                    ],
                )
                .await?;
            }
        }
    }

    // Truncation is a fact about the job, not about its log rows: persist it so
    // it survives job_log_retention sweeping the marker chunk.
    // Union, never assignment. Read-merge-write is safe here — the surrounding
    // BEGIN IMMEDIATE holds the single SQLite writer.
    if !report.truncated_steps.is_empty() {
        let existing = tx
            .fetch_optional(
                "SELECT truncated_steps FROM jobs WHERE id = ?",
                &[job_id.into()],
            )
            .await?
            .ok_or(sqlx::Error::RowNotFound)?
            .text(0);
        let mut merged: Vec<i32> = serde_json::from_str(&existing).unwrap_or_default();
        merged.extend(report.truncated_steps.iter().copied());
        merged.sort_unstable();
        merged.dedup();
        let encoded = serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "UPDATE jobs SET truncated_steps = ? WHERE id = ?",
            &[encoded.into(), job_id.into()],
        )
        .await?;
    }

    tx.commit().await?;
    let terminal = matches!(
        report.status.as_str(),
        "success" | "failed" | "cancelled" | "timeout"
    );
    if terminal {
        crate::services::poll_events::wake_all();
    }
    Ok(StatusReportOutcome {
        applied: true,
        terminal,
    })
}

/// Everything needed to insert one re-run attempt.
pub struct RerunInsert<'a> {
    pub source_job_id: &'a str,
    pub pipeline_id: &'a str,
    pub pipeline_name: &'a str,
    pub team_id: &'a str,
    /// `waiting_approval` when the environment gate already stopped the job;
    /// otherwise the concurrency decision is re-computed inside the
    /// transaction (the caller's pre-check is only a fast path).
    pub job_status: &'a str,
    /// Concurrency inputs for the authoritative decision inside the write
    /// transaction. Ignored when `job_status` is `waiting_approval`.
    pub concurrency_group: Option<&'a str>,
    pub concurrency_mode: &'a str,
    pub concurrency_max_queue: i64,
    pub trigger_by: &'a str,
    pub trigger_user_id: &'a str,
    /// Sealed `trigger_params` copied verbatim from the source job.
    pub trigger_params_raw: Option<&'a str>,
    pub snapshot_str: &'a str,
    pub debug_unredact: bool,
    pub verbose_logs: bool,
    pub environment_id: Option<&'a str>,
    pub run_number: i64,
    pub run_attempt: i64,
    pub resource_profile: &'a str,
}

/// Result of an inserted re-run attempt.
pub struct RerunOutcome {
    pub job_id: String,
    /// The status actually stored: the in-transaction concurrency decision can
    /// turn the caller's `pending` into `queued`.
    pub status: String,
}

/// Insert a re-run attempt atomically: `is_active` and the concurrency
/// decision are re-checked inside the transaction (closing the check-to-insert
/// race with a concurrent disable or a simultaneous rerun, same as
/// `reserve_job`), and the row plus its audit record land together.
/// Returns the new job id and its stored status. Poller wake happens after
/// commit.
pub async fn insert_rerun(
    pool: &DbPool,
    insert: &RerunInsert<'_>,
    actor: &crate::middleware::AuthUser,
) -> Result<RerunOutcome, AppError> {
    let job_id = Uuid::new_v4().to_string();
    let mut tx = pool.begin_immediate().await?;
    // Same lock as reserve_job: serialises with disable (is_active re-check)
    // and with the concurrency decision below.
    crate::store::locks::lock_pipeline_tx(&mut tx, insert.pipeline_id).await?;
    match tx
        .fetch_optional(
            "SELECT is_active FROM pipelines WHERE id = ?",
            &[insert.pipeline_id.into()],
        )
        .await?
    {
        None => return Err(AppError::NotFound("pipeline not found".into())),
        Some(row) if row.i64(0) == 0 => {
            return Err(AppError::Conflict(
                "pipeline is disabled — enable it before re-running".into(),
            ));
        }
        Some(_) => {}
    }

    // Authoritative concurrency decision (the caller's earlier resolve ran in
    // a different transaction and cannot stop two concurrent reruns).
    let status: &str = if insert.job_status == "waiting_approval" {
        insert.job_status
    } else {
        super::pipelines::resolve_concurrency_status_in_tx(
            &mut tx,
            insert.pipeline_id,
            insert.concurrency_group,
            insert.concurrency_mode,
            insert.concurrency_max_queue,
        )
        .await?
    };

    tx.execute(
        "INSERT INTO jobs (id, pipeline_id, status, trigger_by, trigger_params, snapshot,
                           debug_unredact, verbose_logs, environment_id, trigger_user_id,
                           run_number, run_attempt, resource_profile, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))",
        &[
            job_id.as_str().into(),
            insert.pipeline_id.into(),
            status.into(),
            insert.trigger_by.into(),
            insert.trigger_params_raw.into(),
            insert.snapshot_str.into(),
            SqlValue::Int(i64::from(insert.debug_unredact)),
            SqlValue::Int(i64::from(insert.verbose_logs)),
            insert.environment_id.into(),
            insert.trigger_user_id.into(),
            SqlValue::Int(insert.run_number),
            SqlValue::Int(insert.run_attempt),
            insert.resource_profile.into(),
        ],
    )
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;

    crate::audit::record_in_tx(
        &mut tx,
        crate::audit::AuditEvent::from_auth(actor, crate::audit::Action::JobRerun)
            .resource("job", &job_id, insert.pipeline_name)
            .team(Some(insert.team_id.to_string()))
            .after(Some(serde_json::json!({
                "rerun_of": insert.source_job_id,
                "run_number": insert.run_number,
                "run_attempt": insert.run_attempt,
                "status": status,
            }))),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    crate::services::poll_events::wake_all();
    Ok(RerunOutcome {
        job_id,
        status: status.to_string(),
    })
}

// ── Read paths ──────────────────────────────────────────────────────────────
//
// Team scope / debug filtering arrive pre-built from the handler (that is
// authorization); these functions assemble and run the queries and shape rows.
// They run on the dual-backend dispatcher (`store::exec`).

pub type TeamScope = Option<(String, Vec<String>)>;

/// `ORDER BY`-stable listing of the latest 200 jobs (admin list page).
pub async fn list_jobs(
    pool: &DbPool,
    team_scope: &TeamScope,
    hide_debug: bool,
) -> Result<Vec<serde_json::Value>, AppError> {
    let base = "SELECT j.id, j.pipeline_id, p.name as pipeline_name, j.runner_id,
                j.status, j.trigger_by, j.retry_times,
                j.step_statuses, j.snapshot,
                j.start_time, j.end_time, j.created_at, j.updated_at,
                p.team_id, j.verbose_logs, j.debug_unredact, j.trigger_user_id,
                j.run_number, j.dispatch_reason, j.failure_summary
         FROM jobs j
         JOIN pipelines p ON j.pipeline_id = p.id
         WHERE 1=1";
    let debug_filter = if hide_debug {
        "AND j.debug_unredact = 0"
    } else {
        ""
    };
    let sql = match team_scope {
        None => format!("{base} {debug_filter} ORDER BY j.created_at DESC LIMIT 200"),
        Some((clause, _)) => {
            format!("{base} {clause} {debug_filter} ORDER BY j.created_at DESC LIMIT 200")
        }
    };

    let mut binds: Vec<SqlValue> = Vec::new();
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    let rows = exec::fetch_all(pool, &sql, &binds).await?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let step_statuses: serde_json::Value =
                serde_json::from_str(&r.text_of("step_statuses")).unwrap_or_default();
            let snapshot: serde_json::Value =
                serde_json::from_str(&r.text_of("snapshot")).unwrap_or_default();
            serde_json::json!({
                "id": r.text_of("id"),
                "pipeline_id": r.text_of("pipeline_id"),
                "pipeline_name": r.opt_text_of("pipeline_name"),
                "runner_id": r.opt_text_of("runner_id"),
                "status": r.text_of("status"),
                "trigger_by": r.text_of("trigger_by"),
                "retry_times": r.i64_of("retry_times"),
                "step_statuses": step_statuses,
                "snapshot": snapshot,
                "start_time": r.opt_text_of("start_time"),
                "end_time": r.opt_text_of("end_time"),
                "created_at": r.opt_text_of("created_at"),
                "updated_at": r.opt_text_of("updated_at"),
                "team_id": r.text_of("team_id"),
                "verbose_logs": r.i64_of("verbose_logs") != 0,
                "debug_unredact": r.i64_of("debug_unredact") != 0,
                "trigger_user_id": r.opt_text_of("trigger_user_id"),
                "run_number": r.i64_of("run_number"),
                // Why the last poller skipped this job while pending ('' once
                // claimed). A snapshot of that round, not a live state — the
                // UI must not branch on it.
                "dispatch_reason": r.text_of("dispatch_reason"),
                // One line explaining a failure; null when the job did not fail
                // or no cause was stored. Detail pages carry the full summary.
                "failure_headline": serde_json::from_str::<serde_json::Value>(
                    &r.text_of("failure_summary"),
                )
                .ok()
                .and_then(|s| s["headline"].as_str().map(str::to_string)),
            })
        })
        .collect())
}

/// Dashboard build trend: `(day, status, count)` rows since `cutoff`.
pub async fn trend_rows(
    pool: &DbPool,
    cutoff: &str,
    team_scope: &TeamScope,
    hide_debug: bool,
) -> Result<Vec<(String, String, i64)>, AppError> {
    let debug_filter = if hide_debug {
        "AND j.debug_unredact = 0"
    } else {
        ""
    };
    let sql = match team_scope {
        None => format!(
            "SELECT substr(j.created_at, 1, 10) AS day, j.status, COUNT(*) AS cnt
             FROM jobs j JOIN pipelines p ON j.pipeline_id = p.id
             WHERE j.created_at >= ? {debug_filter}
             GROUP BY substr(j.created_at, 1, 10), j.status"
        ),
        Some((clause, _)) => format!(
            "SELECT substr(j.created_at, 1, 10) AS day, j.status, COUNT(*) AS cnt
             FROM jobs j JOIN pipelines p ON j.pipeline_id = p.id
             WHERE j.created_at >= ? {clause} {debug_filter}
             GROUP BY substr(j.created_at, 1, 10), j.status"
        ),
    };

    let mut binds: Vec<SqlValue> = vec![cutoff.into()];
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    let rows = exec::fetch_all(pool, &sql, &binds).await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.text(0), r.text(1), r.i64(2)))
        .collect())
}

/// Overview build stream: latest `limit` jobs, team- and role-scoped.
pub async fn recent_rows(
    pool: &DbPool,
    limit: i64,
    team_scope: &TeamScope,
    hide_debug: bool,
) -> Result<Vec<serde_json::Value>, AppError> {
    let debug_filter = if hide_debug {
        "AND j.debug_unredact = 0"
    } else {
        ""
    };
    let sql = match team_scope {
        None => format!(
            "SELECT j.id, j.pipeline_id, p.name AS pipeline_name, j.status,
                    j.trigger_by, p.team_id, j.created_at
             FROM jobs j JOIN pipelines p ON j.pipeline_id = p.id
             WHERE 1=1 {debug_filter}
             ORDER BY j.created_at DESC, j.id DESC
             LIMIT ?"
        ),
        Some((clause, _)) => format!(
            "SELECT j.id, j.pipeline_id, p.name AS pipeline_name, j.status,
                    j.trigger_by, p.team_id, j.created_at
             FROM jobs j JOIN pipelines p ON j.pipeline_id = p.id
             WHERE 1=1 {clause} {debug_filter}
             ORDER BY j.created_at DESC, j.id DESC
             LIMIT ?"
        ),
    };

    let mut binds: Vec<SqlValue> = Vec::new();
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    binds.push(SqlValue::Int(limit));
    let rows = exec::fetch_all(pool, &sql, &binds).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.text_of("id"),
                "pipeline_id": r.text_of("pipeline_id"),
                "pipeline_name": r.opt_text_of("pipeline_name"),
                "status": r.text_of("status"),
                "trigger_by": r.text_of("trigger_by"),
                "team_id": r.text_of("team_id"),
                "created_at": r.opt_text_of("created_at"),
            })
        })
        .collect())
}

/// Approval history rows for one job.
pub async fn list_job_approvals(
    pool: &DbPool,
    job_id: &str,
) -> Result<Vec<serde_json::Value>, AppError> {
    let rows = exec::fetch_all(
        pool,
        "SELECT id, user_id, username, action, comment, created_at
         FROM job_approvals
         WHERE job_id = ?
         ORDER BY created_at ASC, id ASC",
        &[job_id.into()],
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.text_of("id"),
                "user_id": r.text_of("user_id"),
                "username": r.text_of("username"),
                "action": r.text_of("action"),
                "comment": r.text_of("comment"),
                "created_at": r.opt_text_of("created_at"),
            })
        })
        .collect())
}

/// A job row joined with its pipeline name — the detail-page payload source.
pub struct JobDetailRow {
    pub id: String,
    pub pipeline_id: String,
    pub pipeline_name: Option<String>,
    pub runner_id: Option<String>,
    pub status: String,
    pub trigger_by: String,
    pub trigger_params: Option<String>,
    pub snapshot_raw: Option<String>,
    pub step_statuses_raw: Option<String>,
    pub retry_times: i64,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub debug_unredact: bool,
    pub verbose_logs: bool,
    pub trigger_user_id: Option<String>,
    pub run_number: i64,
    pub run_attempt: i64,
    pub resource_profile: String,
    pub resource_slots: i64,
    pub resource_spec_raw: String,
    pub sandbox_instance_id: String,
    pub dispatch_reason: String,
    /// JSON [`crate::services::failure_summary::FailureSummary`], written once
    /// when the job reached a failed/timeout terminal state.
    pub failure_summary_raw: Option<String>,
}

/// Fetch one job with pipeline identity (`None` = no such job).
pub async fn job_detail_row(pool: &DbPool, id: &str) -> Result<Option<JobDetailRow>, AppError> {
    let r = exec::fetch_optional(
        pool,
        "SELECT j.id, j.pipeline_id, p.name as pipeline_name, j.runner_id,
                j.status, j.trigger_by, j.trigger_params, j.snapshot, j.step_statuses, j.retry_times,
                j.start_time, j.end_time, j.created_at, j.updated_at, j.debug_unredact, j.verbose_logs,
                j.trigger_user_id, j.run_number, j.run_attempt,
                j.resource_profile, j.resource_slots, j.resource_spec, j.sandbox_instance_id,
                j.dispatch_reason, j.failure_summary
         FROM jobs j
         LEFT JOIN pipelines p ON j.pipeline_id = p.id
         WHERE j.id = ?",
        &[id.into()],
    )
    .await?;
    Ok(r.map(|r| JobDetailRow {
        id: r.text_of("id"),
        pipeline_id: r.text_of("pipeline_id"),
        pipeline_name: r.opt_text_of("pipeline_name"),
        runner_id: r.opt_text_of("runner_id"),
        status: r.text_of("status"),
        trigger_by: r.text_of("trigger_by"),
        trigger_params: r.opt_text_of("trigger_params"),
        snapshot_raw: r.opt_text_of("snapshot"),
        step_statuses_raw: r.opt_text_of("step_statuses"),
        retry_times: r.i64_of("retry_times"),
        start_time: r.opt_text_of("start_time"),
        end_time: r.opt_text_of("end_time"),
        created_at: r.opt_text_of("created_at"),
        updated_at: r.opt_text_of("updated_at"),
        debug_unredact: r.i64_of("debug_unredact") != 0,
        verbose_logs: r.i64_of("verbose_logs") != 0,
        trigger_user_id: r.opt_text_of("trigger_user_id"),
        run_number: r.i64_of("run_number"),
        run_attempt: r.i64_of("run_attempt"),
        resource_profile: r.text_of("resource_profile"),
        resource_slots: r.i64_of("resource_slots"),
        resource_spec_raw: r.text_of("resource_spec"),
        sandbox_instance_id: r.text_of("sandbox_instance_id"),
        dispatch_reason: r.text_of("dispatch_reason"),
        failure_summary_raw: r.opt_text_of("failure_summary"),
    }))
}

/// `(status, pipeline_id, pipeline_name?)` — the audit context for cancel/delete.
pub async fn job_context(
    pool: &DbPool,
    id: &str,
) -> Result<Option<(String, String, Option<String>)>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT j.status, j.pipeline_id, p.name
         FROM jobs j
         LEFT JOIN pipelines p ON p.id = j.pipeline_id
         WHERE j.id = ?",
        &[id.into()],
    )
    .await?;
    Ok(row.map(|r| (r.text(0), r.text(1), r.opt_text(2))))
}

/// Owner-scoped status poll for the Runner.
pub async fn runner_job_status(
    pool: &DbPool,
    runner_id: &str,
    job_id: &str,
) -> Result<Option<String>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT status, runner_id FROM jobs WHERE id = ?",
        &[job_id.into()],
    )
    .await?
    .ok_or_else(|| AppError::NotFound("job not found".into()))?;
    let owner = row.opt_text_of("runner_id");
    if owner.as_deref() != Some(runner_id) {
        return Err(AppError::Forbidden(
            "job is not assigned to this runner".into(),
        ));
    }
    Ok(Some(row.text_of("status")))
}

/// Delete one job row.
pub async fn delete_job(pool: &DbPool, id: &str) -> Result<(), AppError> {
    exec::execute(pool, "DELETE FROM jobs WHERE id = ?", &[id.into()]).await?;
    Ok(())
}

/// Step orders whose streamed output hit the truncation marker
/// (`chunk_index % 10_000 == LOG_STEP_TRUNCATED`). Per-step 10_000-wide
/// windows make the modulo exact; negatives (runner banner) never match.
///
/// Prefers the durable job column (survives job_log_retention sweeping the
/// marker chunk); legacy fallback reads the marker chunk while logs remain.
pub async fn truncated_steps(pool: &DbPool, job_id: &str) -> Vec<i64> {
    let stored = exec::fetch_optional(
        pool,
        "SELECT truncated_steps FROM jobs WHERE id = ?",
        &[job_id.into()],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r.opt_text_of("truncated_steps"));
    if let Some(raw) = stored {
        if let Ok(mut steps) = serde_json::from_str::<Vec<i64>>(&raw) {
            if !steps.is_empty() {
                steps.sort_unstable();
                steps.dedup();
                return steps;
            }
        }
    }

    let mut steps: Vec<i64> = match exec::fetch_all(
        pool,
        "SELECT DISTINCT step_order FROM job_logs
         WHERE job_id = ? AND chunk_index >= 0
           AND chunk_index % 10000 = ?",
        &[job_id.into(), shared::protocol::LOG_STEP_TRUNCATED.into()],
    )
    .await
    {
        Ok(rows) => rows.into_iter().map(|r| r.i64(0)).collect(),
        Err(_) => Vec::new(),
    };
    steps.sort_unstable();
    steps
}

/// Broadcast facts of one job after a committed status change (`None` = the
/// row vanished concurrently).
pub struct StatusBroadcastRow {
    pub pipeline_id: String,
    pub status: String,
    pub step_statuses: String,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub debug_unredact: bool,
}

/// Re-read the committed job row for the WebSocket status payload.
pub async fn status_broadcast_row(
    pool: &DbPool,
    job_id: &str,
) -> Result<Option<StatusBroadcastRow>, AppError> {
    Ok(exec::fetch_optional(
        pool,
        "SELECT pipeline_id, status, step_statuses, start_time, end_time, debug_unredact
         FROM jobs WHERE id = ?",
        &[job_id.into()],
    )
    .await?
    .map(|r| StatusBroadcastRow {
        pipeline_id: r.text_of("pipeline_id"),
        status: r.text_of("status"),
        step_statuses: r.text_of("step_statuses"),
        start_time: r.opt_text_of("start_time"),
        end_time: r.opt_text_of("end_time"),
        debug_unredact: r.i64_of("debug_unredact") != 0,
    }))
}

/// Ids of debug (unredacted) jobs created before `cutoff` — a SQLite datetime
/// modifier such as `-24 hours`.
pub async fn expired_debug_job_ids(pool: &DbPool, cutoff: &str) -> Result<Vec<String>, AppError> {
    // Bounded like the retention sweep's BATCH, but generous: these rows are
    // unredacted plaintext, so a backlog must not sit longer than the 5-min
    // tick — a pathological >2000 backlog catches up next tick instead of
    // turning one sweep into an unbounded scan.
    Ok(exec::fetch_all(
        pool,
        "SELECT id FROM jobs
         WHERE debug_unredact = 1
           AND created_at < datetime('now', ?)
         ORDER BY created_at ASC
         LIMIT 2000",
        &[cutoff.into()],
    )
    .await?
    .into_iter()
    .map(|r| r.text(0))
    .collect())
}

/// Remove one debug job's log chunks and reset its unredacted flag (the job
/// row itself is kept for history/audit).
pub async fn purge_debug_job_logs(pool: &DbPool, job_id: &str) -> Result<(), AppError> {
    exec::execute(
        pool,
        "DELETE FROM job_logs WHERE job_id = ?",
        &[job_id.into()],
    )
    .await?;
    exec::execute(
        pool,
        "UPDATE jobs SET debug_unredact = 0, updated_at = datetime('now') WHERE id = ?",
        &[job_id.into()],
    )
    .await?;
    Ok(())
}

/// Fail a job the Manager itself takes out of `running`/`pending` — its
/// runner went offline, or the claim could not be delivered — and append
/// `log_content` as the job-log chunk saying why. Returns whether the guarded
/// update applied: the job may have finished in the window between the
/// caller's decision and this write, and a finished job must not be marked
/// failed afterwards. Errors propagate (the caller logs them): a swallowed
/// failure would strand the job in `running` until lease expiry.
pub async fn fail_job_with_log(
    pool: &DbPool,
    job_id: &str,
    log_content: &str,
) -> Result<bool, AppError> {
    let affected = exec::execute(
        pool,
        "UPDATE jobs SET status = 'failed', end_time = datetime('now'), updated_at = datetime('now') \
         WHERE id = ? AND status IN ('running', 'pending')",
        &[job_id.into()],
    )
    .await?;
    if affected == 0 {
        return Ok(false);
    }
    let _ = exec::execute(
        pool,
        "INSERT INTO job_logs (id, job_id, chunk_index, step_order, log_content, created_at)
         VALUES (?, ?, -2, -1, ?, datetime('now'))",
        &[
            Uuid::new_v4().to_string().into(),
            job_id.into(),
            log_content.into(),
        ],
    )
    .await;
    Ok(true)
}

/// One job row read for a notification payload.
pub struct NotifyJobRow {
    pub snapshot: String,
    pub trigger_by: String,
    pub pipeline_id: String,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub pipeline_name: Option<String>,
    pub run_number: i64,
    pub failure_summary: Option<String>,
}

/// Notification payload facts of one job (`None` = no such job).
pub async fn notify_job_row(pool: &DbPool, job_id: &str) -> Result<Option<NotifyJobRow>, AppError> {
    Ok(exec::fetch_optional(
        pool,
        "SELECT j.snapshot, j.trigger_by, j.pipeline_id, j.start_time, j.end_time, p.name,
                j.run_number, j.failure_summary
         FROM jobs j
         LEFT JOIN pipelines p ON p.id = j.pipeline_id
         WHERE j.id = ?",
        &[job_id.into()],
    )
    .await?
    .map(|r| NotifyJobRow {
        snapshot: r.text(0),
        trigger_by: r.text(1),
        pipeline_id: r.text(2),
        start_time: r.opt_text(3),
        end_time: r.opt_text(4),
        pipeline_name: r.opt_text(5),
        run_number: r.i64(6),
        failure_summary: r.opt_text(7),
    }))
}

/// Ids of terminal jobs whose logs are past the retention window, oldest
/// first, bounded by `batch`.
pub async fn expired_log_retention_job_ids(
    pool: &DbPool,
    days: i64,
    batch: i64,
) -> Result<Vec<String>, AppError> {
    Ok(exec::fetch_all(
        pool,
        "SELECT id FROM jobs
         WHERE status IN ('success', 'failed', 'cancelled', 'timeout')
           AND debug_unredact = 0
           AND logs_purged = 0
           AND created_at < datetime('now', ?)
         ORDER BY created_at
         LIMIT ?",
        &[format!("-{days} days").into(), SqlValue::Int(batch)],
    )
    .await?
    .into_iter()
    .map(|r| r.text(0))
    .collect())
}

/// Drop one job's log chunks and stamp `logs_purged`, atomically.
pub async fn purge_job_logs(pool: &DbPool, job_id: &str) -> Result<(), AppError> {
    let mut tx = pool
        .begin_immediate()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    tx.execute("DELETE FROM job_logs WHERE job_id = ?", &[job_id.into()])
        .await?;
    tx.execute(
        "UPDATE jobs SET logs_purged = 1 WHERE id = ?",
        &[job_id.into()],
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(())
}

/// `(pipeline_id, pipeline name?)` for cancel-path audit context.
pub async fn job_pipeline_name(
    pool: &DbPool,
    job_id: &str,
) -> Result<Option<(String, Option<String>)>, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT j.pipeline_id, p.name FROM jobs j
         LEFT JOIN pipelines p ON p.id = j.pipeline_id
         WHERE j.id = ?",
        &[job_id.into()],
    )
    .await?;
    Ok(row.map(|r| (r.text(0), r.opt_text(1))))
}

/// Source-job facts for a re-run — gates and snapshot rebuild read these.
pub struct RerunSource {
    pub status: String,
    pub pipeline_id: String,
    pub trigger_params_raw: Option<String>,
    pub snapshot_raw: String,
    pub environment_id: Option<String>,
    pub debug_unredact: bool,
    pub verbose_logs: bool,
    pub run_number: i64,
    pub run_attempt: i64,
    pub resource_profile: String,
    pub team_id: String,
    pub pipeline_name: String,
    pub pipeline_active: bool,
    pub concurrency_group: Option<String>,
    pub concurrency_mode: String,
    pub concurrency_max_queue: i64,
}

/// Fetch the terminal job being re-run, joined with its pipeline's gate state.
pub async fn rerun_source(pool: &DbPool, id: &str) -> Result<RerunSource, AppError> {
    let row = exec::fetch_optional(
        pool,
        "SELECT j.status, j.pipeline_id, j.trigger_params, j.snapshot,
                j.environment_id, j.debug_unredact, j.verbose_logs,
                j.run_number, j.run_attempt, j.resource_profile,
                p.team_id, p.name, p.is_active,
                p.concurrency_group, p.concurrency_mode, p.concurrency_max_queue
         FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
         WHERE j.id = ?",
        &[id.into()],
    )
    .await?
    .ok_or_else(|| AppError::NotFound("job not found".into()))?;
    Ok(RerunSource {
        status: row.text_of("status"),
        pipeline_id: row.text_of("pipeline_id"),
        trigger_params_raw: row.opt_text_of("trigger_params"),
        snapshot_raw: row.text_of("snapshot"),
        environment_id: row.opt_text_of("environment_id"),
        debug_unredact: row.i64_of("debug_unredact") != 0,
        verbose_logs: row.i64_of("verbose_logs") != 0,
        run_number: row.i64_of("run_number"),
        run_attempt: row.i64_of("run_attempt"),
        resource_profile: row.text_of("resource_profile"),
        team_id: row.text_of("team_id"),
        pipeline_name: row.text_of("name"),
        pipeline_active: row.i64_of("is_active") != 0,
        concurrency_group: row.opt_text_of("concurrency_group"),
        concurrency_mode: row.text_of("concurrency_mode"),
        concurrency_max_queue: row.i64_of("concurrency_max_queue"),
    })
}

/// Operator cancellation: the guard update and its audit record land in one
/// `BEGIN IMMEDIATE` (`Err(NotFound)` when the job is missing or already
/// terminal — the transaction is rolled back). Post-commit announce stays
/// with the caller.
pub async fn cancel(
    pool: &DbPool,
    actor: &crate::middleware::AuthUser,
    job_id: &str,
    pipeline_id: &str,
    pipeline_name: Option<&str>,
    team_id: &str,
) -> Result<String, AppError> {
    let mut tx = pool.begin_immediate().await?;
    let Some(cancelled) = cancel_job_in_tx(&mut tx, job_id, &actor.id, &actor.username).await?
    else {
        tx.rollback().await?;
        return Err(AppError::NotFound(
            "job not found or already finished".into(),
        ));
    };
    crate::audit::record_in_tx(
        &mut tx,
        crate::audit::AuditEvent::new(crate::audit::Action::JobCancel, actor)
            .on(crate::audit::Resource::job(
                job_id,
                pipeline_name.unwrap_or(pipeline_id),
            ))
            .team(Some(team_id.to_string()))
            .changes(
                Some(serde_json::json!({ "status": cancelled.old_status })),
                Some(serde_json::json!({ "status": "cancelled" })),
            ),
    )
    .await?;
    tx.commit().await?;
    crate::services::poll_events::wake_all();
    Ok(cancelled.old_status)
}

/// Read one job's step statuses and log rows inside the caller's transaction
/// and let [`crate::services::failure_summary::summarize`] decide the cause.
/// `None` means "no cause worth storing" — the caller simply leaves the column
/// empty and the UI falls back to the first failed step.
async fn failure_summary_in_tx(
    tx: &mut DbTx<'_>,
    job_id: &str,
    status: &str,
) -> Result<Option<crate::services::failure_summary::FailureSummary>, AppError> {
    use crate::services::failure_summary::{self, StepLog};

    let row = tx
        .fetch_optional(
            "SELECT step_statuses FROM jobs WHERE id = ?",
            &[job_id.into()],
        )
        .await?
        .ok_or_else(|| AppError::NotFound("job not found".into()))?;
    let step_statuses: serde_json::Value = row
        .opt_text(0)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    let rows = tx
        .fetch_all(
            "SELECT chunk_index, step_order, log_content, level, created_at
             FROM job_logs WHERE job_id = ?
             ORDER BY step_order, chunk_index",
            &[job_id.into()],
        )
        .await?;
    // Concatenate per step: the summariser reads a step's log as one stream.
    let mut per_step: Vec<StepLog> = Vec::new();
    for chunk in crate::store::logs::log_values(rows) {
        let step_order = chunk["step_order"].as_i64().unwrap_or(0);
        let content = chunk["content"].as_str().unwrap_or("");
        match per_step.iter_mut().find(|s| s.step_order == step_order) {
            Some(existing) => {
                existing.content.push('\n');
                existing.content.push_str(content);
            }
            None => per_step.push(StepLog {
                step_order,
                content: content.to_string(),
            }),
        }
    }

    Ok(failure_summary::summarize(
        status,
        &step_statuses,
        &per_step,
    ))
}

/// Deployment history for one environment, newest first.
///
/// The deploy view's source: every job that targeted the environment, with the
/// facts that answer "what is deployed here, by whom, when, and did it work".
/// The built commit rides the webhook trigger's `GIT_SHA` input, so manual and
/// cron runs simply omit it. Rows are team-scoped by the caller (same clause
/// shape as [`list_jobs`]) so one environment shared by teams shows each
/// caller only the pipelines they may see.
pub async fn environment_deployments(
    pool: &DbPool,
    environment_id: &str,
    team_scope: &TeamScope,
    limit: i64,
) -> Result<Vec<serde_json::Value>, AppError> {
    let base = "SELECT j.id, j.pipeline_id, p.name as pipeline_name, j.status, j.trigger_by,
                j.run_number, j.run_attempt, j.start_time, j.end_time, j.created_at, j.snapshot
         FROM jobs j
         JOIN pipelines p ON j.pipeline_id = p.id
         WHERE j.environment_id = ?";
    let sql = match team_scope {
        None => format!("{base} ORDER BY j.created_at DESC LIMIT {limit}"),
        Some((clause, _)) => format!("{base} {clause} ORDER BY j.created_at DESC LIMIT {limit}"),
    };

    let mut binds: Vec<SqlValue> = vec![environment_id.into()];
    if let Some((_, ids)) = team_scope {
        for id in ids {
            binds.push(id.as_str().into());
        }
    }
    let rows = exec::fetch_all(pool, &sql, &binds).await?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let snapshot: serde_json::Value =
                serde_json::from_str(&r.text_of("snapshot")).unwrap_or_default();
            let inputs = snapshot.get("inputs").cloned().unwrap_or_default();
            let git_sha = inputs
                .get("GIT_SHA")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            serde_json::json!({
                "id": r.text_of("id"),
                "pipeline_id": r.text_of("pipeline_id"),
                "pipeline_name": r.opt_text_of("pipeline_name"),
                "status": r.text_of("status"),
                "trigger_by": r.text_of("trigger_by"),
                "run_number": r.i64_of("run_number"),
                "run_attempt": r.i64_of("run_attempt"),
                "start_time": r.opt_text_of("start_time"),
                "end_time": r.opt_text_of("end_time"),
                "created_at": r.opt_text_of("created_at"),
                // The commit the webhook trigger built; null otherwise.
                "git_sha": git_sha,
            })
        })
        .collect())
}
