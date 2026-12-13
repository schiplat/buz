//! Rule-based failure cause extraction.
//!
//! A failed job can carry megabytes of log text; what a person or a coding
//! agent needs is a few lines: which step failed, and the lines that explain
//! why. Everything here is derived from data already stored — no model, no
//! external call, nothing that can hallucinate. When no line looks like an
//! error, the summary says so instead of inventing one.

use serde::{Deserialize, Serialize};

/// One thing that explains a failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailureCause {
    /// Step order the evidence came from, or -1 for prepare/global output.
    pub step_order: i64,
    /// Step name when the snapshot (or log banner) names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    /// One-line verdict, e.g. "shell step exited with 2".
    pub headline: String,
    /// The lines that explain it, already trimmed and length-capped.
    pub evidence: Vec<String>,
    /// Line number within the evidence's step (1-based), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// What a failed job gets: a headline plus at most [`MAX_CAUSES`] causes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FailureSummary {
    pub headline: String,
    pub causes: Vec<FailureCause>,
}

/// Keep the stored summary small enough to inline in a list row.
pub const MAX_CAUSES: usize = 3;
/// Evidence lines kept per cause.
pub const MAX_EVIDENCE: usize = 3;
/// Longest evidence line kept, in characters.
pub const MAX_LINE_CHARS: usize = 320;

/// Marker lines the Runner's step logger writes around a failure.
const LOG_ERROR_BANNER: &str = "==> ERROR";
const LOG_TIMEOUT_BANNER: &str = "==> TIMEOUT [";
const LOG_STEP_RESULT: &str = "==> STEP RESULT";

const SIGNALS: &[&str] = &[
    "error:",
    "error[",
    "fatal:",
    "fatal error",
    "panic:",
    "panicked at",
    "exception",
    "traceback (most recent call last)",
    "caused by:",
    "failed to ",
    "failure:",
    "cannot ",
    "could not ",
    "not found",
    "no such file or directory",
    "permission denied",
    "command not found",
    "is not recognized",
    "exit code",
    "exited with",
    "segmentation fault",
    "out of memory",
    "denied",
    "timed out",
    "timeout",
];

/// A step's log as stored (`step_order`, concatenated content).
#[derive(Debug, Clone)]
pub struct StepLog {
    pub step_order: i64,
    pub content: String,
}

