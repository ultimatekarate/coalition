//! Adapter over the `feedback` library's Governor — read-only against
//! the on-disk per-session state owned by the `feedback-hook` binary.
//!
//! # Anti-drift architecture
//!
//! Earlier versions of this adapter held an `Arc<Mutex<Governor>>` on
//! the Coalition server struct and exposed `feedback_record` so the
//! agent could inject pressure impulses. That design was the bug, not
//! the feature: the agent could (and would, especially under context
//! pressure — exactly when it matters most) under-report stalls,
//! over-report progress, or simply forget to call `feedback_record`
//! at all. The Governor would then return cheerful Allow verdicts
//! while the actual session was thrashing. The system was most
//! permissive precisely when the agent had drifted furthest.
//!
//! The fix is structural: remove the agent's ability to write to the
//! Governor entirely. The harness-side `feedback-hook` binary fires
//! on every PreToolUse — it cannot be skipped, lied to, or forgotten
//! — and is the only writer. Coalition's MCP tools become pure
//! readers over the same on-disk state file the hook persists.
//!
//! Concretely:
//!   - `feedback_record` is gone.
//!   - `feedback_evaluate(tool_name)` reads the current session's
//!     snapshot from disk and computes a verdict against it.
//!   - `feedback_status` returns the raw snapshot (channel values,
//!     stress, cost, last call time) for situational awareness.
//!
//! The agent can observe pressure but cannot mutate it. Drift is
//! prevented by construction.
//!
//! # Session discovery
//!
//! Coalition's MCP server is spawned by Claude Code per session, but
//! the protocol does not pass `session_id` down to MCP children. We
//! therefore identify "the current session" as the most-recently
//! modified `*.json` file in the state directory. For a solo
//! developer with one active Claude Code session at a time this is
//! exactly correct. With concurrent sessions on the same machine,
//! the most-recent heuristic still picks whichever session was last
//! active — usually still the right one, occasionally not. A future
//! enhancement could replace this with a fcntl-style lockfile or
//! per-pid signaling, but the current shape is enough to close the
//! loop.

use std::path::{Path, PathBuf};

use feedback::decision::GovernorVerdict;
use feedback::governor::{Governor, PersistedState};

/// Resolve the directory where the hook persists per-session
/// snapshots. Honors `FEEDBACK_STATE_DIR` so tests can isolate; the
/// default mirrors `feedback-hook`'s default exactly so the two
/// always agree about where to look.
fn state_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("FEEDBACK_STATE_DIR") {
        return PathBuf::from(custom);
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".claude").join("feedback-state")
}

/// Find the most-recently modified `*.json` file in the state
/// directory. Returns `None` if the directory does not exist or
/// contains no eligible files. `*.json.tmp` files written by the
/// hook's atomic-rename pattern are filtered out so we never read a
/// half-written snapshot.
fn most_recent_state_file(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let p = e.path();
            p.extension().and_then(|s| s.to_str()) == Some("json")
        })
        .filter_map(|e| {
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, e.path()))
        })
        .max_by_key(|(mtime, _)| *mtime)
        .map(|(_, path)| path)
}

/// Load the current session's persisted state, or `None` if no
/// snapshot exists yet (e.g. very early in a session, before the
/// first PreToolUse has fired). A corrupt or partially-written file
/// is also reported as `None` rather than propagating an error —
/// the caller falls back to a fresh defaults Governor, which is the
/// correct behavior for an empty session.
fn load_current_state() -> Option<PersistedState> {
    let dir = state_dir();
    let path = most_recent_state_file(&dir)?;
    let bytes = std::fs::read(&path).ok()?;
    serde_json::from_slice::<PersistedState>(&bytes).ok()
}

/// Construct a Governor reflecting the current session's pressure
/// state. If no on-disk snapshot exists yet, returns a fresh
/// defaults Governor — equivalent to "session has not yet
/// accumulated any pressure", which is the truthful state.
fn current_governor() -> Governor {
    match load_current_state() {
        Some(state) => Governor::resume_from_defaults(state),
        None => Governor::from_defaults(),
    }
}

