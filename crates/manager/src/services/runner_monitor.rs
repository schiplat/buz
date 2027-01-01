use crate::config::RunnerConfig;
use crate::services::log_broadcast::LogBroadcaster;
use crate::store::exec::DbPool;
use std::time::Duration;
use tokio::time;

/// Periodically scan for runners whose last heartbeat is older than
/// `heartbeat_timeout_seconds` and mark them as `offline`, failing their
/// orphaned jobs through the same terminal fan-out as the API paths.
pub fn spawn_monitor(
    pool: DbPool,
    runner_config: RunnerConfig,
    keys: std::sync::Arc<crate::crypto::KeyRing>,
    public_base_url: String,
    broadcast: LogBroadcaster,
) {
    let default_secs = runner_config.heartbeat_timeout_seconds;
    tokio::spawn(async move {
        tracing::info!(
            "Runner monitor started (heartbeat timeout: {default_secs}s, check every 15s)"
        );

        let mut interval = time::interval(Duration::from_secs(15));

        loop {
            interval.tick().await;

            // The threshold is web-editable (Runners page); read it every sweep
            // so a change applies on the next tick without a restart.
            let timeout_secs =
                crate::services::platform_settings::heartbeat_timeout_seconds(&pool, default_secs)
                    .await;

            // Mark stale runners offline atomically, and get the rows that
            // actually flipped (id, name) — one statement instead of the old
            // SELECT + UPDATE pair that could disagree with itself.
            let stale_rows =
                match crate::store::runners::retire_stale_runners(&pool, timeout_secs).await {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::error!("Runner monitor query failed: {e}");
                        continue;
                    }
                };

            if stale_rows.is_empty() {
                continue;
            }

            tracing::info!(
                "Runner monitor: marked {} runner(s) as offline",
                stale_rows.len()
            );

            // Log an event for each stale runner
            for (id, name) in &stale_rows {
                crate::store::runners::log_runner_event(
                    &pool,
                    id,
                    "offline",
                    &format!("Heartbeat timeout — runner {name} marked offline"),
                )
                .await;

                // ── Fail any running/pending jobs left behind by this runner ──
                // A failed read here must not strand jobs in "running" forever
                // (they hold lease budget until expiry), so errors are logged,
                // never swallowed.
                let orphaned = match crate::store::runners::orphaned_job_ids(&pool, id).await {
                    Ok(jobs) => jobs,
                    Err(e) => {
                        tracing::error!(
                            "Runner monitor: orphan scan for runner '{name}' failed: {e}"
                        );
                        continue;
                    }
                };

                for job_id in &orphaned {
                    match crate::store::jobs::fail_job_with_log(
                        &pool,
                        job_id,
                        &format!(
                            "==> RUNNER LOST\nRunner '{name}' went offline while executing this job. The job has been marked as failed.\n"
                        ),
                    )
                    .await
                    {
                        Ok(applied) => {
                            if applied {
                                // Same terminal-state fan-out as the API paths:
                                // notify channels + a WS status broadcast, so
                                // watchers see the runner-lost failure live.
                                crate::services::transition::announce_job_status_ctx(
                                    &pool,
                                    keys.clone(),
                                    &public_base_url,
                                    &broadcast,
                                    job_id,
                                    "failed",
                                    true,
                                )
                                .await;
                            }
                        }
                        Err(e) => {
                            tracing::error!(
                                "Runner monitor: failed to fail orphaned job {job_id}: {e}"
                            );
                        }
                    }
                }

                if !orphaned.is_empty() {
                    tracing::warn!(
                        "Runner monitor: failed {} orphaned job(s) left by runner '{name}'",
                        orphaned.len()
                    );
                }
            }
        }
    });
}