/// Build the summary for a job that ended in `failed`/`timeout`.
///
/// `step_statuses` is the job row's JSON array (entries with `step_order`,
/// `status`, optional `name`); `logs` are the job's chunks. Returns `None` when
/// nothing failed and no error evidence exists — a cancelled job, for instance.
pub fn summarize(
    status: &str,
    step_statuses: &serde_json::Value,
    logs: &[StepLog],
) -> Option<FailureSummary> {
    if !matches!(status, "failed" | "timeout") {
        return None;
    }

    let failed_steps: Vec<(i64, Option<String>)> = step_statuses
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|s| matches!(s["status"].as_str(), Some("failed") | Some("timeout")))
                .map(|s| {
                    (
                        s["step_order"].as_i64().unwrap_or(-1),
                        s["name"].as_str().map(str::to_string),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let mut causes: Vec<FailureCause> = Vec::new();
    for log in logs {
        if causes.len() >= MAX_CAUSES {
            break;
        }
        if let Some(cause) = cause_from_log(log, &failed_steps) {
            causes.push(cause);
        }
    }

    // A failed step with no recognisable banner is still the cause: name the
    // step so the reader is not left with "failed" and nothing else.
    for (order, name) in &failed_steps {
        if causes.len() >= MAX_CAUSES {
            break;
        }
        if causes.iter().any(|c| c.step_order == *order) {
            continue;
        }
        causes.push(FailureCause {
            step_order: *order,
            step_name: name.clone(),
            headline: if status == "timeout" {
                "step timed out".into()
            } else {
                "step failed".into()
            },
            evidence: Vec::new(),
            line: None,
        });
    }

    if causes.is_empty() {
        return None;
    }
    // The Runner reports a job's own status with step_order = null, so a
    // prepare-stage failure has no entry in `step_statuses`; keep the global
    // cause first when it is the only evidence.
    let headline = headline_for(status, &causes);
    Some(FailureSummary { headline, causes })
}

fn headline_for(status: &str, causes: &[FailureCause]) -> String {
    let first = &causes[0];
    let where_ = match (&first.step_name, first.step_order >= 0) {
        (Some(name), _) => name.clone(),
        (None, true) => format!("step {}", first.step_order + 1),
        (None, false) => "the prepare stage".to_string(),
    };
    if status == "timeout" {
        return format!("Timed out in {where_}");
    }
    match causes.len() {
        1 => format!("{where_}: {}", first.headline),
        n => format!("{where_}: {} (and {} more)", first.headline, n - 1),
    }
}

/// Pull a cause out of one step's log, if it carries failure evidence.
fn cause_from_log(log: &StepLog, failed_steps: &[(i64, Option<String>)]) -> Option<FailureCause> {
    let mut name = failed_steps
        .iter()
        .find(|(order, _)| *order == log.step_order)
        .and_then(|(_, name)| name.clone());
    let mut headline: Option<String> = None;
    let mut evidence: Vec<String> = Vec::new();
    let mut line_no: Option<u32> = None;

    for (index, raw) in log.content.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }

        // `step 'build' failed (exit 101)` — the Runner's structured verdict.
        if let Some(rest) = trimmed.strip_prefix("step '") {
            if let Some((step_name, verdict)) = rest.split_once("' failed") {
                let verdict = verdict.trim(); // "(exit 101)"
                name = Some(step_name.to_string());
                headline = Some(if verdict.is_empty() {
                    "failed".to_string()
                } else {
                    format!("failed {verdict}")
                });
                line_no.get_or_insert(index as u32 + 1);
                continue;
            }
        }
        if trimmed.starts_with(LOG_TIMEOUT_BANNER) {
            headline = Some(trimmed.to_string());
            line_no.get_or_insert(index as u32 + 1);
            continue;
        }
        // The `hint` line under the verdict explains why in words.
        if let Some(hint) = trimmed.strip_prefix("hint") {
            let hint = hint.trim_start_matches(|c: char| c.is_whitespace() || c == ':');
            if !hint.is_empty() && evidence.len() < MAX_EVIDENCE {
                evidence.push(clip(hint));
            }
            continue;
        }
        if trimmed.starts_with(LOG_ERROR_BANNER) || trimmed.starts_with(LOG_STEP_RESULT) {
            continue;
        }
        if evidence.len() < MAX_EVIDENCE && looks_like_error(trimmed) {
            evidence.push(clip(trimmed));
            line_no.get_or_insert(index as u32 + 1);
        }
    }

    if headline.is_none() && evidence.is_empty() {
        return None;
    }

    Some(FailureCause {
        step_order: log.step_order,
        step_name: name,
        headline: headline.unwrap_or_else(|| "step failed".into()),
        evidence,
        line: line_no,
    })
}

fn looks_like_error(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    // Secret-shaped or ANSI-noise lines are not useful evidence.
    if lower.len() < 4 || lower.contains("***") && lower.len() < 12 {
        return false;
    }
    SIGNALS.iter().any(|signal| lower.contains(signal))
}

fn clip(line: &str) -> String {
    let cleaned = strip_ansi(line);
    if cleaned.chars().count() <= MAX_LINE_CHARS {
        return cleaned;
    }
    let mut clipped: String = cleaned.chars().take(MAX_LINE_CHARS).collect();
    clipped.push('…');
    clipped
}

