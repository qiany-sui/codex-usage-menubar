use crate::app_server::AppServer;
use crate::model::{
    FailureSource, QuotaSnapshot, RefreshState, Timestamp, UsageSnapshot, instant, local_day,
    unix_seconds,
};
use crate::reconcile::{self, SnapshotInput};
use crate::sessions::{SESSION_DIRECTORIES, SessionIndexer};
use crate::store::Store;
use crate::sync::{Coverage, LocalUsageData, ceil_millis, floor_millis};
use anyhow::{Context, Result};
use chrono::{Days, Local, TimeZone};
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
    indexer: SessionIndexer,
    server: Option<AppServer>,
    selected_home: Option<PathBuf>,
    profile: PathBuf,
    last_index: Option<Timestamp>,
    scanned: Option<(PathBuf, Timestamp, Timestamp)>,
    retained_since: Option<Timestamp>,
    next_connect: Timestamp,
    quitting: Arc<AtomicBool>,
}

impl UsageService {
    pub fn open(database: &Path, profile: PathBuf, selected_home: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            store: Store::open(database)?,
            indexer: SessionIndexer::default(),
            server: None,
            selected_home,
            profile,
            last_index: None,
            scanned: None,
            retained_since: None,
            next_connect: 0.0,
            quitting: Arc::default(),
        })
    }

    pub fn with_quit_signal(mut self, signal: Arc<AtomicBool>) -> Self {
        self.quitting = signal;
        self
    }

    pub fn valid_selected_home(path: &Path) -> bool {
        path.is_absolute()
            && SESSION_DIRECTORIES
                .iter()
                .any(|directory| path.join(directory).is_dir())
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
        Ok(())
    }

    pub fn has_server(&self) -> bool {
        self.server.is_some()
    }

    pub fn current(&mut self, now: Timestamp) -> Result<UsageSnapshot> {
        self.snapshot(now, false, false)
    }

    pub fn local_usage(&mut self, now: Timestamp) -> Result<LocalUsageData> {
        let snapshot = self.current(now)?;
        let start = self.history_start(now, snapshot.quota.as_ref())?;
        let state = self.refresh_state()?;
        let coverage = self.scanned.as_ref().and_then(|(home, from, to)| {
            if self.codex_home().as_ref() != Some(home) {
                return None;
            }
            let from_ms = ceil_millis(from.max(self.retained_since.unwrap_or(start)).max(start))?;
            let to_ms = floor_millis(to.min(now))?;
            (from_ms < to_ms).then_some(Coverage { from_ms, to_ms })
        });
        Ok(LocalUsageData {
            now,
            snapshot,
            events: self.store.events(start, now.next_up())?,
            quota_history: self.store.active_quota_history(start, now)?,
            failed_sources: state.failed_sources,
            coverage,
            history_start: start,
        })
    }

    pub fn refresh(
        &mut self,
        reason: RefreshReason,
        now: Timestamp,
        mut publish: impl FnMut(UsageSnapshot),
    ) -> Result<UsageSnapshot> {
        self.ensure_running()?;
        let mut state = self.refresh_state()?;
        let prior_count = state.consecutive_failure_count;
        let mut failed = false;
        if self
            .server
            .as_mut()
            .is_some_and(|server| !server.is_running())
        {
            self.server = None;
        }

        let quota = self.store.latest_quota()?;
        let did_reset = quota.as_ref().is_some_and(|value| now >= value.resets_at);
        // 第一轮先展示 SQLite 中的快照，Codex CLI 启动或网络慢时仍可查看数据。
        let mut cutoff = self.history_start(now, quota.as_ref())?;
        let index_due = reason.full()
            || matches!(
                reason,
                RefreshReason::Opened | RefreshReason::SessionsChanged
            )
            || self.last_index.is_none_or(|last| now - last >= 300.0);
        let initially_indexed_home = self.codex_home();
        if index_due && initially_indexed_home.is_some() {
            self.index(&mut state, &mut failed, cutoff, now)?;
        }
        publish(self.snapshot(now, true, false)?);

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
            || did_reset
            || (reason != RefreshReason::SessionsChanged
                && due(state.last_successful_quota_refresh_at, now, quota_interval));
        if request_quota && let Some(server) = self.server.as_mut() {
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
        self.store.save_refresh_state(&state)?;
        self.snapshot(now, true, true)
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
        let mut state = self.refresh_state()?;
        for quota in &quotas {
            self.store.save_quota(quota)?;
        }
        success(&mut state, FailureSource::RateLimits, Some(last.fetched_at));
        if state.failed_sources.is_empty() {
            state.consecutive_failure_count = 0;
        }
        self.store.save_refresh_state(&state)?;
        Ok(Some(self.snapshot(now, true, true)?))
    }

    pub fn close(mut self) -> Result<()> {
        if let Some(server) = self.server.as_mut()
            && let Ok(Some(quota)) =
                server.capture_quota(unix_seconds(SystemTime::now()), Duration::from_secs(3))
        {
            self.store.save_quota(&quota)?;
        }
        self.server = None;
        self.store.checkpoint()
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
        let result = home
            .as_ref()
            .context("Codex Home unavailable")
            .and_then(|home| {
                self.indexer
                    .index(home, cutoff, &Local, &mut self.store, &self.quitting)
            });
        self.ensure_running()?;
        match result {
            Ok(_) => {
                self.scanned = home.map(|home| (home, cutoff, now));
                success(state, FailureSource::SessionIndexing, None);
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

    fn refresh_state(&self) -> Result<RefreshState> {
        let mut state = self.store.refresh_state()?;
        state.failed_sources.remove(&FailureSource::OfficialUsage);
        Ok(state)
    }

    fn history_start(&self, now: Timestamp, quota: Option<&QuotaSnapshot>) -> Result<Timestamp> {
        let local = instant(now).context("invalid clock")?.with_timezone(&Local);
        let start = local
            .checked_sub_days(Days::new(56))
            .map_or(now - 56.0 * 86_400.0, |time| {
                time.timestamp_millis() as Timestamp / 1000.0
            });
        let quota_start = quota
            .filter(|q| (9000..=11000).contains(&q.window_duration_minutes))
            .map_or(start, |q| {
                q.starts_at - 8.0 * q.window_duration_minutes as Timestamp * 60.0
            });
        let oldest = self
            .store
            .cycles()?
            .first()
            .map_or(start, |cycle| cycle.starts_at);
        Ok(start.min(quota_start).min(oldest))
    }

    fn snapshot(
        &mut self,
        now: Timestamp,
        update_cycles: bool,
        persist: bool,
    ) -> Result<UsageSnapshot> {
        let quota = self.store.latest_quota()?;
        let start = self.history_start(now, quota.as_ref())?;
        let mut events = self.store.events(start, now.next_up())?;
        for event in &mut events {
            event.local_day = local_day(event.occurred_at, &Local).unwrap_or(event.local_day);
        }
        let mut cycles = self.store.cycles()?;
        let history = match &quota {
            Some(quota) => self.store.quota_history(start, now, &quota.limit_id)?,
            None => Vec::new(),
        };
        if update_cycles && let Some(quota) = &quota {
            cycles = reconcile::update_cycles(&cycles, quota, &events, &history);
            if persist {
                self.store.replace_cycles(&cycles)?;
                if cycles.len() == 9 {
                    let recent_day = local_day(now, &Local)
                        .context("invalid local date")?
                        .checked_sub_days(Days::new(6))
                        .context("invalid retention date")?;
                    let recent_start = Local
                        .from_local_datetime(&recent_day.and_hms_opt(0, 0, 0).unwrap())
                        .earliest()
                        .map_or(now - 6.0 * 86_400.0, |time| time.timestamp() as Timestamp);
                    let cutoff = cycles[0].starts_at.min(recent_start);
                    self.store.prune_local_usage(cutoff)?;
                    self.retained_since = Some(cutoff);
                }
            }
        }

        let last_updated_at = quota
            .iter()
            .map(|quota| quota.fetched_at)
            .chain(events.iter().map(|event| event.occurred_at))
            .max_by(Timestamp::total_cmp)
            .unwrap_or(now);
        let state = self.refresh_state()?;
        Ok(reconcile::snapshot(
            SnapshotInput {
                now,
                quota: quota.as_ref(),
                events: &events,
                official_days: &[],
                cycles: &cycles,
                last_updated_at,
                quota_history: &history,
                failed_sources: &state.failed_sources,
            },
            &Local,
        ))
    }
}

fn due(last: Option<Timestamp>, now: Timestamp, interval: Timestamp) -> bool {
    last.is_none_or(|last| now - last >= interval)
}

fn near_boundary(now: Timestamp, quota: Option<&QuotaSnapshot>) -> bool {
    use chrono::Timelike;
    if instant(now).is_some_and(|time| {
        let seconds = time.with_timezone(&Local).num_seconds_from_midnight();
        !(600..85_800).contains(&seconds)
    }) {
        return true;
    }
    quota.is_some_and(|quota| (0.0..=600.0).contains(&(quota.resets_at - now)))
}

fn failure(state: &mut RefreshState, source: FailureSource, failed: &mut bool) {
    state.failed_sources.insert(source);
    *failed = true;
}

fn success(state: &mut RefreshState, source: FailureSource, time: Option<Timestamp>) {
    state.failed_sources.remove(&source);
    if let Some(time) = time {
        match source {
            FailureSource::RateLimits => state.last_successful_quota_refresh_at = Some(time),
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileCursor, OfficialUsageDay, StoredUsageEvent, TokenBreakdown};
    use std::fs;

    #[test]
    fn history_uses_local_tokens_and_keeps_the_official_cache() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut service = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            None,
        )?;
        let now = 1_785_000_000.0;
        let occurred_at = now - 86_400.0;
        let day = local_day(occurred_at, &Local).unwrap();
        service.store.insert(&[StoredUsageEvent {
            signature: vec![0xAB; 32],
            occurred_at,
            local_day: day,
            usage: TokenBreakdown {
                input_tokens: 70,
                cached_input_tokens: 10,
                output_tokens: 30,
            },
            model: Some("first-model".into()),
        }])?;
        service.store.upsert_official_days(&[OfficialUsageDay {
            day,
            tokens: 9000,
            fetched_at: now,
        }])?;
        let snapshot = service.current(now)?;
        let past = snapshot
            .recent_days
            .iter()
            .find(|row| row.day == day)
            .unwrap();
        assert_eq!(past.displayed_tokens, 100);
        assert_eq!(service.store.official_days()?[0].tokens, 9000);
        Ok(())
    }

    #[test]
    fn sync_export_uses_scan_watermark_and_uncorrected_active_quota() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("codex");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions)?;
        fs::write(
            sessions.join("fixture.jsonl"),
            include_str!("../tests/fixtures/session-repeated-token-count.jsonl"),
        )?;
        let start = 1_792_598_400.0;
        let scanned_at = start + 16.0 * 86_400.0;
        let mut service = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            Some(home.clone()),
        )?;
        let quota = QuotaSnapshot {
            limit_id: "codex".into(),
            used_percent: 18.0,
            window_duration_minutes: 10_080,
            starts_at: scanned_at - 3000.0,
            resets_at: scanned_at + 601_800.0,
            fetched_at: scanned_at - 600.0,
        };
        let hint = QuotaSnapshot {
            used_percent: 22.0,
            fetched_at: scanned_at - 300.0,
            ..quota.clone()
        };
        service.store.save_quota(&quota)?;
        service.store.ingest(
            &[],
            &[hint],
            &FileCursor {
                path_hash: vec![0x41; 32],
                device_id: 0,
                inode: 0,
                committed_offset: 0,
                previous_total: None,
                model: None,
            },
        )?;
        assert_eq!(service.local_usage(scanned_at)?.coverage, None);
        let mut state = RefreshState::default();
        let mut failed = false;
        service.index(&mut state, &mut failed, start, scanned_at)?;
        assert!(!failed);
        let now = scanned_at + 60.0;
        let exported = service.local_usage(now)?;
        assert_eq!(
            exported.coverage,
            Some(Coverage {
                from_ms: (start * 1000.0) as i64,
                to_ms: (scanned_at * 1000.0) as i64,
            })
        );
        assert!(
            !exported.events.is_empty(),
            "the real JSONL fixture was indexed"
        );
        assert_eq!(exported.quota_history, [quota]);

        service.quitting.store(true, Ordering::Release);
        assert!(service.index(&mut state, &mut failed, start, now).is_err());
        service.quitting.store(false, Ordering::Release);
        assert_eq!(service.local_usage(now)?.coverage, exported.coverage);
        Ok(())
    }

    #[test]
    fn missing_saved_home_is_not_passed_to_codex() -> Result<()> {
        let root = tempfile::tempdir()?;
        let selected = root.path().join("selected");
        fs::create_dir_all(selected.join("sessions"))?;
        let service = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            Some(selected.clone()),
        )?;
        assert_eq!(service.selected_home(), Some(selected.as_path()));
        fs::rename(&selected, root.path().join("moved"))?;
        assert_eq!(service.selected_home(), None);
        Ok(())
    }
}