/// Read-only evaluation against the harness-recorded session state.
/// Always returns a verdict — no error path, because the worst case
/// (no state file yet) collapses to a fresh-defaults Governor and
/// an Allow verdict.
pub fn evaluate(tool_name: &str) -> GovernorVerdict {
    let governor = current_governor();
    governor.evaluate(tool_name)
}

/// Raw status snapshot for situational awareness. Surfaces the per-
/// channel values, the cumulative cost, and the last call time so
/// the agent can answer "where am I in pressure space" without
/// having to phrase it as "what would happen if I called Foo".
#[derive(Debug, serde::Serialize)]
pub struct FeedbackStatus {
    /// Per-channel pressure values, indexed by `Channel::index`:
    /// [context, latency, error, progress, repetition].
    pub channel_values: Vec<f64>,
    /// Per-channel labels in the same order as `channel_values`.
    pub channel_names: [&'static str; 5],
    /// Cumulative session cost in dollars (standalone metric, not
    /// a pressure channel).
    pub cumulative_cost: f64,
    /// Time of the last recorded tool call, in the Governor's
    /// internal time domain (seconds since the start of this
    /// session, persisted across the hook's process boundary).
    pub last_call_t: f64,
    /// True iff a state file was found on disk. False means this
    /// session has not yet had its first PreToolUse fire — the
    /// returned values are the fresh-defaults baseline.
    pub state_file_present: bool,
}

/// Filename of the append-only block-event log inside the
/// feedback state directory. Mirrors the constant in
/// `feedback-hook`'s binary — both must agree on the location.
const BLOCKS_LOG_FILENAME: &str = "blocks.jsonl";

/// One historical block event as recorded by the harness-side
/// feedback-hook on a non-Allow verdict. The shape mirrors the
/// JSON written by the binary; this struct just gives the agent
/// a typed view for sorting and filtering. New fields added by
/// the writer should be additive — `#[serde(default)]` keeps old
/// log entries readable.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct BlockEvent {
    /// Unix-epoch seconds at which the hook recorded the event.
    #[serde(default)]
    pub ts: f64,
    /// Per-session id (sanitized) the event was recorded for.
    #[serde(default)]
    pub session_id: String,
    /// The tool name the agent was about to call.
    #[serde(default)]
    pub tool_name: String,
    /// `"Modify"` or `"Deny"` — Allow events are not logged.
    #[serde(default)]
    pub decision: String,
    /// Human-readable reason from the verdict.
    #[serde(default)]
    pub reason: String,
    /// Per-channel pressure values at the time of the block.
    #[serde(default)]
    pub channel_values: Vec<f64>,
    /// Cumulative session cost in dollars at the time of the block.
    #[serde(default)]
    pub cumulative_cost: f64,
}

/// Aggregated report returned by `list_blocks`. `total` is the
/// number of events that *matched the filter* before truncation
/// to `limit`, so the agent can tell when there's more history
/// than the current page shows.
#[derive(Debug, serde::Serialize)]
pub struct FeedbackBlocksReport {
    pub blocks: Vec<BlockEvent>,
    pub total: usize,
    pub log_present: bool,
    pub limit: usize,
}

/// Read the historical block-event log, optionally filtered by
/// `since`, returning the most recent `limit` matching events
/// (newest first). Read-only and best-effort: a missing or
/// malformed log degrades to an empty result so introspection
/// never errors out.
pub fn list_blocks(limit: usize, since: Option<f64>) -> FeedbackBlocksReport {
    let log_path = state_dir().join(BLOCKS_LOG_FILENAME);
    if !log_path.exists() {
        return FeedbackBlocksReport {
            blocks: Vec::new(),
            total: 0,
            log_present: false,
            limit,
        };
    }
    let content = std::fs::read_to_string(&log_path).unwrap_or_default();
    let mut events: Vec<BlockEvent> = content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<BlockEvent>(l).ok())
        .filter(|e| match since {
            Some(t) => e.ts >= t,
            None => true,
        })
        .collect();
    let total = events.len();
    // Reverse so the most recent events come first, then truncate
    // to `limit`. We sort by reading order rather than by `ts`
    // because the JSONL is append-only and a later line is always
    // a later event.
    events.reverse();
    events.truncate(limit);
    FeedbackBlocksReport {
        blocks: events,
        total,
        log_present: true,
        limit,
    }
}

