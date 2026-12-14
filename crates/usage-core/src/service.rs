use crate::app_server::AppServer;
use crate::model::{
    CYCLE_HISTORY_COUNT, FailureSource, HISTORY_DAYS, NEARBY_READING_SECONDS, QuotaSnapshot,
    RefreshState, Timestamp, UsageSnapshot, instant, local_day, unix_seconds,
};
use crate::model::{Coverage, LocalUsageData, ceil_millis, floor_millis};
use crate::reconcile::{self, SnapshotInput};
pub use crate::sessions::{SESSION_DIRECTORIES, session_roots};
use crate::sessions::{ScanState, SessionIndexer};
use crate::store::Store;
mod projection;
use anyhow::{Context, Result};
#[cfg(test)]
use chrono::TimeZone;
use chrono::{Days, Local};
use projection::Projection;
#[cfg(test)]
pub(crate) use projection::{prune_local_usage, quota_history};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RefreshReason {
    Startup,
    Scheduled,
    Opened,
    Wake,
    SessionsChanged,
    Manual,
}

impl RefreshReason {
    fn full(self) -> bool {
        matches!(self, Self::Startup | Self::Wake | Self::Manual)
    }
}

pub struct UsageService {
    store: Store,
    projection: Option<Projection>,
    indexer: SessionIndexer,
    server: Option<AppServer>,
    selected_home: Option<PathBuf>,
    profile: PathBuf,
    last_index: Option<Timestamp>,
    scanned: Option<(PathBuf, Timestamp, Timestamp)>,
    partial: Option<(PathBuf, Vec<Coverage>)>,
    retained_since: Option<Timestamp>,
    last_cleanup: Option<Timestamp>,
    next_connect: Timestamp,
    quitting: Arc<AtomicBool>,
}

impl UsageService {
    pub fn open(database: &Path, profile: PathBuf, selected_home: Option<PathBuf>) -> Result<Self> {
        let store = Store::open(database)?;
        Ok(Self {
            retained_since: store.retained_since()?,
            store,
            projection: None,
            indexer: SessionIndexer::default(),
            server: None,
            selected_home,
            profile,
            last_index: None,
            scanned: None,
            partial: None,
            last_cleanup: None,
            next_connect: 0.0,
            quitting: Arc::default(),
        })
    }

    pub fn with_quit_signal(mut self, signal: Arc<AtomicBool>) -> Self {
        self.quitting = signal;
        self
    }

    pub fn valid_selected_home(path: &Path) -> bool {
        path.is_absolute() && session_roots(path).is_ok_and(|roots| !roots.is_empty())
    }

    fn selected_home(&self) -> Option<&Path> {
        self.selected_home
            .as_deref()
            .filter(|path| Self::valid_selected_home(path))
    }

    pub fn codex_home(&self) -> Option<PathBuf> {
        let environment = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        let profile = self.profile.join(".codex");
        [
            self.selected_home(),
            self.server.as_ref().and_then(AppServer::codex_home),
            environment.as_deref(),
            Some(profile.as_path()),
        ]
        .into_iter()
        .flatten()
        .find(|path| path.is_absolute() && path.is_dir())
        .map(Path::to_path_buf)
    }

    pub fn select_home(&mut self, path: PathBuf) -> Result<()> {
        anyhow::ensure!(Self::valid_selected_home(&path), "invalid Codex Home");
        self.selected_home = Some(path);
        self.indexer = SessionIndexer::default();
        self.server = None;
        self.next_connect = 0.0;
        self.last_index = None;
        self.scanned = None;
        self.partial = None;
        self.projection = None;
        Ok(())
    }

    pub fn has_server(&self) -> bool {
        self.server.is_some()
    }

    pub fn current(&mut self, now: Timestamp) -> Result<UsageSnapshot> {
        Ok(self.project(now)?.data.snapshot.clone())
    }

    pub fn local_usage(&mut self, now: Timestamp) -> Result<LocalUsageData> {
        let mut data = self.project(now)?.data.clone();
        data.coverage = self.scanned.as_ref().and_then(|(home, from, to)| {
            if self.codex_home().as_ref() != Some(home) {
                return None;
            }
            let start = data.history_start;
            let from_ms = ceil_millis(from.max(self.retained_since.unwrap_or(start)).max(start))?;
            let to_ms = floor_millis(to.min(now))?;
            (from_ms < to_ms).then_some(Coverage { from_ms, to_ms })
        });
        if data.scan_failed()
            && let Some((home, ranges)) = &self.partial
            && self.codex_home().as_ref() == Some(home)
            && let (Some(start), Some(end)) = (
                ceil_millis(
                    data.history_start
                        .max(self.retained_since.unwrap_or(data.history_start)),
                ),
                floor_millis(now),
            )
        {
            for range in ranges {
                let from_ms = start.max(range.from_ms);
                let to_ms = end.min(range.to_ms);
                if from_ms < to_ms {
                    data.verified_ranges.push(Coverage { from_ms, to_ms });
                }
            }
        }
        Ok(data)
    }

