use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub type Timestamp = f64;

pub(crate) const CYCLE_HISTORY_COUNT: usize = 8;
pub(crate) const CYCLE_COUNT: usize = CYCLE_HISTORY_COUNT + 1;
// 本机与同步的历史窗口独立于界面展示的周期数量。
pub(crate) const HISTORY_DAYS: u64 = 56;
pub(crate) const SCAN_INTERVAL_SECONDS: f64 = 300.0;
pub(crate) const WEEK_MINUTES: i64 = 7 * 24 * 60;
pub(crate) const RESET_TOLERANCE_SECONDS: f64 = 60.0;
pub(crate) const NEARBY_READING_SECONDS: f64 = 600.0;

pub(crate) fn is_weekly(minutes: i64) -> bool {
    (9_000..=11_000).contains(&minutes)
}

pub fn unix_seconds(time: SystemTime) -> Timestamp {
    match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_secs_f64(),
        Err(error) => -error.duration().as_secs_f64(),
    }
}

pub fn instant(time: Timestamp) -> Option<DateTime<Utc>> {
    if !time.is_finite() {
        return None;
    }
    let whole = time.floor();
    let nanos = ((time - whole) * 1_000_000_000.0).floor() as u32;
    DateTime::from_timestamp(whole as i64, nanos)
}

pub fn local_day(time: Timestamp, timezone: &impl TimeZone) -> Option<NaiveDate> {
    Some(instant(time)?.with_timezone(timezone).date_naive())
}

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenBreakdown {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
}

