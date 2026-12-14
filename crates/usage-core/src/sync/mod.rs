use crate::model::Timestamp;
pub use crate::model::{Coverage, LocalUsageData};
pub use crate::presentation::{DeviceUsage, UsagePresentation};
use serde::Serialize;

mod cache;
mod client;
mod outbox;
mod presentation;
pub use presentation::RemoteSnapshot;
mod protocol;
pub use client::{SyncEngine, probe_sync_connection};
pub use protocol::{SyncConfig, SyncDevice, SyncPlatform};

#[cfg(test)]
use protocol::{DayDocument, SyncEvent, Upload, utc_day};
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub configured: bool,
    pub syncing: bool,
    pub awaiting_first_manifest: bool,
    pub last_success_at: Option<Timestamp>,
    pub last_manifest_at: Option<Timestamp>,
    pub upload_blocked: bool,
    pub error: Option<String>,
    pub pending_days: usize,
}