    /// 已知会话的普通追加只读取通知指向的文件，下一次定时刷新核对完整目录。
    pub fn refresh_files(&mut self, paths: &[PathBuf], now: Timestamp) -> Result<UsageSnapshot> {
        self.ensure_running()?;
        self.last_index = None;
        if !paths.is_empty()
            && let Some((home, _, scanned)) = &self.scanned
            && !due(Some(*scanned), now, crate::model::SCAN_INTERVAL_SECONDS)
            && self.codex_home().as_ref() == Some(home)
            && !self
                .store
                .refresh_state()?
                .failed_sources
                .contains(&FailureSource::SessionIndexing)
            && self
                .indexer
                .update_known(home, paths, &mut self.store, &self.quitting)?
        {
            self.ensure_running()?;
            return self.finish_refresh(now);
        }
        self.refresh(RefreshReason::SessionsChanged, now, |_| {})
    }

    pub fn refresh(
        &mut self,
        reason: RefreshReason,
        mut now: Timestamp,
        mut publish: impl FnMut(UsageSnapshot),
    ) -> Result<UsageSnapshot> {
        self.ensure_running()?;
        let mut state = self.store.refresh_state()?;
        let previous_state = state.clone();
        let prior_count = state.consecutive_failure_count;
        let mut failed = false;
        if self
            .server
            .as_mut()
            .is_some_and(|server| !server.is_running())
        {
            self.server = None;
        }

        let quota = self.store.latest_quota_at(now)?;
        let did_reset = quota.as_ref().is_some_and(|value| now >= value.resets_at);
        // 第一轮先展示 SQLite 中的快照，Codex CLI 启动或网络慢时仍可查看数据。
        publish(self.current(now)?);
        let mut cutoff = self.history_start(now, quota.as_ref())?;
        let index_due = reason.full()
            || matches!(
                reason,
                RefreshReason::Opened | RefreshReason::SessionsChanged
            )
            || due(self.last_index, now, crate::model::SCAN_INTERVAL_SECONDS);
        let initially_indexed_home = self.codex_home();
        if index_due && initially_indexed_home.is_some() {
            self.index(&mut state, &mut failed, cutoff, now)?;
        }

        if self.server.is_none()
            && reason != RefreshReason::SessionsChanged
            && (reason == RefreshReason::Manual || now >= self.next_connect)
        {
            self.next_connect = now + 60.0;
            let connection =
                AppServer::connect_interruptible(self.selected_home(), self.quitting.clone());
            self.ensure_running()?;
            match connection {
                Ok(server) => {
                    self.server = Some(server);
                    success(&mut state, FailureSource::AccountInitialization, None);
                }
                Err(_) => failure(
                    &mut state,
                    FailureSource::AccountInitialization,
                    &mut failed,
                ),
            }
        }
        if index_due
            && (initially_indexed_home.is_none() || initially_indexed_home != self.codex_home())
        {
            self.index(&mut state, &mut failed, cutoff, now)?;
        }

        let quota_interval = match reason {
            RefreshReason::Opened => 60.0,
            _ if near_boundary(now, quota.as_ref()) => 60.0,
            _ => 300.0,
        };
        let request_quota = reason.full()
            || (reason != RefreshReason::SessionsChanged
                && (did_reset || due(state.last_successful_quota_refresh_at, now, quota_interval)));
        if request_quota && let Some(server) = self.server.as_mut() {
            // 避免把耗时索引结束后读到的额度记到扫描开始的上一天或上个周期。
            now = unix_seconds(SystemTime::now());
            let result = server.read_quota(now);
            self.ensure_running()?;
            match result {
                Ok(Some(quota)) => {
                    self.store.save_quota(&quota)?;
                    success(&mut state, FailureSource::RateLimits, Some(now));
                    let new_cutoff = self.history_start(now, Some(&quota))?;
                    if new_cutoff < cutoff {
                        cutoff = new_cutoff;
                        self.index(&mut state, &mut failed, cutoff, now)?;
                    }
                }
                _ => failure(&mut state, FailureSource::RateLimits, &mut failed),
            }
        }

        state.consecutive_failure_count = if failed {
            prior_count.saturating_add(1)
        } else if state.failed_sources.is_empty() {
            0
        } else {
            prior_count
        };
        if state != previous_state {
            self.store.save_refresh_state(&state)?;
        }
        self.finish_refresh(now)
    }

