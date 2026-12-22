use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use hyper::StatusCode;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Notify, RwLock};

use crate::config::{
    ChildConfig, Config, DEFAULT_EXPECTED_STATUS, TargetConfig, new_id, save_config,
    validate_child, validate_interval, validate_name, validate_target,
};
use crate::history::{
    HistoryPoint, HistoryStore, HistoryView, NodeView, SourceTargetView, SourceView, TargetView,
    history_points, history_summary, save_history,
};
use crate::model::{
    ChildState, RAW_HISTORY_POINTS, RawExport, RawPoint, RawTarget, TargetKind, TargetState,
    TargetStatus,
};
use crate::probe::ProbeOutcome;
use crate::util::{now_secs, random_hex};

const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_SESSIONS: usize = 256;

/// Active remote target ids plus the points parsed from one child snapshot.
type ChildHistorySnapshot = (BTreeSet<String>, Vec<(String, HistoryPoint)>);

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewTargetInput {
    pub name: String,
    pub kind: TargetKind,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub check_status: Option<bool>,
    #[serde(default)]
    pub expected_status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewChildInput {
    pub name: String,
    #[serde(alias = "url")]
    pub raw_url: String,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateSettingsInput {
    #[serde(default)]
    pub probe_name: Option<String>,
    #[serde(default)]
    pub raw_requires_auth: Option<bool>,
    /// Default interval for targets added later; existing targets keep theirs.
    #[serde(default)]
    pub probe_interval_secs: Option<u64>,
}

/// Full edit form for an existing target. Omitted fields keep their current
/// value, so partial updates (e.g. interval only) remain possible.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateTargetInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<TargetKind>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub interval_secs: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub check_status: Option<bool>,
    #[serde(default)]
    pub expected_status: Option<String>,
}

#[derive(Debug)]
pub enum ChildFetchOutcome {
    Success(RawExport),
    Failure(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminTargetView {
    #[serde(flatten)]
    pub status: TargetStatus,
    /// Only shown in the authenticated admin API, never in `/raw` or history.
    pub destination: String,
    /// Editable destination fields for the admin edit form.
    pub url: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// Per-target probe interval in seconds (default 3600 = 1h).
    pub interval_secs: u64,
    pub check_status: bool,
    pub expected_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminChildView {
    pub id: String,
    pub name: String,
    pub raw_url: String,
    pub has_password: bool,
    pub status: ChildState,
    pub last_attempt_at: Option<u64>,
    pub last_success_at: Option<u64>,
    pub last_error: Option<String>,
    pub probe_name: Option<String>,
    pub generated_at: Option<u64>,
    pub target_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminStateView {
    pub probe_name: String,
    pub bind: String,
    pub http_port: u16,
    pub https_port: u16,
    pub https_enabled: bool,
    pub hsts: bool,
    pub hsts_max_age_secs: u64,
    pub raw_requires_auth: bool,
    pub probe_interval_secs: u64,
    pub child_poll_interval_secs: u64,
    pub timeout_ms: u64,
    pub targets: Vec<AdminTargetView>,
    pub children: Vec<AdminChildView>,
}

#[derive(Debug, Clone)]
pub struct ChildRuntime {
    pub status: ChildState,
    pub last_attempt_at: Option<u64>,
    pub last_success_at: Option<u64>,
    pub last_error: Option<String>,
    pub probe_name: Option<String>,
    pub generated_at: Option<u64>,
    pub targets: Vec<RawTarget>,
}

impl ChildRuntime {
    fn pending() -> Self {
        Self {
            status: ChildState::Pending,
            last_attempt_at: None,
            last_success_at: None,
            last_error: None,
            probe_name: None,
            generated_at: None,
            targets: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct RuntimeState {
    pub targets: HashMap<String, TargetStatus>,
    pub children: HashMap<String, ChildRuntime>,
}

pub struct AppState {
    pub config_path: PathBuf,
    pub history_path: PathBuf,
    pub config: RwLock<Config>,
    pub runtime: RwLock<RuntimeState>,
    pub history: RwLock<HistoryStore>,
    /// Serializes read-modify-write mutations of the config file.
    pub config_write: Mutex<()>,
    /// Serializes history mutations and their sidecar-file writes.
    pub history_write: Mutex<()>,
    pub sessions: StdMutex<HashMap<String, Instant>>,
    /// No redirects: HTTP targets treat 3xx as reachable without following.
    pub probe_client: Client,
    /// Follows a limited number of redirects for child `/raw` endpoints.
    pub raw_client: Client,
    pub notify: Notify,
}

impl AppState {
    pub fn new(
        config_path: PathBuf,
        history_path: PathBuf,
        config: Config,
        history: HistoryStore,
        probe_client: Client,
        raw_client: Client,
    ) -> Self {
        let runtime = runtime_from_config(&config);
        Self {
            config_path,
            history_path,
            config: RwLock::new(config),
            runtime: RwLock::new(runtime),
            history: RwLock::new(history),
            config_write: Mutex::new(()),
            history_write: Mutex::new(()),
            sessions: StdMutex::new(HashMap::new()),
            probe_client,
            raw_client,
            notify: Notify::new(),
        }
    }

    pub async fn verify_admin_password(&self, candidate: &str) -> bool {
        let config = self.config.read().await;
        let stored = config.admin_password.as_bytes();
        let candidate = candidate.as_bytes();
        stored.ct_eq(candidate).into()
    }

    // ---- sessions (in-memory, HttpOnly cookie token) ----------------------

    pub fn create_session(&self) -> String {
        let token = random_hex(32);
        let now = Instant::now();
        let mut sessions = lock_sessions(&self.sessions);
        sessions.retain(|_, expires_at| *expires_at > now);
        if sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, expires_at)| **expires_at)
                .map(|(token, _)| token.clone())
        {
            sessions.remove(&oldest);
        }
        sessions.insert(token.clone(), now + SESSION_TTL);
        token
    }

    pub fn validate_session(&self, token: &str) -> bool {
        let now = Instant::now();
        let mut sessions = lock_sessions(&self.sessions);
        sessions.retain(|_, expires_at| *expires_at > now);
        sessions
            .get(token)
            .is_some_and(|expires_at| *expires_at > now)
    }

    pub fn remove_session(&self, token: &str) {
        lock_sessions(&self.sessions).remove(token);
    }

    // ---- read views -------------------------------------------------------

    pub async fn raw_export(&self) -> RawExport {
        let config = self.config.read().await;
        let runtime = self.runtime.read().await;
        let history = self.history.read().await;
        let targets = config
            .targets
            .iter()
            .map(|target| {
                let status = runtime
                    .targets
                    .get(&target.id)
                    .cloned()
                    .unwrap_or_else(|| pending_status(target));
                let mut raw = RawTarget::from(&status);
                if let Some(series) = history.local.get(&target.id) {
                    raw.history = raw_history_points(series);
                }
                raw
            })
            .collect();
        RawExport {
            probe_name: config.probe_name.clone(),
            generated_at: now_secs(),
            targets,
        }
    }

    /// Target-centric dashboard payload: current status for every node plus
    /// history merged by target (one source series per node).
    pub async fn history_view(
        &self,
        since: Option<u64>,
        limit: Option<usize>,
        points: Option<usize>,
    ) -> HistoryView {
        let generated_at = now_secs();
        let config = self.config.read().await;
        let runtime = self.runtime.read().await;
        let history = self.history.read().await;

        let mut nodes = Vec::with_capacity(config.children.len() + 1);
        nodes.push(NodeView {
            id: "local".to_owned(),
            name: config.probe_name.clone(),
            kind: "local",
            status: ChildState::Ok,
            probe_name: Some(config.probe_name.clone()),
            last_attempt_at: None,
            last_success_at: None,
            last_error: None,
            generated_at: Some(generated_at),
        });
        for child in &config.children {
            let state = runtime
                .children
                .get(&child.id)
                .cloned()
                .unwrap_or_else(ChildRuntime::pending);
            nodes.push(NodeView {
                id: child.id.clone(),
                name: child.name.clone(),
                kind: "child",
                status: state.status,
                probe_name: state.probe_name,
                last_attempt_at: state.last_attempt_at,
                last_success_at: state.last_success_at,
                last_error: state.last_error,
                generated_at: state.generated_at,
            });
        }

        let mut groups: Vec<TargetView> = Vec::new();
        let mut index: HashMap<(TargetKind, String), usize> = HashMap::new();
        let mut push_source = |name: String, kind: TargetKind, source: SourceView| {
            let key = (kind, name.clone());
            let position = *index.entry(key).or_insert_with(|| {
                groups.push(TargetView {
                    name,
                    kind,
                    sources: Vec::new(),
                });
                groups.len() - 1
            });
            groups[position].sources.push(source);
        };

        for target in &config.targets {
            let status = runtime
                .targets
                .get(&target.id)
                .cloned()
                .unwrap_or_else(|| pending_status(target));
            let stored = history.local.get(&target.id);
            let source = SourceView {
                node_id: "local".to_owned(),
                node_name: config.probe_name.clone(),
                stale: false,
                target: SourceTargetView::from(&RawTarget::from(&status)),
                last_error: status.last_error.clone(),
                summary: stored
                    .map(|series| history_summary(series, since))
                    .unwrap_or_else(|| history_summary(&[], since)),
                history: stored
                    .map(|series| history_points(series, since, limit, points))
                    .unwrap_or_default(),
            };
            push_source(target.name.clone(), target.kind, source);
        }

        for child in &config.children {
            let Some(state) = runtime.children.get(&child.id) else {
                continue;
            };
            let stale = state.status == ChildState::Error;
            for target in &state.targets {
                let stored = history
                    .children
                    .get(&child.id)
                    .and_then(|targets| targets.get(&target.id));
                let source = SourceView {
                    node_id: child.id.clone(),
                    node_name: child.name.clone(),
                    stale,
                    target: SourceTargetView::from(target),
                    last_error: target.last_error.clone(),
                    summary: stored
                        .map(|series| history_summary(series, since))
                        .unwrap_or_else(|| history_summary(&[], since)),
                    history: stored
                        .map(|series| history_points(series, since, limit, points))
                        .unwrap_or_default(),
                };
                push_source(target.name.clone(), target.kind, source);
            }
        }

        HistoryView {
            generated_at,
            nodes,
            targets: groups,
        }
    }

    pub async fn admin_state(&self) -> AdminStateView {
        let config = self.config.read().await;
        let runtime = self.runtime.read().await;
        let local = local_targets(&config, &runtime);

        let targets = config
            .targets
            .iter()
            .zip(local)
            .map(|(target, status)| AdminTargetView {
                status,
                destination: target.destination(),
                url: target.url.clone(),
                host: target.host.clone(),
                port: target.port,
                interval_secs: target.interval_secs,
                check_status: target.check_status,
                expected_status: target.expected_status.clone(),
            })
            .collect();

        let children = config
            .children
            .iter()
            .map(|child| {
                let state = runtime
                    .children
                    .get(&child.id)
                    .cloned()
                    .unwrap_or_else(ChildRuntime::pending);
                AdminChildView {
                    id: child.id.clone(),
                    name: child.name.clone(),
                    raw_url: child.raw_url.clone(),
                    has_password: child.password.is_some(),
                    status: state.status,
                    last_attempt_at: state.last_attempt_at,
                    last_success_at: state.last_success_at,
                    last_error: state.last_error,
                    probe_name: state.probe_name,
                    generated_at: state.generated_at,
                    target_count: state.targets.len(),
                }
            })
            .collect();

        AdminStateView {
            probe_name: config.probe_name.clone(),
            bind: config.bind.clone(),
            http_port: config.http_port,
            https_port: config.https_port,
            https_enabled: config.https_enabled(),
            hsts: config.hsts,
            hsts_max_age_secs: config.hsts_max_age_secs,
            raw_requires_auth: config.raw_requires_auth,
            probe_interval_secs: config.probe_interval_secs,
            child_poll_interval_secs: config.child_poll_interval_secs,
            timeout_ms: config.timeout_ms,
            targets,
            children,
        }
    }

    // ---- mutations --------------------------------------------------------

    pub async fn add_target(&self, input: NewTargetInput) -> Result<AdminTargetView, ApiError> {
        let _guard = self.config_write.lock().await;
        let base = self.config.read().await.clone();

        let name = input.name.trim().to_owned();
        let interval_secs = input.interval_secs.unwrap_or(base.probe_interval_secs);
        let timeout_ms = input.timeout_ms.unwrap_or(base.timeout_ms);
        let check_status = input.check_status.unwrap_or(true);
        let expected_status = input
            .expected_status
            .map(|value| value.trim().to_owned())
            .unwrap_or_else(|| DEFAULT_EXPECTED_STATUS.to_owned());
        let (url, host, port) = match input.kind {
            TargetKind::Http => (
                Some(input.url.unwrap_or_default().trim().to_owned()),
                None,
                None,
            ),
            TargetKind::Tcp => (
                None,
                Some(input.host.unwrap_or_default().trim().to_owned()),
                input.port,
            ),
        };
        let id = new_id("t", |candidate| {
            base.targets.iter().any(|target| target.id == candidate)
                || base.children.iter().any(|child| child.id == candidate)
        });
        let target = TargetConfig {
            id: id.clone(),
            name,
            kind: input.kind,
            url,
            host,
            port,
            interval_secs,
            timeout_ms,
            check_status,
            expected_status,
        };
        validate_target(&target)
            .map_err(|err| ApiError::bad_request(format!("目标配置无效：{err}")))?;

        let mut next = base;
        next.targets.push(target.clone());
        save_config(&self.config_path, &next).map_err(ApiError::internal)?;

        let pending = pending_status(&target);
        // Insert runtime state before publishing the config so the scheduler
        // can never observe a target without its runtime entry.
        self.runtime
            .write()
            .await
            .targets
            .insert(id.clone(), pending.clone());
        *self.config.write().await = next;
        drop(_guard);
        self.notify.notify_one();

        Ok(AdminTargetView {
            status: pending,
            destination: target.destination(),
            url: target.url.clone(),
            host: target.host.clone(),
            port: target.port,
            interval_secs: target.interval_secs,
            check_status: target.check_status,
            expected_status: target.expected_status,
        })
    }

    pub async fn delete_target(&self, id: &str) -> Result<(), ApiError> {
        let _guard = self.config_write.lock().await;
        let base = self.config.read().await.clone();
        if !base.targets.iter().any(|target| target.id == id) {
            return Err(ApiError::not_found("监控目标不存在"));
        }
        let mut next = base;
        next.targets.retain(|target| target.id != id);
        save_config(&self.config_path, &next).map_err(ApiError::internal)?;

        *self.config.write().await = next;
        self.runtime.write().await.targets.remove(id);
        drop(_guard);
        self.remove_local_history(id).await;
        self.notify.notify_one();
        Ok(())
    }

    pub async fn add_child(&self, input: NewChildInput) -> Result<AdminChildView, ApiError> {
        let _guard = self.config_write.lock().await;
        let base = self.config.read().await.clone();

        let name = input.name.trim().to_owned();
        let raw_url = input.raw_url.trim().to_owned();
        let password = input.password.filter(|password| !password.is_empty());
        let id = new_id("c", |candidate| {
            base.targets.iter().any(|target| target.id == candidate)
                || base.children.iter().any(|child| child.id == candidate)
        });
        let child = ChildConfig {
            id: id.clone(),
            name,
            raw_url,
            password,
        };
        validate_child(&child)
            .map_err(|err| ApiError::bad_request(format!("子探针配置无效：{err}")))?;

        let mut next = base;
        next.children.push(child.clone());
        save_config(&self.config_path, &next).map_err(ApiError::internal)?;

        self.runtime
            .write()
            .await
            .children
            .insert(id.clone(), ChildRuntime::pending());
        *self.config.write().await = next;
        drop(_guard);
        self.notify.notify_one();

        Ok(AdminChildView {
            id: child.id,
            name: child.name,
            raw_url: child.raw_url,
            has_password: child.password.is_some(),
            status: ChildState::Pending,
            last_attempt_at: None,
            last_success_at: None,
            last_error: None,
            probe_name: None,
            generated_at: None,
            target_count: 0,
        })
    }

    pub async fn delete_child(&self, id: &str) -> Result<(), ApiError> {
        let _guard = self.config_write.lock().await;
        let base = self.config.read().await.clone();
        if !base.children.iter().any(|child| child.id == id) {
            return Err(ApiError::not_found("子探针不存在"));
        }
        let mut next = base;
        next.children.retain(|child| child.id != id);
        save_config(&self.config_path, &next).map_err(ApiError::internal)?;

        *self.config.write().await = next;
        self.runtime.write().await.children.remove(id);
        drop(_guard);
        self.remove_child_history(id).await;
        self.notify.notify_one();
        Ok(())
    }

    pub async fn update_settings(&self, input: UpdateSettingsInput) -> Result<(), ApiError> {
        let _guard = self.config_write.lock().await;
        let mut next = self.config.read().await.clone();
        let mut changed = false;

        if let Some(probe_name) = input.probe_name {
            let trimmed = probe_name.trim();
            validate_name("probe_name（探针名称）", trimmed, 64).map_err(ApiError::bad_request)?;
            next.probe_name = trimmed.to_owned();
            changed = true;
        }
        if let Some(raw_requires_auth) = input.raw_requires_auth {
            next.raw_requires_auth = raw_requires_auth;
            changed = true;
        }
        if let Some(probe_interval_secs) = input.probe_interval_secs {
            validate_interval(
                "probe_interval_secs（新目标的默认探测间隔）",
                probe_interval_secs,
            )
            .map_err(ApiError::bad_request)?;
            next.probe_interval_secs = probe_interval_secs;
            changed = true;
        }
        if !changed {
            return Err(ApiError::bad_request(
                "至少需要提供 probe_name、raw_requires_auth 或 probe_interval_secs",
            ));
        }
        save_config(&self.config_path, &next).map_err(ApiError::internal)?;
        *self.config.write().await = next;
        Ok(())
    }

    /// Edit every configurable field of a target. Persisted immediately; the
    /// scheduler reads intervals straight from config, so no restart is needed.
    /// Changing connectivity settings (kind/destination/timeout/failure limit)
    /// resets runtime state to Pending and triggers an immediate probe, while
    /// history is preserved. Name/interval edits keep the current status.
    pub async fn update_target(
        &self,
        input: UpdateTargetInput,
    ) -> Result<AdminStateView, ApiError> {
        let guard = self.config_write.lock().await;
        let mut next = self.config.read().await.clone();
        let position = next
            .targets
            .iter()
            .position(|target| target.id == input.id)
            .ok_or_else(|| ApiError::not_found("监控目标不存在"))?;
        let existing = next.targets[position].clone();
        let mut target = existing.clone();

        if let Some(name) = input.name {
            target.name = name.trim().to_owned();
        }
        if let Some(kind) = input.kind {
            target.kind = kind;
        }
        let kind_changed = target.kind != existing.kind;
        match target.kind {
            TargetKind::Http => {
                target.host = None;
                target.port = None;
                if let Some(url) = input.url {
                    target.url = Some(url.trim().to_owned());
                } else if kind_changed {
                    target.url = None;
                }
            }
            TargetKind::Tcp => {
                target.url = None;
                if let Some(host) = input.host {
                    target.host = Some(host.trim().to_owned());
                } else if kind_changed {
                    target.host = None;
                }
                if let Some(port) = input.port {
                    target.port = Some(port);
                } else if kind_changed {
                    target.port = None;
                }
            }
        }
        if let Some(interval_secs) = input.interval_secs {
            target.interval_secs = interval_secs;
        }
        if let Some(timeout_ms) = input.timeout_ms {
            target.timeout_ms = timeout_ms;
        }
        if let Some(check_status) = input.check_status {
            target.check_status = check_status;
        }
        if let Some(expected_status) = input.expected_status {
            target.expected_status = expected_status.trim().to_owned();
        }
        validate_target(&target)
            .map_err(|err| ApiError::bad_request(format!("目标配置无效：{err}")))?;

        let connectivity_changed = target.kind != existing.kind
            || target.url != existing.url
            || target.host != existing.host
            || target.port != existing.port
            || target.timeout_ms != existing.timeout_ms
            || target.check_status != existing.check_status
            || target.expected_status != existing.expected_status;
        let changed = connectivity_changed
            || target.name != existing.name
            || target.interval_secs != existing.interval_secs;
        if changed {
            next.targets[position] = target.clone();
            save_config(&self.config_path, &next).map_err(ApiError::internal)?;

            let mut runtime = self.runtime.write().await;
            if connectivity_changed {
                runtime
                    .targets
                    .insert(target.id.clone(), pending_status(&target));
            } else if let Some(status) = runtime.targets.get_mut(&target.id) {
                status.name = target.name.clone();
                status.kind = target.kind;
                status.timeout_ms = target.timeout_ms;
            }
            *self.config.write().await = next;
        }
        drop(guard);
        if changed {
            self.notify.notify_one();
        }
        Ok(self.admin_state().await)
    }

    // ---- scheduler result application ------------------------------------

    /// Apply a mutation to the history store and persist it when it changed.
    /// The write lock is held across the sidecar write so concurrent probe
    /// tasks cannot overwrite each other's samples.
    async fn update_history(&self, update: impl FnOnce(&mut HistoryStore) -> bool + Send) {
        let _guard = self.history_write.lock().await;
        let mut history = self.history.write().await;
        if update(&mut history)
            && let Err(err) = save_history(&self.history_path, &history)
        {
            eprintln!("[oxyprobe] 保存历史记录失败：{err}");
        }
    }

    async fn remove_local_history(&self, target_id: &str) {
        let target_id = target_id.to_owned();
        self.update_history(move |history| history.remove_local(&target_id))
            .await;
    }

    async fn remove_child_history(&self, child_id: &str) {
        let child_id = child_id.to_owned();
        self.update_history(move |history| history.remove_child(&child_id))
            .await;
    }

    pub async fn apply_target_outcome(
        &self,
        id: &str,
        probed: &TargetConfig,
        outcome: ProbeOutcome,
    ) {
        let target = {
            let config = self.config.read().await;
            let Some(target) = config.targets.iter().find(|target| target.id == id) else {
                return; // deleted while the probe was in flight
            };
            // Ignore a result from an old connectivity/config generation: the
            // admin may have edited the target while this probe was in flight.
            if target.kind != probed.kind
                || target.url != probed.url
                || target.host != probed.host
                || target.port != probed.port
                || target.timeout_ms != probed.timeout_ms
                || target.check_status != probed.check_status
                || target.expected_status != probed.expected_status
            {
                return;
            }
            target.clone()
        };
        let checked_at = now_secs();
        let point;
        {
            let mut runtime = self.runtime.write().await;
            let entry = runtime
                .targets
                .entry(id.to_owned())
                .or_insert_with(|| pending_status(&target));

            point = match outcome {
                ProbeOutcome::Success {
                    average_ms,
                    samples_ms,
                } => {
                    entry.status = TargetState::Up;
                    entry.latency_ms = Some(average_ms);
                    entry.latency_samples_ms = samples_ms;
                    entry.consecutive_failures = 0;
                    entry.last_error = None;
                    HistoryPoint::success(checked_at, average_ms)
                }
                ProbeOutcome::Failure { error } => {
                    // A failed round only marks the target down. It is never
                    // suspended: the scheduler keeps its normal interval and
                    // simply waits for the next round.
                    entry.status = TargetState::Down;
                    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                    entry.latency_ms = None;
                    entry.latency_samples_ms.clear();
                    entry.last_error = Some(error);
                    HistoryPoint::failure(checked_at)
                }
            };
            entry.last_checked_at = Some(checked_at);
        }
        self.update_history(move |history| history.record_local(id, point))
            .await;
    }

    pub async fn apply_child_outcome(&self, id: &str, outcome: ChildFetchOutcome) {
        let exists = {
            let config = self.config.read().await;
            config.children.iter().any(|child| child.id == id)
        };
        if !exists {
            return; // deleted while the fetch was in flight
        }
        let checked_at = now_secs();
        let mut snapshot: Option<ChildHistorySnapshot> = None;
        {
            let mut runtime = self.runtime.write().await;
            let entry = runtime
                .children
                .entry(id.to_owned())
                .or_insert_with(ChildRuntime::pending);
            entry.last_attempt_at = Some(checked_at);
            match outcome {
                ChildFetchOutcome::Success(export) => {
                    entry.status = ChildState::Ok;
                    entry.last_success_at = Some(checked_at);
                    entry.last_error = None;
                    entry.probe_name = Some(export.probe_name);
                    entry.generated_at = Some(export.generated_at);
                    entry.targets = export.targets;

                    let mut active = BTreeSet::new();
                    let mut points = Vec::new();
                    for target in &entry.targets {
                        active.insert(target.id.clone());
                        // Prefer the child's own recent probe samples so rounds
                        // missed between parent polls are still synchronized by
                        // their absolute timestamps. Older children that do not
                        // export `history` fall back to the current snapshot.
                        let mut target_points: Vec<HistoryPoint> = target
                            .history
                            .iter()
                            .map(|point| HistoryPoint {
                                at: point.at,
                                latency_ms: point
                                    .latency_ms
                                    .filter(|ms| ms.is_finite() && *ms >= 0.0),
                            })
                            .collect();
                        if let Some(at) = target.last_checked_at {
                            let current = match (target.status, target.latency_ms) {
                                (TargetState::Pending, _) => None,
                                (TargetState::Up, Some(latency_ms)) => {
                                    Some(HistoryPoint::success(at, latency_ms))
                                }
                                _ => Some(HistoryPoint::failure(at)),
                            };
                            if let Some(point) = current {
                                target_points.push(point);
                            }
                        }
                        target_points.sort_by_key(|point| point.at);
                        points.extend(
                            target_points
                                .into_iter()
                                .map(|point| (target.id.clone(), point)),
                        );
                    }
                    snapshot = Some((active, points));
                }
                ChildFetchOutcome::Failure(error) => {
                    entry.status = ChildState::Error;
                    entry.last_error = Some(error);
                    // Keep the last successful snapshot for reference; the UI
                    // marks it as stale while the child is unreachable.
                }
            }
        }
        if let Some((active, points)) = snapshot {
            self.update_history(move |history| history.record_child_snapshot(id, &active, points))
                .await;
        }
    }
}

fn lock_sessions(
    sessions: &StdMutex<HashMap<String, Instant>>,
) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
    sessions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn raw_history_points(series: &[HistoryPoint]) -> Vec<RawPoint> {
    let skip = series.len().saturating_sub(RAW_HISTORY_POINTS);
    series[skip..]
        .iter()
        .map(|point| RawPoint {
            at: point.at,
            latency_ms: point.latency_ms,
        })
        .collect()
}

fn pending_status(target: &TargetConfig) -> TargetStatus {
    TargetStatus {
        id: target.id.clone(),
        name: target.name.clone(),
        kind: target.kind,
        status: TargetState::Pending,
        latency_ms: None,
        latency_samples_ms: Vec::new(),
        last_checked_at: None,
        consecutive_failures: 0,
        timeout_ms: target.timeout_ms,
        last_error: None,
    }
}

fn runtime_from_config(config: &Config) -> RuntimeState {
    let targets = config
        .targets
        .iter()
        .map(|target| (target.id.clone(), pending_status(target)))
        .collect();
    let children = config
        .children
        .iter()
        .map(|child| (child.id.clone(), ChildRuntime::pending()))
        .collect();
    RuntimeState { targets, children }
}

fn local_targets(config: &Config, runtime: &RuntimeState) -> Vec<TargetStatus> {
    config
        .targets
        .iter()
        .map(|target| {
            runtime
                .targets
                .get(&target.id)
                .cloned()
                .unwrap_or_else(|| pending_status(target))
        })
        .collect()
}
