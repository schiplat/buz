use chrono::Utc;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tokio::sync::broadcast;

const REPLAY_CAPACITY: usize = 256;
/// Sinks nobody subscribes to (headless jobs: cron/webhook triggers with no
/// viewer) are swept after this idle window — the 256-chunk replay history of
/// every terminal job would otherwise accumulate until the retention purge.
/// A late viewer REST-loads the tail; the sink only serves the live stream.
const SINK_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// How often the hot write paths check for sweepable sinks.
const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// A single log entry with step metadata for per-step grouping on the frontend.
#[derive(Clone)]
pub struct LogEntry {
    pub step_order: i32,
    pub content: String,
    /// Chunk severity (lowercase, e.g. `"error"`); `None` = legacy chunk.
    pub level: Option<String>,
    /// RFC3339 UTC timestamp so Job Detail can render `[HH:MM:SS]`.
    pub created_at: String,
}

impl LogEntry {
    pub fn new(step_order: i32, level: Option<&str>, content: impl Into<String>) -> Self {
        Self {
            step_order,
            level: level.map(str::to_string),
            content: content.into(),
            created_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }

    pub fn to_json_string(&self) -> String {
        serde_json::json!({
            "step_order": self.step_order,
            "content": self.content,
            "level": self.level,
            "created_at": self.created_at,
        })
        .to_string()
    }
}

/// One per-job sink that retains recent chunks so late WebSocket
/// subscribers see messages that arrived before they connected.
struct JobSink {
    tx: broadcast::Sender<String>,
    history: std::collections::VecDeque<String>,
    /// Last write — the idle-sweep clock (sweeps remove sinks with no
    /// subscribers that have been silent past [`SINK_IDLE_TTL`]).
    last_activity: Instant,
}

/// Broadcasts log chunks and job-status updates to connected WebSocket clients.
#[derive(Clone)]
pub struct LogBroadcaster {
    sinks: Arc<RwLock<HashMap<String, JobSink>>>,
    pipeline_sinks: Arc<RwLock<HashMap<String, JobSink>>>,
    /// Shared by clones (Mutex is not Clone): every broadcaster handle
    /// participates in the same sweep clock.
    last_sweep: Arc<Mutex<Instant>>,
}

impl Default for LogBroadcaster {
    fn default() -> Self {
        Self::new()
    }
}

impl LogBroadcaster {
    pub fn new() -> Self {
        Self {
            sinks: Arc::new(RwLock::new(HashMap::new())),
            pipeline_sinks: Arc::new(RwLock::new(HashMap::new())),
            last_sweep: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Get or create a JobSink — ensures history is retained even before any WS
    /// client connects. Also lazily sweeps sinks nobody subscribes to and that
    /// have been idle past [`SINK_IDLE_TTL`] (checked every [`SWEEP_INTERVAL`]
    /// on these already-hot write paths, so headless jobs cannot leak sinks).
    fn get_or_create(map: &Arc<RwLock<HashMap<String, JobSink>>>, key: &str) {
        let mut m = map.write().unwrap();
        m.entry(key.to_string()).or_insert_with(|| {
            let (tx, _) = broadcast::channel(REPLAY_CAPACITY);
            JobSink {
                tx,
                history: std::collections::VecDeque::with_capacity(REPLAY_CAPACITY),
                last_activity: Instant::now(),
            }
        });
    }

    /// Remove sinks with zero subscribers whose last write is older than
    /// [`SINK_IDLE_TTL`]. A viewer connecting right after a sweep gets an
    /// empty WS replay — they REST-load the log tail, the sink is only the
    /// live channel.
    fn sweep_idle_sinks(&self) {
        let now = Instant::now();
        let sweep = |map: &Arc<RwLock<HashMap<String, JobSink>>>| {
            let mut m = map.write().unwrap();
            m.retain(|_, sink| {
                sink.tx.receiver_count() > 0
                    || now.duration_since(sink.last_activity) < SINK_IDLE_TTL
            });
        };
        sweep(&self.sinks);
        sweep(&self.pipeline_sinks);
        *self.last_sweep.lock().unwrap() = now;
    }

    /// Run the idle sweep at most once per [`SWEEP_INTERVAL`] (called on the
    /// hot write paths — no background task needed).
    fn maybe_sweep(&self) {
        if self.last_sweep.lock().unwrap().elapsed() >= SWEEP_INTERVAL {
            self.sweep_idle_sinks();
        }
    }

    /// Subscribe to log chunks for a given job.
    /// Returns a receiver that first drains any buffered history,
    /// then continues receiving live chunks.
    pub fn subscribe(&self, job_id: &str) -> broadcast::Receiver<String> {
        Self::get_or_create(&self.sinks, job_id);
        let map = self.sinks.read().unwrap();
        map.get(job_id).unwrap().tx.subscribe()
    }

    /// Return a snapshot of recent history for replay (call once after subscribe).
    pub fn replay_history(&self, job_id: &str) -> Vec<String> {
        let map = self.sinks.read().unwrap();
        map.get(job_id)
            .map(|s| s.history.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Push a new log entry to all subscribers of the given job.
    /// Lazily creates the sink so history is retained even before any WS client connects.
    pub fn broadcast(&self, job_id: &str, step_order: i32, level: Option<&str>, content: &str) {
        self.maybe_sweep();
        Self::get_or_create(&self.sinks, job_id);
        let mut map = self.sinks.write().unwrap();
        if let Some(sink) = map.get_mut(job_id) {
            sink.last_activity = Instant::now();
            let entry = LogEntry::new(step_order, level, content);
            let json = entry.to_json_string();
            // Keep a bounded history ring for late joiners
            if sink.history.len() >= REPLAY_CAPACITY {
                sink.history.pop_front();
            }
            sink.history.push_back(json.clone());
            // Fan‑out to currently connected clients
            if sink.tx.receiver_count() > 0 {
                let _ = sink.tx.send(json);
            }
        }
    }

    /// Clean up the broadcast channel for a finished job.
    pub fn cleanup(&self, job_id: &str) {
        let mut map = self.sinks.write().unwrap();
        map.remove(job_id);
    }

    /// Subscribe to job-status updates for all jobs in a pipeline.
    pub fn pipeline_subscribe(&self, pipeline_id: &str) -> broadcast::Receiver<String> {
        Self::get_or_create(&self.pipeline_sinks, pipeline_id);
        let map = self.pipeline_sinks.read().unwrap();
        map.get(pipeline_id).unwrap().tx.subscribe()
    }

    /// Return recent status history for a pipeline (call once after subscribe).
    pub fn pipeline_replay(&self, pipeline_id: &str) -> Vec<String> {
        let map = self.pipeline_sinks.read().unwrap();
        map.get(pipeline_id)
            .map(|s| s.history.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Broadcast a job status update to both job-level and pipeline-level subscribers.
    /// Lazily creates sinks so history is retained even before any WS client connects.
    pub fn broadcast_status(&self, job_id: &str, pipeline_id: &str, status_json: &str) {
        self.maybe_sweep();
        // ── Job-level subscribers ──
        Self::get_or_create(&self.sinks, job_id);
        {
            let mut map = self.sinks.write().unwrap();
            if let Some(sink) = map.get_mut(job_id) {
                sink.last_activity = Instant::now();
                let msg = format!(r#"{{"type":"status","data":{}}}"#, status_json);
                if sink.history.len() >= REPLAY_CAPACITY {
                    sink.history.pop_front();
                }
                sink.history.push_back(msg.clone());
                if sink.tx.receiver_count() > 0 {
                    let _ = sink.tx.send(msg);
                }
            }
        }
        // ── Pipeline-level subscribers ──
        Self::get_or_create(&self.pipeline_sinks, pipeline_id);
        {
            let mut map = self.pipeline_sinks.write().unwrap();
            if let Some(sink) = map.get_mut(pipeline_id) {
                sink.last_activity = Instant::now();
                let msg = format!(
                    r#"{{"type":"status","job_id":"{}","data":{}}}"#,
                    job_id, status_json
                );
                if sink.history.len() >= REPLAY_CAPACITY {
                    sink.history.pop_front();
                }
                sink.history.push_back(msg.clone());
                if sink.tx.receiver_count() > 0 {
                    let _ = sink.tx.send(msg);
                }
            }
        }
    }

    /// Clean up the pipeline broadcast channel.
    pub fn pipeline_cleanup(&self, pipeline_id: &str) {
        let mut map = self.pipeline_sinks.write().unwrap();
        map.remove(pipeline_id);
    }

    /// Number of active job-level log sinks (health/observability signal).
    pub fn job_sink_count(&self) -> usize {
        self.sinks.read().unwrap().len()
    }

    /// Number of active pipeline-level status sinks (health/observability signal).
    pub fn pipeline_sink_count(&self) -> usize {
        self.pipeline_sinks.read().unwrap().len()
    }
}

#[cfg(test)]
mod idle_sweep_tests {
    use super::*;

    #[test]
    fn idle_unsubscribed_sink_is_swept_but_subscribed_one_survives() {
        let bc = LogBroadcaster::new();

        // A headless job: chunks written, nobody ever subscribes — and its
        // last write backdated past the TTL.
        bc.broadcast("headless-job", 0, None, "out\n");
        bc.broadcast_status("headless-job", "pipe-1", "{}");
        // A watched job: someone holds a receiver (fresh writes, too).
        let _rx = bc.subscribe("watched-job");
        bc.broadcast("watched-job", 0, None, "out\n");

        let stale = Instant::now() - SINK_IDLE_TTL - std::time::Duration::from_secs(1);
        {
            let mut sinks = bc.sinks.write().unwrap();
            sinks.get_mut("headless-job").unwrap().last_activity = stale;
            sinks.get_mut("watched-job").unwrap().last_activity = stale;
        }
        {
            let mut pipes = bc.pipeline_sinks.write().unwrap();
            pipes.get_mut("pipe-1").unwrap().last_activity = stale;
        }

        // Force the sweep through the hot path (interval backdated first).
        *bc.last_sweep.lock().unwrap() = Instant::now() - SWEEP_INTERVAL;
        bc.broadcast("watched-job", 1, None, "out\n");

        assert_eq!(bc.job_sink_count(), 1, "only the subscribed sink survives");
        assert_eq!(bc.pipeline_sink_count(), 0, "idle pipeline sink swept");

        // A fresh write to the swept job re-creates its sink lazily.
        bc.broadcast("headless-job", 1, None, "more\n");
        assert_eq!(bc.job_sink_count(), 2);
    }

    #[test]
    fn sweep_respects_sweep_interval_without_forcing() {
        let bc = LogBroadcaster::new();
        bc.broadcast("j", 0, None, "x\n");
        // Backdate the sink but leave the sweep interval fresh — the hot path
        // must not sweep yet.
        {
            let mut sinks = bc.sinks.write().unwrap();
            sinks.get_mut("j").unwrap().last_activity =
                Instant::now() - SINK_IDLE_TTL - std::time::Duration::from_secs(1);
        }
        bc.broadcast("j", 1, None, "y\n");
        assert_eq!(
            bc.job_sink_count(),
            1,
            "no sweep before the interval elapses"
        );
    }
}
