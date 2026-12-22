use serde::{Deserialize, Serialize};

/// Header carrying the admin password for an authenticated `/raw` request.
pub const RAW_PASSWORD_HEADER: &str = "x-admin-password";

/// Name of the HttpOnly session cookie used by the admin UI.
pub const SESSION_COOKIE: &str = "oxyprobe_session";

pub const MAX_REMOTE_TARGETS: usize = 500;
/// Recent samples mirrored by `/raw` so a parent that polls slower than the
/// child's probe interval still receives every probe round (and so loopback
/// nodes use exactly the same absolute timestamps as their local source).
pub const RAW_HISTORY_POINTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    Http,
    Tcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetState {
    Pending,
    Up,
    Down,
}

/// Full local target status used internally and by the authenticated admin API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetStatus {
    pub id: String,
    pub name: String,
    pub kind: TargetKind,
    pub status: TargetState,
    /// Average of the three successful samples in the latest round.
    pub latency_ms: Option<f64>,
    /// The three per-attempt latencies (ms) behind the average.
    #[serde(default)]
    pub latency_samples_ms: Vec<f64>,
    pub last_checked_at: Option<u64>,
    pub consecutive_failures: u32,
    pub timeout_ms: u64,
    pub last_error: Option<String>,
}

/// Minimal public status exchanged by probes over `/raw` and rendered in the
/// target-centric dashboard. No destination, timeout or credential details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawTarget {
    pub id: String,
    pub name: String,
    pub kind: TargetKind,
    pub status: TargetState,
    pub latency_ms: Option<f64>,
    #[serde(default)]
    pub last_checked_at: Option<u64>,
    /// Latest error for the current status. Failures are represented by a
    /// null `latency_ms` sample; this is the human-readable cause.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Most recent probe rounds with absolute Unix timestamps, oldest first.
    #[serde(default)]
    pub history: Vec<RawPoint>,
}

impl From<&TargetStatus> for RawTarget {
    fn from(status: &TargetStatus) -> Self {
        Self {
            id: status.id.clone(),
            name: status.name.clone(),
            kind: status.kind,
            status: status.status,
            latency_ms: status.latency_ms,
            last_checked_at: status.last_checked_at,
            last_error: status.last_error.clone(),
            history: Vec::new(),
        }
    }
}

/// One probe-round sample in `/raw`. A null `latency_ms` means the round
/// failed; there is deliberately no redundant `ok` flag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawPoint {
    pub at: u64,
    pub latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChildState {
    Pending,
    Ok,
    Error,
}

/// The `/raw` document. A probe only exports its own local targets, so
/// aggregation is never recursive and every node stays independent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawExport {
    pub probe_name: String,
    pub generated_at: u64,
    pub targets: Vec<RawTarget>,
}