impl TokenBreakdown {
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            cached_input_tokens: self
                .cached_input_tokens
                .saturating_add(other.cached_input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
        }
    }

    pub fn total(self) -> i64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub fn is_valid(self) -> bool {
        self.cached_input_tokens >= 0
            && self.cached_input_tokens <= self.input_tokens
            && self.output_tokens >= 0
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    LocalLive,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSnapshot {
    pub limit_id: String,
    pub used_percent: f64,
    pub window_duration_minutes: i64,
    pub starts_at: Timestamp,
    pub resets_at: Timestamp,
    pub fetched_at: Timestamp,
}

impl QuotaSnapshot {
    pub fn remaining_percent(&self) -> u8 {
        (100.0 - self.used_percent).clamp(0.0, 100.0).round() as u8
    }

    pub fn is_stale(&self, now: Timestamp) -> bool {
        let age = now - self.fetched_at;
        now >= self.resets_at || !age.is_finite() || age.abs() > NEARBY_READING_SECONDS
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaReading {
    pub quota: QuotaSnapshot,
    pub is_from_session: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTokenUsage {
    pub model: Option<String>,
    pub usage: TokenBreakdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaConsumptionSegment {
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub consumed_percent: Option<f64>,
    pub starts_with_reset: bool,
    pub recorded_consumed_percent: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Recording {
    Complete,
    Partial,
    #[default]
    Missing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenReading {
    pub coverage: Recording,
    pub visible: bool,
    pub duplicate_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDay {
    pub day: NaiveDate,
    pub local_usage: TokenBreakdown,
    pub displayed_tokens: i64,
    #[serde(default)]
    pub reading: TokenReading,
    pub status: Status,
    pub quota_consumed_percent: Option<f64>,
    pub quota_segments: Option<Vec<QuotaConsumptionSegment>>,
    pub recorded_quota_consumed_percent: Option<f64>,
    pub model_usage: Option<Vec<ModelTokenUsage>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleUsageDay {
    pub day: NaiveDate,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub displayed_tokens: i64,
    #[serde(default)]
    pub reading: TokenReading,
    pub status: Status,
    pub quota_consumed_percent: Option<f64>,
    pub recorded_quota_consumed_percent: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCycle {
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub usage: TokenBreakdown,
    pub displayed_tokens: i64,
    #[serde(default)]
    pub reading: TokenReading,
    pub status: Status,
    pub boundary_is_estimated: bool,
    pub quota_used_percent: Option<f64>,
    pub last_recorded_quota: Option<QuotaSnapshot>,
    pub daily_usage: Option<Vec<CycleUsageDay>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    pub quota: Option<QuotaSnapshot>,
    pub today: UsageDay,
    pub current_cycle: Option<QuotaCycle>,
    pub recent_days: Vec<UsageDay>,
    pub cycle_history: Vec<QuotaCycle>,
    pub last_updated_at: Timestamp,
    pub status: Status,
    pub quota_refresh_failed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredUsageEvent {
    pub signature: Vec<u8>,
    pub occurred_at: Timestamp,
    pub local_day: NaiveDate,
    pub usage: TokenBreakdown,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileCursor {
    pub path_hash: Vec<u8>,
    pub device_id: i64,
    pub inode: i64,
    pub committed_offset: i64,
    pub previous_total: Option<TokenBreakdown>,
    pub model: Option<String>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum FailureSource {
    AccountInitialization,
    RateLimits,
    SessionIndexing,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RefreshState {
    pub last_successful_quota_refresh_at: Option<Timestamp>,
    pub consecutive_failure_count: i64,
    pub failed_sources: HashSet<FailureSource>,
}

pub(crate) const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Coverage {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl Coverage {
    pub(crate) fn contains(self, other: Self) -> bool {
        self.from_ms <= other.from_ms && other.to_ms <= self.to_ms
    }
}

pub(crate) fn ceil_millis(time: Timestamp) -> Option<i64> {
    safe_millis((time * 1000.0).ceil())
}

pub(crate) fn floor_millis(time: Timestamp) -> Option<i64> {
    safe_millis((time * 1000.0).floor())
}

fn safe_millis(value: f64) -> Option<i64> {
    (-MAX_SAFE_INTEGER as f64..=MAX_SAFE_INTEGER as f64)
        .contains(&value)
        .then_some(value as i64)
}

/// An export from the local SQLite store. The server cache is never consulted here.
#[derive(Clone)]
pub struct LocalUsageData {
    pub now: Timestamp,
    pub snapshot: UsageSnapshot,
    pub events: Arc<Vec<StoredUsageEvent>>,
    pub quota_history: Arc<Vec<QuotaSnapshot>>,
    // 仅供本机展示，上传始终只读 quota_history 中的主动采样。
    pub(crate) session_hints: Arc<Vec<QuotaSnapshot>>,
    pub failed_sources: HashSet<FailureSource>,
    pub coverage: Option<Coverage>,
    // 完整扫描失败时只使用本轮能够单独确认的范围，不沿用上次扫描来证明当前文件完整。
    pub(crate) verified_ranges: Vec<Coverage>,
    pub history_start: Timestamp,
}

impl LocalUsageData {
    pub(crate) fn scan_failed(&self) -> bool {
        self.failed_sources
            .contains(&FailureSource::SessionIndexing)
    }

    pub(crate) fn verified_coverage(&self) -> &[Coverage] {
        if self.scan_failed() {
            &self.verified_ranges
        } else {
            self.coverage.as_slice()
        }
    }
}

impl UsageSnapshot {
    pub(crate) fn can_advance_clock(&self) -> bool {
        // 零点或重置瞬间还没有当前分段，下一帧必须重新生成明细。
        self.current_cycle.as_ref().is_none_or(|cycle| {
            cycle
                .daily_usage
                .as_ref()
                .is_some_and(|days| days.last().is_some_and(|d| d.day == self.today.day))
        })
    }

    // 仅在没有新增观测、跨日、重置或过期的区间内移动当前分段的右端点。
    pub(crate) fn advance_clock(&mut self, previous: Timestamp, now: Timestamp) {
        for day in std::iter::once(&mut self.today).chain(self.recent_days.last_mut()) {
            if let Some(last) = day.quota_segments.as_mut().and_then(|s| s.last_mut())
                && last.ends_at == previous
            {
                last.ends_at = now;
            }
        }
        if let Some(day) = self
            .current_cycle
            .as_mut()
            .and_then(|c| c.daily_usage.as_mut())
            .and_then(|s| s.last_mut())
            && day.ends_at == previous
        {
            day.ends_at = now;
        }
    }
}
