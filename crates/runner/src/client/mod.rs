pub mod heartbeat;
pub mod image_prefetch;
pub mod logs;
pub mod poll;
pub mod register;
pub mod sandbox_client;
pub mod sandbox_snapshot;

use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

use crate::config::Config;

/// The Runner's session credential, shared by the loops that use it.
///
/// The Manager issues the session JWT with `runner_register_token_ttl_hours`
/// (24 h by default), so a long-running Runner outlives it. A 401 is routine:
/// the loops exchange the cached JWT for a fresh one through [`Session::refresh`]
/// and carry on. The refresh is serialized, so the heartbeat and the poll loop
/// cannot register twice or race each other's write.
pub struct Session {
    token: RwLock<String>,
    refreshing: Mutex<()>,
}

impl Session {
    pub fn new(token: String) -> Arc<Self> {
        Arc::new(Self {
            token: RwLock::new(token),
            refreshing: Mutex::new(()),
        })
    }

    /// The current session JWT.
    pub async fn token(&self) -> String {
        self.token.read().await.clone()
    }

    /// Refresh after a 401. `stale` is the token the caller presented: when
    /// another loop already replaced it, nothing happens and the caller simply
    /// retries with the newer one.
    pub async fn refresh(
        &self,
        client: &reqwest::Client,
        config: &Config,
        stale: &str,
    ) -> anyhow::Result<register::RegisterResult> {
        let _refreshing = self.refreshing.lock().await;
        let current = self.token.read().await.clone();
        if current != stale {
            return Ok(register::RegisterResult {
                token: current,
                policy: Default::default(),
            });
        }
        let refreshed = register::refresh_registration(client, config, &current).await?;
        *self.token.write().await = refreshed.token.clone();
        // Keep the cache honest: a restart must present the newest credential it
        // has, and a failure to write is not a reason to stop serving.
        if let Err(error) = register::cache_token(config, &refreshed.token) {
            tracing::warn!(error = %error, "could not persist the refreshed Runner credential");
        }
        Ok(refreshed)
    }
}

/// A runtime call answered 401: the session JWT expired or was revoked.
/// Carried as a typed error so callers can tell it from transport failures
/// (which are retried with backoff) — an expired token is refreshed, a
/// revoked runner must stop.
#[derive(Debug)]
pub struct AuthExpired;

impl std::fmt::Display for AuthExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session credential rejected (401) — expired or revoked")
    }
}

impl std::error::Error for AuthExpired {}

/// Wrap a reqwest error into a user-friendly message.
/// Detects connection errors and produces a readable diagnostic
/// instead of dumping the raw nested `Caused by` stack.
pub fn friendly_reqwest_error(
    err: reqwest::Error,
    center_url: &str,
    operation: &str,
) -> anyhow::Error {
    let msg = format!("{operation}: {err}");

    // reqwest errors expose is_connect() and is_timeout()
    if err.is_connect() {
        anyhow::anyhow!(
            "Cannot reach Buz Manager at {center_url}\n  \
             Make sure buz-manager is running and reachable.\n  \
             Detail: {err}"
        )
    } else if err.is_timeout() {
        anyhow::anyhow!(
            "Connection to {center_url} timed out\n  \
             The Manager may be overloaded or unreachable.\n  \
             Detail: {err}"
        )
    } else {
        anyhow::anyhow!(msg)
    }
}