/// Read the current session's status. Like `evaluate`, this never
/// errors — a missing state file produces a `state_file_present:
/// false` baseline so the agent gets back a structurally valid
/// answer either way.
///
/// We read `last_call_t` and `cumulative_cost` straight from the
/// persisted snapshot rather than reconstructing a `Governor` for
/// them. The Governor's `current_values()` does need a live
/// instance because pressures are time-decayed against the moment
/// they're queried, but the time-of-last-call is a frozen scalar
/// that lives directly on `PersistedState`.
pub fn status() -> FeedbackStatus {
    let state = load_current_state();
    let state_file_present = state.is_some();
    let (channel_values, cumulative_cost, last_call_t) = match state {
        Some(s) => {
            let last_call_t = s.last_call_t;
            let cumulative_cost = s.cumulative_cost;
            let governor = Governor::resume_from_defaults(s);
            (governor.current_values(), cumulative_cost, last_call_t)
        }
        None => (vec![0.0; 5], 0.0, 0.0),
    };
    FeedbackStatus {
        channel_values,
        channel_names: ["context", "latency", "error", "progress", "repetition"],
        cumulative_cost,
        last_call_t,
        state_file_present,
    }
}

// ── Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use feedback::channels::Channel;
    use feedback::decision::Decision;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// Process-wide serializer for tests that mutate the
    /// `FEEDBACK_STATE_DIR` environment variable. Cargo runs tests
    /// in parallel by default and `std::env::set_var` is global —
    /// without this mutex, two tests racing on the env var each
    /// see the *other* test's tempdir, so writes land in dir A
    /// while reads look in dir B. Result: spurious "should read X"
    /// failures that pass when run single-threaded.
    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    /// RAII handle for an isolated test environment: holds both the
    /// tempdir and the process-wide env-var mutex guard. Dropping
    /// this struct releases both, in reverse declaration order: the
    /// tempdir goes away first, then the mutex unlocks, so the next
    /// test can safely set the env var.
    struct TestEnv {
        dir: tempfile::TempDir,
        _guard: MutexGuard<'static, ()>,
    }

    impl TestEnv {
        fn path(&self) -> &Path {
            self.dir.path()
        }
    }

    /// Acquire the env-var lock, create a fresh tempdir, and point
    /// `FEEDBACK_STATE_DIR` at it. The returned `TestEnv` must stay
    /// in scope for the duration of the test — its Drop releases
    /// the lock.
    fn isolated_dir() -> TestEnv {
        // Poisoned lock is fine: a prior test panicked, but the
        // env var and dir state are transient so we can proceed.
        let guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().expect("tempdir");
        unsafe {
            std::env::set_var("FEEDBACK_STATE_DIR", dir.path());
        }
        TestEnv { dir, _guard: guard }
    }

    fn write_snapshot(dir: &Path, name: &str, gov: &Governor) {
        let snap = gov.snapshot();
        let bytes = serde_json::to_vec_pretty(&snap).expect("serialize");
        std::fs::write(dir.join(name), bytes).expect("write");
    }

    #[test]
    fn evaluate_with_no_state_file_returns_allow() {
        let _dir = isolated_dir();
        let verdict = evaluate("Read");
        assert!(matches!(verdict.decision, Decision::Allow));
        assert!(verdict.snapshot.is_stable);
        assert_eq!(verdict.tool_name, "Read");
    }

    #[test]
    fn status_with_no_state_file_reports_baseline() {
        let _dir = isolated_dir();
        let s = status();
        assert!(!s.state_file_present);
        assert_eq!(s.channel_values.len(), 5);
        for v in &s.channel_values {
            assert_eq!(*v, 0.0);
        }
        assert_eq!(s.cumulative_cost, 0.0);
    }

    #[test]
    fn evaluate_reads_pressure_from_disk() {
        let dir = isolated_dir();
        // Hand-build a Governor with non-trivial error pressure and
        // persist it as if the hook had written it.
        let mut gov = Governor::from_defaults();
        gov.record_impulse(Channel::Error, 3.0);
        write_snapshot(dir.path(), "session-abc.json", &gov);

        let verdict = evaluate("Read");
        // Snapshot should reflect the on-disk pressure, not zero.
        let observed_error = verdict.snapshot.values[Channel::Error.index()];
        assert!(
            observed_error > 2.5,
            "evaluate must see disk-recorded error pressure, got {observed_error}"
        );
    }

    #[test]
    fn status_reads_pressure_from_disk() {
        let dir = isolated_dir();
        let mut gov = Governor::from_defaults();
        gov.record_impulse(Channel::Context, 1500.0);
        gov.record_cost(0.05);
        write_snapshot(dir.path(), "session-xyz.json", &gov);

        let s = status();
        assert!(s.state_file_present);
        assert!(
            s.channel_values[Channel::Context.index()] > 1000.0,
            "status must see disk-recorded context, got {}",
            s.channel_values[Channel::Context.index()]
        );
        assert!(
            (s.cumulative_cost - 0.05).abs() < 1e-9,
            "cumulative cost should round-trip, got {}",
            s.cumulative_cost
        );
    }

    #[test]
    fn most_recent_file_wins_when_multiple_sessions_exist() {
        let dir = isolated_dir();
        // Older session with low pressure.
        let mut old = Governor::from_defaults();
        old.record_impulse(Channel::Context, 100.0);
        write_snapshot(dir.path(), "session-old.json", &old);

        // Sleep enough that mtimes definitely differ on every
        // platform we run on.
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Newer session with very high pressure — this is the one
        // we expect `evaluate` to read.
        let mut new = Governor::from_defaults();
        new.record_impulse(Channel::Context, 9000.0);
        write_snapshot(dir.path(), "session-new.json", &new);

        let s = status();
        let observed = s.channel_values[Channel::Context.index()];
        assert!(
            observed > 8000.0,
            "should read newer session ({observed}), not older one"
        );
    }

    #[test]
    fn corrupt_state_file_falls_back_to_defaults() {
        let dir = isolated_dir();
        std::fs::write(dir.path().join("broken.json"), b"{not valid json").unwrap();
        // Must NOT panic — adapter degrades to fresh defaults so
        // a stale or partial file can never brick `feedback_evaluate`.
        let verdict = evaluate("Read");
        assert!(matches!(verdict.decision, Decision::Allow));
        let s = status();
        // state_file_present is false because deserialize failed,
        // even though the file existed on disk.
        assert!(!s.state_file_present);
    }

    #[test]
    fn tmp_files_are_ignored_so_partial_writes_dont_get_read() {
        let dir = isolated_dir();
        // Simulate the hook mid-write: a real .json plus a sibling
        // .json.tmp from an in-progress atomic rename.
        let mut gov = Governor::from_defaults();
        gov.record_impulse(Channel::Latency, 5.0);
        write_snapshot(dir.path(), "session.json", &gov);
        std::fs::write(dir.path().join("session.json.tmp"), b"junk").unwrap();

        let s = status();
        assert!(s.state_file_present, "the real .json file should be picked");
        assert!(
            s.channel_values[Channel::Latency.index()] > 4.0,
            "should read the real snapshot, not the .tmp"
        );
    }

    #[test]
    fn evaluate_does_not_write_to_disk() {
        let dir = isolated_dir();
        let mut gov = Governor::from_defaults();
        gov.record_impulse(Channel::Context, 100.0);
        write_snapshot(dir.path(), "session.json", &gov);

        let before = std::fs::metadata(dir.path().join("session.json"))
            .unwrap()
            .modified()
            .unwrap();

        // Evaluate three times. Read-only contract: file mtime
        // must not change.
        evaluate("Read");
        evaluate("Bash");
        evaluate("Edit");

        let after = std::fs::metadata(dir.path().join("session.json"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after, "evaluate must not touch the state file");
    }
}
