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
        Self::local_scan(snapshot, None)
    }

    pub fn local_scan(
        snapshot: UsageSnapshot,
        data: Option<&crate::model::LocalUsageData>,
    ) -> Self {
        let mut view = Self {
            snapshot,
            devices: Vec::new(),
            sync: SyncState::default(),
            combined_available: false,
        };
        view.refresh_readings(data, &chrono::Local);
        view
    }
}
