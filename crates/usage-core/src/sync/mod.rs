use crate::model::{FailureSource, QuotaSnapshot, StoredUsageEvent, Timestamp, UsageSnapshot};
use serde::Serialize;
use std::collections::HashSet;

mod cache;
mod client;
mod presentation;
mod protocol;
pub use client::{SyncEngine, probe_sync_connection};
pub use protocol::{Coverage, SyncConfig, SyncDevice, SyncPlatform};
pub(crate) use protocol::{ceil_millis, floor_millis};

#[cfg(test)]
use protocol::{DayDocument, SyncEvent, Upload, utc_day};
#[cfg(test)]
mod tests;

/// An export from the local SQLite store. The server cache is never consulted here.
pub struct LocalUsageData {
    pub now: Timestamp,
    pub snapshot: UsageSnapshot,
    pub events: Vec<StoredUsageEvent>,
    pub quota_history: Vec<QuotaSnapshot>,
    pub failed_sources: HashSet<FailureSource>,
    pub coverage: Option<Coverage>,
    pub history_start: Timestamp,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub configured: bool,
    pub syncing: bool,
    pub awaiting_first_manifest: bool,
    pub last_success_at: Option<Timestamp>,
    pub error: Option<String>,
    pub pending_days: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUsage {
    pub device: SyncDevice,
    pub is_local: bool,
    pub updated_at: Option<Timestamp>,
    pub snapshot: UsageSnapshot,
    pub coverage: Vec<Coverage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePresentation {
    pub snapshot: UsageSnapshot,
    pub devices: Vec<DeviceUsage>,
    pub sync: SyncState,
    pub combined_available: bool,
    /// Deduplicated Token count for the current local calendar day.
    pub duplicate_tokens: i64,
}

impl UsagePresentation {
    pub fn local(snapshot: UsageSnapshot) -> Self {
        Self {
            snapshot,
            devices: Vec::new(),
            sync: SyncState::default(),
            combined_available: false,
            duplicate_tokens: 0,
        }
    }
}