    pub fn poll_quota(&mut self, now: Timestamp) -> Result<Option<UsageSnapshot>> {
        self.ensure_running()?;
        let Some(server) = self.server.as_mut() else {
            return Ok(None);
        };
        let quotas = server.quota_notifications();
        self.ensure_running()?;
        let Some(last) = quotas.last() else {
            return Ok(None);
        };
        let mut state = self.store.refresh_state()?;
        for quota in &quotas {
            self.store.save_quota(quota)?;
        }
        success(&mut state, FailureSource::RateLimits, Some(last.fetched_at));
        if state.failed_sources.is_empty() {
            state.consecutive_failure_count = 0;
        }
        self.store.save_refresh_state(&state)?;
        Ok(Some(self.finish_refresh(now)?))
    }

    pub fn close(mut self) -> Result<()> {
        let capture = self.server.as_mut().and_then(|server| {
            server
                .capture_quota(unix_seconds(SystemTime::now()), Duration::from_secs(3))
                .ok()
                .flatten()
        });
        let save = capture
            .map(|quota| self.store.save_quota(&quota))
            .transpose();
        self.server = None;
        let checkpoint = self.store.checkpoint();
        save?;
        checkpoint
    }

    fn index(
        &mut self,
        state: &mut RefreshState,
        failed: &mut bool,
        cutoff: Timestamp,
        now: Timestamp,
    ) -> Result<()> {
        self.last_index = Some(now);
        let home = self.codex_home();
        // 保留窗口向过去扩大时，旧游标只能证明文件已读过，不能证明相应事件仍在库里。
        self.indexer.replay = self.retained_since.is_some_and(|floor| cutoff < floor)
            && self.scanned.as_ref().is_none_or(|(previous, from, _)| {
                Some(previous) != home.as_ref() || cutoff < *from
            });
        if self.indexer.replay {
            self.indexer.clear();
        }
        let result = home
            .as_ref()
            .context("Codex Home unavailable")
            .and_then(|home| {
                self.indexer
                    .index(home, cutoff, &Local, &mut self.store, &self.quitting)
            });
        self.ensure_running()?;
        self.indexer.replay = false;
        self.partial = None;
        match result {
            Ok(scan) if scan.state == ScanState::Complete => {
                self.scanned = home.map(|home| (home, cutoff, now));
                success(state, FailureSource::SessionIndexing, None);
            }
            Ok(scan) => {
                if scan.state == ScanState::Partial {
                    self.partial = home.map(|home| (home, scan.verified_ranges(cutoff, now)));
                }
                if scan.state == ScanState::Retry {
                    self.last_index = None;
                }
                failure(state, FailureSource::SessionIndexing, failed);
            }
            Err(error) if error.downcast_ref::<rusqlite::Error>().is_some() => return Err(error),
            Err(_) => failure(state, FailureSource::SessionIndexing, failed),
        }
        Ok(())
    }

    fn ensure_running(&self) -> Result<()> {
        anyhow::ensure!(
            !self.quitting.load(Ordering::Acquire),
            "Codex Usage is exiting"
        );
        Ok(())
    }
}

fn due(last: Option<Timestamp>, now: Timestamp, interval: Timestamp) -> bool {
    last.is_none_or(|last| last > now || now - last >= interval)
}

fn near_boundary(now: Timestamp, quota: Option<&QuotaSnapshot>) -> bool {
    use chrono::Timelike;
    if instant(now).is_some_and(|time| {
        let seconds = time.with_timezone(&Local).num_seconds_from_midnight();
        !(600..85_800).contains(&seconds)
    }) {
        return true;
    }
    quota.is_some_and(|quota| (0.0..=NEARBY_READING_SECONDS).contains(&(quota.resets_at - now)))
}

fn failure(state: &mut RefreshState, source: FailureSource, failed: &mut bool) {
    state.failed_sources.insert(source);
    *failed = true;
}

fn success(state: &mut RefreshState, source: FailureSource, time: Option<Timestamp>) {
    state.failed_sources.remove(&source);
    if source == FailureSource::RateLimits
        && let Some(time) = time
    {
        state.last_successful_quota_refresh_at = Some(time);
    }
}

#[cfg(test)]
mod refresh_cost;
#[cfg(test)]
mod tests;
