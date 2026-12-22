use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::model::{ChildState, RawTarget, TargetKind};
use crate::util::write_private_bytes;

pub const HISTORY_SCHEMA_VERSION: u32 = 2;
const LEGACY_HISTORY_SCHEMA_VERSION: u32 = 1;

fn default_schema() -> u32 {
    HISTORY_SCHEMA_VERSION
}

/// One sample stored per probe round. `latency_ms == None` means the round
/// failed; this keeps the binary history compact and avoids storing redundant
/// `ok` booleans.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub at: u64,
    #[serde(default)]
    pub latency_ms: Option<f64>,
}

impl HistoryPoint {
    pub fn success(at: u64, latency_ms: f64) -> Self {
        Self {
            at,
            latency_ms: Some(latency_ms),
        }
    }

    pub fn failure(at: u64) -> Self {
        Self {
            at,
            latency_ms: None,
        }
    }
}

/// Public JSON point for charts. A failure is simply `latency_ms: null`; there
/// is no redundant `ok` flag. Only aggregated buckets carry `failures`
/// (omitted when zero), so a bucket that mixes success and failure keeps both
/// its average line and its failure count.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryPointView {
    pub at: u64,
    pub latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "is_zero")]
    pub failures: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl From<&HistoryPoint> for HistoryPointView {
    fn from(point: &HistoryPoint) -> Self {
        Self {
            at: point.at,
            latency_ms: point.latency_ms,
            // Raw failures are represented by `latency_ms: null` alone.
            failures: 0,
        }
    }
}

/// Aggregate statistics over the full `since` window, computed before any
/// chart downsampling so SLA/latency numbers never depend on display density.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistorySummary {
    pub total: usize,
    pub success: usize,
    pub sla: Option<f64>,
    pub avg_ms: Option<f64>,
    pub min_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

impl HistorySummary {
    fn from_series<'a>(points: impl IntoIterator<Item = &'a HistoryPoint>) -> Self {
        let mut total = 0usize;
        let mut success = 0usize;
        let mut sum = 0.0;
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for point in points {
            total += 1;
            if let Some(latency) = point.latency_ms
                && latency.is_finite()
                && latency >= 0.0
            {
                success += 1;
                sum += latency;
                min = min.min(latency);
                max = max.max(latency);
            }
        }
        if success == 0 {
            Self {
                total,
                success,
                sla: (total > 0).then_some(0.0),
                avg_ms: None,
                min_ms: None,
                max_ms: None,
            }
        } else {
            Self {
                total,
                success,
                sla: Some(success as f64 / total as f64 * 100.0),
                avg_ms: Some(sum / success as f64),
                min_ms: Some(min),
                max_ms: Some(max),
            }
        }
    }
}

/// Persisted probe history. `local` is keyed by local target id; `children` is
/// keyed by child id and then by the remote target id reported in `/raw`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryStore {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub local: BTreeMap<String, Vec<HistoryPoint>>,
    #[serde(default)]
    pub children: BTreeMap<String, BTreeMap<String, Vec<HistoryPoint>>>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            schema: HISTORY_SCHEMA_VERSION,
            local: BTreeMap::new(),
            children: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    /// `"local"` or `"child"`.
    pub kind: &'static str,
    pub status: ChildState,
    pub probe_name: Option<String>,
    pub last_attempt_at: Option<u64>,
    pub last_success_at: Option<u64>,
    pub last_error: Option<String>,
    pub generated_at: Option<u64>,
}

/// Target-centric public view: one card per target, with one source (node)
/// series per probe that monitors it.
#[derive(Debug, Clone, Serialize)]
pub struct TargetView {
    pub name: String,
    pub kind: TargetKind,
    pub sources: Vec<SourceView>,
}

/// Minimal target status embedded in a history source. Kept separate from
/// `RawTarget` so `/raw`-only fields (recent history mirror, error string) are
/// never duplicated inside `/api/history`.
#[derive(Debug, Clone, Serialize)]
pub struct SourceTargetView {
    pub id: String,
    pub name: String,
    pub kind: TargetKind,
    pub status: crate::model::TargetState,
    pub latency_ms: Option<f64>,
    pub last_checked_at: Option<u64>,
}

