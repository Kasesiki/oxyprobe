use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::{Instant, sleep};

use crate::model::TargetState;
use crate::probe::{fetch_child_raw, probe_target};
use crate::state::{AppState, ChildFetchOutcome};

/// How often the scheduler wakes up even without a config-change notification.
const TICK: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum JobKey {
    Target(String),
    Child(String),
}

/// Central async scheduler. Each target and child probe runs in its own task,
/// at most one in flight per item, and the loop reaps finished tasks and starts
/// those whose own interval elapsed (or newly added / reset items that are
/// Pending). Target intervals live in config; child polling uses the global
/// `child_poll_interval_secs`.
pub async fn run(state: Arc<AppState>) {
    let mut jobs: JoinSet<JobKey> = JoinSet::new();
    let mut in_flight: HashSet<JobKey> = HashSet::new();
    let mut last_started: HashMap<JobKey, Instant> = HashMap::new();

    loop {
        while let Some(joined) = jobs.try_join_next() {
            match joined {
                Ok(key) => {
                    in_flight.remove(&key);
                }
                Err(err) => {
                    eprintln!("[oxyprobe] 探测任务异常退出：{err}");
                }
            }
        }

        let config = state.config.read().await.clone();
        let active_targets: HashSet<&str> = config
            .targets
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        let active_children: HashSet<&str> = config
            .children
            .iter()
            .map(|child| child.id.as_str())
            .collect();
        last_started.retain(|key, _| match key {
            JobKey::Target(id) => active_targets.contains(id.as_str()),
            JobKey::Child(id) => active_children.contains(id.as_str()),
        });

        let now = Instant::now();
        let child_interval = Duration::from_secs(config.child_poll_interval_secs);

        for target in &config.targets {
            let key = JobKey::Target(target.id.clone());
            if in_flight.contains(&key) {
                continue;
            }
            let state_name = state
                .runtime
                .read()
                .await
                .targets
                .get(&target.id)
                .map(|status| status.status)
                .unwrap_or(TargetState::Pending);
            // Each target owns its interval (default 1h); edits take effect on
            // the next scheduler loop without a restart.
            let target_interval = Duration::from_secs(target.interval_secs);
            let due = match last_started.get(&key) {
                None => true,
                Some(started) => {
                    state_name == TargetState::Pending
                        || now.duration_since(*started) >= target_interval
                }
            };
            if !due {
                continue;
            }

            in_flight.insert(key.clone());
            last_started.insert(key.clone(), now);
            let state_for_job = Arc::clone(&state);
            let target_for_job = target.clone();
            jobs.spawn(async move {
                let outcome = probe_target(&state_for_job.probe_client, &target_for_job).await;
                state_for_job
                    .apply_target_outcome(&target_for_job.id, &target_for_job, outcome)
                    .await;
                key
            });
        }

        for child in &config.children {
            let key = JobKey::Child(child.id.clone());
            if in_flight.contains(&key) {
                continue;
            }
            let due = last_started
                .get(&key)
                .is_none_or(|started| now.duration_since(*started) >= child_interval);
            if !due {
                continue;
            }

            in_flight.insert(key.clone());
            last_started.insert(key.clone(), now);
            let state_for_job = Arc::clone(&state);
            let child_for_job = child.clone();
            let timeout = Duration::from_millis(config.timeout_ms);
            jobs.spawn(async move {
                let outcome =
                    match fetch_child_raw(&state_for_job.raw_client, &child_for_job, timeout).await
                    {
                        Ok(export) => ChildFetchOutcome::Success(export),
                        Err(error) => ChildFetchOutcome::Failure(error),
                    };
                state_for_job
                    .apply_child_outcome(&child_for_job.id, outcome)
                    .await;
                key
            });
        }

        tokio::select! {
            _ = sleep(TICK) => {}
            _ = state.notify.notified() => {}
        }
    }
}