/// Trim ANSI SGR sequences out of a log line.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_verdict_line_becomes_the_headline_with_the_hint_as_evidence() {
        let logs = vec![StepLog {
            step_order: 1,
            content: "==> STEP 1 (build) running\n\
                      Compiling buz v2.1.19\n\
                      ==> ERROR\n\
                      step 'build' failed (exit 101)\n  \
                      command  cargo build\n  \
                      hint     command not found in the execution environment.\n"
                .into(),
        }];
        let statuses = serde_json::json!([{ "step_order": 1, "status": "failed" }]);
        let summary = summarize("failed", &statuses, &logs).expect("summary");
        assert_eq!(summary.causes.len(), 1);
        let cause = &summary.causes[0];
        assert_eq!(cause.headline, "failed (exit 101)");
        assert_eq!(cause.step_name.as_deref(), Some("build"));
        assert_eq!(
            cause.evidence,
            vec!["command not found in the execution environment."]
        );
        assert_eq!(summary.headline, "build: failed (exit 101)");
    }

    #[test]
    fn global_prepare_failure_is_reported() {
        let logs = vec![StepLog {
            step_order: -1,
            content: "==> ERROR\nfailed to download config bundle: 404 Not Found\n".into(),
        }];
        let summary = summarize("failed", &serde_json::json!([]), &logs).expect("summary");
        assert_eq!(summary.causes[0].step_order, -1);
        assert!(
            summary.headline.starts_with("the prepare stage:"),
            "{}",
            summary.headline
        );
        assert_eq!(
            summary.causes[0].evidence,
            vec!["failed to download config bundle: 404 Not Found"]
        );
    }

    #[test]
    fn failed_step_without_error_lines_still_names_the_step() {
        let statuses =
            serde_json::json!([{ "step_order": 0, "status": "failed", "name": "deploy" }]);
        let summary = summarize(
            "failed",
            &statuses,
            &[StepLog {
                step_order: 0,
                content: "ok\n".into(),
            }],
        )
        .expect("summary");
        assert_eq!(summary.headline, "deploy: step failed");
        assert!(summary.causes[0].evidence.is_empty());
    }

    #[test]
    fn timeout_says_so() {
        let statuses = serde_json::json!([{ "step_order": 2, "status": "timeout" }]);
        let logs = vec![StepLog {
            step_order: 2,
            content: "==> TIMEOUT [300s]\n".into(),
        }];
        let summary = summarize("timeout", &statuses, &logs).expect("summary");
        assert!(
            summary.headline.starts_with("Timed out in step 3"),
            "{}",
            summary.headline
        );
        assert_eq!(summary.causes[0].headline, "==> TIMEOUT [300s]");
    }

    #[test]
    fn cancelled_or_successful_jobs_have_no_cause() {
        assert!(summarize("cancelled", &serde_json::json!([]), &[]).is_none());
        assert!(summarize("success", &serde_json::json!([]), &[]).is_none());
    }

    #[test]
    fn evidence_is_capped_and_ansi_trimmed() {
        let mut content = String::new();
        for i in 0..10 {
            content.push_str(&format!("\u{1b}[31merror: line {i}\u{1b}[0m\n"));
        }
        let statuses = serde_json::json!([{ "step_order": 0, "status": "failed" }]);
        let summary = summarize(
            "failed",
            &statuses,
            &[StepLog {
                step_order: 0,
                content,
            }],
        )
        .expect("summary");
        let cause = &summary.causes[0];
        assert_eq!(cause.evidence.len(), MAX_EVIDENCE);
        assert_eq!(cause.evidence[0], "error: line 0");
    }

    #[test]
    fn long_lines_are_clipped() {
        let content = format!("error: {}\n", "x".repeat(5000));
        let statuses = serde_json::json!([]);
        let summary = summarize(
            "failed",
            &statuses,
            &[StepLog {
                step_order: 0,
                content,
            }],
        )
        .expect("summary");
        assert!(summary.causes[0].evidence[0].chars().count() <= MAX_LINE_CHARS + 1);
    }
}