impl From<&RawTarget> for SourceTargetView {
    fn from(target: &RawTarget) -> Self {
        Self {
            id: target.id.clone(),
            name: target.name.clone(),
            kind: target.kind,
            status: target.status,
            latency_ms: target.latency_ms,
            last_checked_at: target.last_checked_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceView {
    pub node_id: String,
    pub node_name: String,
    /// True when the child probe is currently unreachable and this is cached data.
    pub stale: bool,
    pub target: SourceTargetView,
    pub last_error: Option<String>,
    pub summary: HistorySummary,
    pub history: Vec<HistoryPointView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryView {
    pub generated_at: u64,
    pub nodes: Vec<NodeView>,
    pub targets: Vec<TargetView>,
}

/// History lives in a sidecar MessagePack file next to the config:
/// `/path/oxyprobe.json` -> `/path/oxyprobe.history.msgpack`.
pub fn history_path_for(config_path: &Path) -> PathBuf {
    let name = config_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "oxyprobe.json".to_owned());
    let stem = match name.strip_suffix(".json") {
        Some(stem) if !stem.is_empty() => stem,
        Some(_) => "oxyprobe",
        None if name.is_empty() => "oxyprobe",
        None => name.as_str(),
    };
    config_path.with_file_name(format!("{stem}.history.msgpack"))
}

pub fn load_history(path: &Path) -> Result<HistoryStore, String> {
    match fs::read(path) {
        Ok(bytes) => decode_history(&bytes, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let legacy_path = path.with_extension("json");
            match fs::read(&legacy_path) {
                Ok(bytes) => migrate_legacy_history(path, &legacy_path, &bytes),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    Ok(HistoryStore::default())
                }
                Err(err) => Err(format!(
                    "读取旧历史记录 {} 失败：{err}",
                    legacy_path.display()
                )),
            }
        }
        Err(err) => Err(format!("读取历史记录 {} 失败：{err}", path.display())),
    }
}

fn decode_history(bytes: &[u8], path: &Path) -> Result<HistoryStore, String> {
    let mut store: HistoryStore = rmp_serde::from_slice(bytes)
        .map_err(|err| format!("解析历史记录 {} 失败（MessagePack）：{err}", path.display()))?;
    if store.schema != HISTORY_SCHEMA_VERSION {
        return Err(format!(
            "不支持的历史记录 schema 版本 {}（本机支持版本 {HISTORY_SCHEMA_VERSION}）",
            store.schema
        ));
    }
    store.sanitize();
    Ok(store)
}

#[derive(Debug, Deserialize)]
struct LegacyPoint {
    at: u64,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    latency_ms: Option<f64>,
}

impl From<LegacyPoint> for HistoryPoint {
    fn from(point: LegacyPoint) -> Self {
        if point.ok {
            HistoryPoint::success(point.at, point.latency_ms.unwrap_or(f64::NAN))
                .with_valid_latency()
        } else {
            HistoryPoint::failure(point.at)
        }
    }
}

impl HistoryPoint {
    fn with_valid_latency(mut self) -> Self {
        if self
            .latency_ms
            .is_some_and(|latency| !latency.is_finite() || latency < 0.0)
        {
            self.latency_ms = None;
        }
        self
    }
}

#[derive(Debug, Deserialize)]
struct LegacyHistoryStore {
    #[serde(default = "legacy_schema")]
    schema: u32,
    #[serde(default)]
    local: BTreeMap<String, Vec<LegacyPoint>>,
    #[serde(default)]
    children: BTreeMap<String, BTreeMap<String, Vec<LegacyPoint>>>,
}

fn legacy_schema() -> u32 {
    LEGACY_HISTORY_SCHEMA_VERSION
}

fn migrate_legacy_history(
    path: &Path,
    legacy_path: &Path,
    bytes: &[u8],
) -> Result<HistoryStore, String> {
    let legacy: LegacyHistoryStore = serde_json::from_slice(bytes).map_err(|err| {
        format!(
            "解析旧历史记录 {} 失败（JSON）：{err}",
            legacy_path.display()
        )
    })?;
    if legacy.schema != LEGACY_HISTORY_SCHEMA_VERSION {
        return Err(format!(
            "不支持的旧历史记录 schema 版本 {}（本机支持版本 {LEGACY_HISTORY_SCHEMA_VERSION}）",
            legacy.schema
        ));
    }
    let local = legacy
        .local
        .into_iter()
        .map(|(id, points)| (id, points.into_iter().map(HistoryPoint::from).collect()))
        .collect();
    let children = legacy
        .children
        .into_iter()
        .map(|(child_id, targets)| {
            (
                child_id,
                targets
                    .into_iter()
                    .map(|(target_id, points)| {
                        (
                            target_id,
                            points.into_iter().map(HistoryPoint::from).collect(),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let mut store = HistoryStore {
        schema: HISTORY_SCHEMA_VERSION,
        local,
        children,
    };
    store.sanitize();
    save_history(path, &store)?;
    // The compact file is now authoritative; remove the old JSON sidecar.
    if let Err(err) = fs::remove_file(legacy_path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "[oxyprobe] 旧历史记录已迁移，但删除 {} 失败：{err}",
            legacy_path.display()
        );
    }
    Ok(store)
}

pub fn save_history(path: &Path, store: &HistoryStore) -> Result<(), String> {
    let bytes = rmp_serde::to_vec(store).map_err(|err| format!("序列化历史记录失败：{err}"))?;
    write_private_bytes(path, &bytes, "历史记录", false)
}

fn normalize_points(points: Vec<HistoryPoint>) -> Vec<HistoryPoint> {
    let mut prepared = Vec::with_capacity(points.len());
    for mut point in points {
        if let Some(latency) = point.latency_ms
            && (!latency.is_finite() || latency < 0.0)
        {
            point.latency_ms = None;
        }
        prepared.push(point);
    }
    prepared.sort_by_key(|point| point.at);
    let mut normalized: Vec<HistoryPoint> = Vec::with_capacity(prepared.len());
    for point in prepared {
        if let Some(last) = normalized.last_mut()
            && last.at == point.at
        {
            *last = point;
            continue;
        }
        normalized.push(point);
    }
    normalized
}

/// Append a sample while keeping the series sorted and de-duplicated by second.
/// A newer sample for the same second replaces the previous one. Returns whether
/// anything changed (so callers can avoid unnecessary disk writes).
fn upsert_point(points: &mut Vec<HistoryPoint>, point: HistoryPoint) -> bool {
    if let Some(latency) = point.latency_ms
        && (!latency.is_finite() || latency < 0.0)
    {
        return false;
    }
    if let Some(last) = points.last_mut() {
        if last.at == point.at {
            if *last == point {
                return false;
            }
            *last = point;
            return true;
        }
        if point.at < last.at {
            return false; // stale snapshot should not reorder the timeline
        }
    }
    points.push(point);
    true
}

impl HistoryStore {
    fn sanitize(&mut self) {
        let local = std::mem::take(&mut self.local);
        for (id, points) in local {
            let points = normalize_points(points);
            if !points.is_empty() {
                self.local.insert(id, points);
            }
        }
        let children = std::mem::take(&mut self.children);
        for (child_id, targets) in children {
            let mut normalized = BTreeMap::new();
            for (target_id, points) in targets {
                let points = normalize_points(points);
                if !points.is_empty() {
                    normalized.insert(target_id, points);
                }
            }
            if !normalized.is_empty() {
                self.children.insert(child_id, normalized);
            }
        }
    }

    /// Drop history entries that no longer belong to a configured target or
    /// child. Returns whether anything was removed.
    pub fn prune_to_config(&mut self, config: &Config) -> bool {
        let local_before = self.local.len();
        let child_before = self.children.len();
        let local_ids: BTreeSet<&str> = config
            .targets
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        let child_ids: BTreeSet<&str> = config
            .children
            .iter()
            .map(|child| child.id.as_str())
            .collect();
        self.local.retain(|id, _| local_ids.contains(id.as_str()));
        self.children
            .retain(|id, _| child_ids.contains(id.as_str()));
        self.local.len() != local_before || self.children.len() != child_before
    }

    pub fn record_local(&mut self, target_id: &str, point: HistoryPoint) -> bool {
        let series = self.local.entry(target_id.to_owned()).or_default();
        let changed = upsert_point(series, point);
        if series.is_empty() {
            self.local.remove(target_id);
        }
        changed
    }

    /// Record a child snapshot in one pass: drop histories for remote targets
    /// that are no longer present, and skip unchanged repeated snapshots (the
    /// child poll interval is usually much shorter than its probe interval).
    pub fn record_child_snapshot(
        &mut self,
        child_id: &str,
        active_target_ids: &BTreeSet<String>,
        points: Vec<(String, HistoryPoint)>,
    ) -> bool {
        let mut changed = false;
        let keep_child = {
            let entry = self.children.entry(child_id.to_owned()).or_default();
            let before = entry.len();
            entry.retain(|target_id, _| active_target_ids.contains(target_id));
            if entry.len() != before {
                changed = true;
            }
            for (target_id, point) in points {
                if !active_target_ids.contains(&target_id) {
                    continue;
                }
                let series = entry.entry(target_id).or_default();
                if upsert_point(series, point) {
                    changed = true;
                }
            }
            !entry.is_empty()
        };
        if !keep_child {
            self.children.remove(child_id);
        }
        changed
    }

    pub fn remove_local(&mut self, target_id: &str) -> bool {
        self.local.remove(target_id).is_some()
    }

    pub fn remove_child(&mut self, child_id: &str) -> bool {
        self.children.remove(child_id).is_some()
    }
}

/// Slice a sorted series for the public API. `since` is inclusive, `limit`
/// keeps the most recent N raw points (all when omitted), and `max_points`
/// downsamples the selected points into at most that many time buckets.
pub fn history_points(
    series: &[HistoryPoint],
    since: Option<u64>,
    limit: Option<usize>,
    max_points: Option<usize>,
) -> Vec<HistoryPointView> {
    let filtered: Vec<&HistoryPoint> = series
        .iter()
        .filter(|point| since.is_none_or(|since| point.at >= since))
        .collect();
    let selected: &[&HistoryPoint] = match limit {
        Some(limit) if filtered.len() > limit => &filtered[filtered.len() - limit..],
        _ => &filtered[..],
    };
    match max_points {
        Some(max) if max > 0 && selected.len() > max => downsample(selected, max),
        _ => selected.iter().map(|point| (*point).into()).collect(),
    }
}

pub fn history_summary(series: &[HistoryPoint], since: Option<u64>) -> HistorySummary {
    HistorySummary::from_series(
        series
            .iter()
            .filter(|point| since.is_none_or(|since| point.at >= since)),
    )
}

/// Bucket contiguous samples into at most `max_points` buckets. Each bucket is
/// represented by its average latency (weighted by its successful samples) at
/// the mean timestamp. Failure counts are retained separately, so mixed
/// buckets keep a line point plus a failure marker instead of forcing a
/// jagged line or dropping the outage.
fn downsample(points: &[&HistoryPoint], max_points: usize) -> Vec<HistoryPointView> {
    let count = points.len();
    let buckets = max_points.min(count);
    let mut result = Vec::with_capacity(buckets);
    for bucket in 0..buckets {
        let start = bucket * count / buckets;
        let end = (bucket + 1) * count / buckets;
        let slice = &points[start..end];
        if slice.is_empty() {
            continue;
        }
        let mut latency_sum = 0.0;
        let mut successes = 0usize;
        let mut failures = 0u32;
        let mut at_sum = 0u128;
        for point in slice {
            at_sum += point.at as u128;
            match point.latency_ms {
                Some(latency) if latency.is_finite() && latency >= 0.0 => {
                    successes += 1;
                    latency_sum += latency;
                }
                _ => failures = failures.saturating_add(1),
            }
        }
        let at = (at_sum / slice.len() as u128) as u64;
        let latency_ms = (successes > 0).then_some(latency_sum / successes as f64);
        result.push(HistoryPointView {
            at,
            latency_ms,
            failures,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TargetConfig;
    use crate::model::TargetKind;
    use crate::util::random_hex;

    fn temp_history(label: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("oxyprobe-history-test-{label}-{}", random_hex(8)));
        let path = dir.join("oxyprobe.history.msgpack");
        (dir, path)
    }

    #[test]
    fn history_path_is_a_compact_sidecar_next_to_config() {
        assert_eq!(
            history_path_for(Path::new("/var/lib/oxyprobe/oxyprobe.json")),
            PathBuf::from("/var/lib/oxyprobe/oxyprobe.history.msgpack")
        );
        assert_eq!(
            history_path_for(Path::new("custom.json")),
            PathBuf::from("custom.history.msgpack")
        );
        assert_eq!(
            history_path_for(Path::new("probe.conf")),
            PathBuf::from("probe.conf.history.msgpack")
        );
    }

    #[test]
    fn record_upserts_dedupes_and_keeps_unbounded_history() {
        let mut store = HistoryStore::default();
        assert!(store.record_local("t1", HistoryPoint::failure(10)));
        assert!(!store.record_local("t1", HistoryPoint::failure(10)));
        assert!(store.record_local("t1", HistoryPoint::success(10, 12.5)));
        assert!(store.record_local("t1", HistoryPoint::failure(20)));
        // Stale sample for an older second is ignored.
        assert!(!store.record_local("t1", HistoryPoint::success(15, 1.0)));
        let points = &store.local["t1"];
        assert_eq!(points.len(), 2);
        assert_eq!(points[0], HistoryPoint::success(10, 12.5));
        assert_eq!(points[1], HistoryPoint::failure(20));
        assert!(points[1].latency_ms.is_none());
        // Invalid latency is rejected and leaves no empty entry.
        assert!(!store.record_local("bad", HistoryPoint::success(1, f64::NAN)));
        assert!(!store.local.contains_key("bad"));

        // No 2000-point cap: every sample is retained.
        let base = 1_000u64;
        for offset in 0..2_505u64 {
            store.record_local("long", HistoryPoint::success(base + offset, 1.0));
        }
        let points = &store.local["long"];
        assert_eq!(points.len(), 2_505);
        assert_eq!(points[0].at, base);
        assert_eq!(points.last().unwrap().at, base + 2_504);
    }

    #[test]
    fn child_snapshots_prune_removed_targets_and_skip_unchanged_polls() {
        let mut store = HistoryStore::default();
        let active: BTreeSet<String> = ["t1".to_owned(), "t2".to_owned()].into_iter().collect();
        let points = vec![
            ("t1".to_owned(), HistoryPoint::success(100, 10.0)),
            ("t2".to_owned(), HistoryPoint::failure(100)),
        ];
        assert!(store.record_child_snapshot("c1", &active, points.clone()));
        // Same snapshot on the next poll: no write needed.
        assert!(!store.record_child_snapshot("c1", &active, points));
        assert_eq!(store.children["c1"]["t1"].len(), 1);

        let active_only_t1: BTreeSet<String> = ["t1".to_owned()].into_iter().collect();
        let next = vec![
            ("t1".to_owned(), HistoryPoint::success(200, 11.0)),
            ("t2".to_owned(), HistoryPoint::success(200, 1.0)),
        ];
        assert!(store.record_child_snapshot("c1", &active_only_t1, next));
        assert!(!store.children["c1"].contains_key("t2"));
        assert_eq!(store.children["c1"]["t1"].len(), 2);

        let empty: BTreeSet<String> = BTreeSet::new();
        assert!(store.record_child_snapshot("c1", &empty, Vec::new()));
        assert!(!store.children.contains_key("c1"));
        assert!(!store.record_child_snapshot("c2", &empty, Vec::new()));
    }

    #[test]
    fn messagepack_round_trip_is_compact_and_uses_private_mode() {
        let (dir, path) = temp_history("round-trip");
        let mut store = HistoryStore::default();
        for offset in 0..1_000u64 {
            store.record_local("t1", HistoryPoint::success(1_000 + offset, 3.5));
        }
        for offset in 0..100u64 {
            store.record_local("t1", HistoryPoint::failure(3_000 + offset * 2));
        }
        store.record_local("gone", HistoryPoint::success(10, 1.0));
        let mut active_child = BTreeSet::new();
        active_child.insert("r1".to_owned());
        store.record_child_snapshot(
            "c1",
            &active_child,
            vec![("r1".to_owned(), HistoryPoint::success(30, 7.0))],
        );
        save_history(&path, &store).expect("save history");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let bytes = fs::read(&path).unwrap();
        assert!(
            !bytes.windows(2).any(|window| window == b"ok"),
            "persisted MessagePack history must not contain an ok field"
        );
        let json_size = serde_json::to_vec(&store).unwrap().len();
        assert!(
            bytes.len() < json_size / 2,
            "MessagePack ({} bytes) should be much smaller than JSON ({} bytes)",
            bytes.len(),
            json_size
        );

        let mut loaded = load_history(&path).expect("load history");
        assert_eq!(loaded.local["t1"].len(), 1_100);
        assert_eq!(loaded.children["c1"]["r1"][0].latency_ms, Some(7.0));

        let mut config = Config::generated();
        config.targets.push(TargetConfig {
            id: "t1".to_owned(),
            name: "kept".to_owned(),
            kind: TargetKind::Http,
            url: Some("http://example.com/".to_owned()),
            host: None,
            port: None,
            interval_secs: 3600,
            timeout_ms: 1000,
            check_status: true,
            expected_status: crate::config::DEFAULT_EXPECTED_STATUS.to_owned(),
        });
        assert!(loaded.prune_to_config(&config));
        assert!(loaded.local.contains_key("t1"));
        assert!(!loaded.local.contains_key("gone"));
        assert!(!loaded.children.contains_key("c1"));
        assert!(!loaded.prune_to_config(&config));

        // A missing file starts empty; malformed files are rejected.
        fs::remove_file(&path).unwrap();
        assert!(load_history(&path).unwrap().local.is_empty());
        fs::write(&path, b"not messagepack").unwrap();
        assert!(load_history(&path).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_history_is_migrated_to_messagepack() {
        let (dir, path) = temp_history("migrate");
        fs::create_dir_all(&dir).unwrap();
        let legacy_path = path.with_extension("json");
        fs::write(
            &legacy_path,
            r#"{
                "schema": 1,
                "local": {
                    "t1": [
                        {"at": 10, "ok": true, "latency_ms": 3.5},
                        {"at": 20, "ok": false, "latency_ms": null}
                    ]
                },
                "children": {}
            }"#,
        )
        .unwrap();
        let store = load_history(&path).expect("migrate legacy history");
        assert_eq!(store.local["t1"].len(), 2);
        assert_eq!(store.local["t1"][0].latency_ms, Some(3.5));
        assert_eq!(store.local["t1"][1].latency_ms, None);
        assert!(path.exists(), "compact history file should be written");
        assert!(!legacy_path.exists(), "legacy JSON file should be removed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_points_filters_since_and_limits_to_most_recent() {
        let series: Vec<HistoryPoint> = (0..10)
            .map(|offset| HistoryPoint::success(offset, offset as f64))
            .collect();
        let all = history_points(&series, None, None, None);
        assert_eq!(all.len(), 10);
        assert_eq!(all[0].at, 0);
        let since = history_points(&series, Some(7), None, None);
        assert_eq!(
            since.iter().map(|p| p.at).collect::<Vec<_>>(),
            vec![7, 8, 9]
        );
        let limit = history_points(&series, Some(5), Some(3), None);
        assert_eq!(
            limit.iter().map(|p| p.at).collect::<Vec<_>>(),
            vec![7, 8, 9]
        );
        let all_limited = history_points(&series, None, Some(2), None);
        assert_eq!(
            all_limited.iter().map(|p| p.at).collect::<Vec<_>>(),
            vec![8, 9]
        );
        assert_eq!(history_points(&series, Some(99), None, None).len(), 0);
    }

    #[test]
    fn downsample_buckets_keep_failures_and_summary_uses_raw_samples() {
        let mut series: Vec<HistoryPoint> = (0..100)
            .map(|offset| HistoryPoint::success(offset * 10, offset as f64))
            .collect();
        series[50] = HistoryPoint::failure(500);
        let summary = history_summary(&series, None);
        assert_eq!(summary.total, 100);
        assert_eq!(summary.success, 99);
        assert_eq!(summary.sla, Some(99.0));
        assert_eq!(summary.min_ms, Some(0.0));
        assert_eq!(summary.max_ms, Some(99.0));

        let aggregated = history_points(&series, None, None, Some(10));
        assert_eq!(aggregated.len(), 10);
        assert_eq!(aggregated.iter().map(|p| p.failures).sum::<u32>(), 1);
        assert!(
            aggregated.iter().all(|p| p.latency_ms.is_some()),
            "a mixed bucket still has a successful latency"
        );
        let mixed = aggregated
            .iter()
            .find(|p| p.failures == 1)
            .expect("failure bucket");
        assert!(mixed.latency_ms.is_some());
        assert_eq!(mixed.at, 545);
        assert_eq!(history_points(&series, Some(500), None, Some(5)).len(), 5);
        assert_eq!(history_points(&series, None, Some(20), Some(4)).len(), 4);
        assert_eq!(
            history_points(&series, None, None, Some(0)).len(),
            100,
            "zero means no aggregation"
        );
        // All-failure series produces failed buckets without latency.
        let failures: Vec<HistoryPoint> = (0..5).map(HistoryPoint::failure).collect();
        let failed = history_points(&failures, None, None, Some(2));
        assert_eq!(failed.len(), 2);
        assert!(failed.iter().all(|p| p.latency_ms.is_none()));
        assert_eq!(failed.iter().map(|p| p.failures).sum::<u32>(), 5);
    }
}
