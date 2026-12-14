use crate::model::{Coverage, Timestamp, UsageSnapshot};
use crate::sync::{SyncDevice, SyncState};
use serde::Serialize;

mod device;
mod readings;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUsage {
    pub device: SyncDevice,
    pub is_local: bool,
    pub updated_at: Option<Timestamp>,
    #[serde(serialize_with = "device::serialize")]
    pub snapshot: UsageSnapshot,
    #[serde(skip)]
    pub coverage: Vec<Coverage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePresentation {
    pub snapshot: UsageSnapshot,
    pub devices: Vec<DeviceUsage>,
    pub sync: SyncState,
    pub combined_available: bool,
}

impl UsagePresentation {
    pub fn local(snapshot: UsageSnapshot) -> Self {
        Self {
            snapshot,
            devices: Vec::new(),
            sync: SyncState::default(),
            combined_available: false,
        }
    }
}
