//! Shared deadlines. Only callers that observe actual output or a fresh positive
//! engine heartbeat may reset idle time; an HTTP success or a live PID is not one.
use std::time::Duration;

use crate::TurnRole;

pub(crate) const WORKER_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeoutKind {
    Hard,
    Idle,
}

pub(crate) struct TurnDeadline {
    hard: Option<u64>,
    idle: Option<u64>,
    grace: Duration,
    pending: Option<(TimeoutKind, Duration)>,
}

impl TurnDeadline {
    pub(crate) fn new(hard: Option<u64>, idle: Option<u64>, role: TurnRole) -> Self {
        Self {
            hard,
            idle,
            grace: if role == TurnRole::Worker { WORKER_GRACE } else { Duration::ZERO },
            pending: None,
        }
    }

    /// Call after consuming the latest observations, including at the boundary.
    pub(crate) fn expired(&mut self, elapsed: Duration, idle: Duration) -> Option<TimeoutKind> {
        let reason = if self.hard.is_some_and(|s| elapsed >= Duration::from_secs(s)) {
            Some(TimeoutKind::Hard)
        } else if self.idle.is_some_and(|s| idle >= Duration::from_secs(s)) {
            Some(TimeoutKind::Idle)
        } else {
            None
        };
        let Some(reason) = reason else {
            self.pending = None;
            return None;
        };
        let since = match self.pending {
            Some((previous, since)) if previous == reason => since,
            _ => {
                self.pending = Some((reason, elapsed));
                tracing::info!(?reason, elapsed_sec = elapsed.as_secs(), idle_sec = idle.as_secs(),
                    grace_sec = self.grace.as_secs(), "执行到达超时边界，检查最终结果");
                elapsed
            }
        };
        (elapsed.saturating_sub(since) >= self.grace).then_some(reason)
    }

    pub(crate) fn message(&self, reason: TimeoutKind, engine: &str, elapsed: Duration, idle: Duration, steps: usize) -> String {
        let cause = match reason {
            TimeoutKind::Hard => format!("达到最大运行上限 {:.1} 分钟（{} 秒）", self.hard.unwrap_or(0) as f64 / 60.0, self.hard.unwrap_or(0)),
            TimeoutKind::Idle => format!("连续 {:.1} 分钟（{} 秒）无进展或活跃心跳，静默超时", self.idle.unwrap_or(0) as f64 / 60.0, self.idle.unwrap_or(0)),
        };
        format!("{engine} {cause}；已运行 {} 秒，静默 {} 秒，最后观测 {steps} 步（已完成收尾检查）", elapsed.as_secs(), idle.as_secs())
    }
}

/// Ignore non-protocol noise. Stream deltas count even if their text repeats;
/// each delivered event represents new output. Status heartbeats require an
/// explicit active state and cannot be inferred from a subprocess still existing.
pub(crate) fn stream_activity(event: &serde_json::Value, codex: bool) -> bool {
    let kind = event["type"].as_str().unwrap_or("");
    if matches!(kind, "heartbeat" | "status") {
        return event["status"].as_str().or_else(|| event["state"].as_str())
            .is_some_and(|s| matches!(s, "running" | "working"));
    }
    if codex {
        matches!(kind, "thread.started" | "turn.started" | "item.started" | "item.updated" | "item.completed" | "turn.completed")
    } else {
        matches!(kind, "assistant" | "user" | "stream_event" | "tool_progress" | "result")
            || (kind == "system" && event["subtype"].as_str().is_some_and(|s| matches!(s, "init" | "task_started" | "task_progress")))
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::{path::PathBuf, sync::OnceLock};

    pub(crate) fn fixture_binary() -> &'static std::path::Path {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("haro-timeout-fixture-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let source = dir.join("fixture.rs");
            std::fs::write(&source, include_str!("timeout_fixture.rs")).unwrap();
            let binary = dir.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
            let output = std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg("--edition=2024").arg(&source).arg("-o").arg(&binary).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            binary
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sec(n: u64) -> Duration { Duration::from_secs(n) }

    #[test]
    fn active_worker_runs_through_the_night_but_hard_cap_cannot_be_renewed() {
        let mut deadline = TurnDeadline::new(Some(86400), Some(1800), TurnRole::Worker);
        for elapsed in (0..86400).step_by(300) {
            assert_eq!(deadline.expired(sec(elapsed), sec(0)), None);
        }
        assert_eq!(deadline.expired(sec(86400), sec(0)), None);
        assert_eq!(deadline.expired(sec(86409), sec(0)), None);
        assert_eq!(deadline.expired(sec(86410), sec(0)), Some(TimeoutKind::Hard));
    }

    #[test]
    fn unlimited_hard_budget_still_times_out_on_silence() {
        let mut deadline = TurnDeadline::new(None, Some(1800), TurnRole::Worker);
        for hours in 0..100 {
            assert_eq!(deadline.expired(sec(hours * 3600), sec(0)), None);
        }
        assert_eq!(deadline.expired(sec(360000), sec(1800)), None);
        assert_eq!(deadline.expired(sec(360010), sec(1810)), Some(TimeoutKind::Idle));
    }

    #[test]
    fn silence_expires_but_progress_at_boundary_or_in_grace_renews_idle() {
        let mut deadline = TurnDeadline::new(Some(86400), Some(1800), TurnRole::Worker);
        assert_eq!(deadline.expired(sec(1800), sec(0)), None);
        assert_eq!(deadline.expired(sec(3600), sec(1800)), None);
        assert_eq!(deadline.expired(sec(3605), sec(0)), None);
        assert_eq!(deadline.expired(sec(5405), sec(1800)), None);
        assert_eq!(deadline.expired(sec(5415), sec(1810)), Some(TimeoutKind::Idle));
    }

    #[test]
    fn foreground_has_its_own_budget_and_no_worker_grace() {
        let mut deadline = TurnDeadline::new(Some(600), Some(300), TurnRole::Orchestrator);
        assert_eq!(deadline.expired(sec(300), sec(300)), Some(TimeoutKind::Idle));
        assert_eq!(deadline.expired(sec(600), sec(0)), Some(TimeoutKind::Hard));
    }

    #[test]
    fn only_protocol_output_or_explicit_active_heartbeat_renews_stream() {
        for codex in [false, true] {
            assert!(!stream_activity(&serde_json::json!({}), codex));
            assert!(!stream_activity(&serde_json::json!({"type":"status", "status":"idle"}), codex));
            assert!(!stream_activity(&serde_json::json!({"type":"heartbeat"}), codex));
            assert!(stream_activity(&serde_json::json!({"type":"heartbeat", "status":"running"}), codex));
        }
        assert!(stream_activity(&serde_json::json!({"type":"item.updated"}), true));
        assert!(stream_activity(&serde_json::json!({"type":"stream_event"}), false));
    }

    #[test]
    fn errors_distinguish_limits_and_include_observed_steps_and_elapsed() {
        let deadline = TurnDeadline::new(Some(86400), Some(1800), TurnRole::Worker);
        let idle = deadline.message(TimeoutKind::Idle, "test", sec(3798), sec(1800), 106);
        assert!(idle.contains("静默超时") && idle.contains("30.0") && idle.contains("106") && idle.contains("3798"));
        let hard = deadline.message(TimeoutKind::Hard, "test", sec(86410), sec(0), 300);
        assert!(hard.contains("最大运行上限") && hard.contains("1440.0"));
    }
}
