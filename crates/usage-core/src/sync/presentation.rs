use super::cache::same_content;
use super::protocol::{DayDocument, Entry};
use super::{Coverage, DeviceUsage, LocalUsageData, SyncDevice, SyncState, UsagePresentation};
use crate::model::{QuotaCycle, QuotaSnapshot, StoredUsageEvent, UsageSnapshot, local_day};
use crate::reconcile::{self, SnapshotInput};
use chrono::{NaiveDate, TimeZone};
use std::collections::{BTreeMap, HashMap, HashSet, hash_map};

#[derive(Default)]
struct DeviceRecords {
    device: Option<SyncDevice>,
    updated_at: Option<i64>,
    coverage: Vec<Coverage>,
    events: Vec<StoredUsageEvent>,
}

pub(super) fn build<'a>(
    local: &LocalUsageData,
    current: &SyncDevice,
    documents: impl IntoIterator<Item = &'a DayDocument>,
    entries: impl IntoIterator<Item = &'a Entry>,
    sync: SyncState,
    timezone: &impl TimeZone,
) -> UsagePresentation {
    let mut devices = BTreeMap::<String, DeviceRecords>::new();
    let mut remote_quotas = Vec::new();
    let mut announced = BTreeMap::new();
    for entry in entries {
        observe_device(&mut devices, &entry.device, entry.updated_at);
        announced.insert((&entry.device.id, entry.day), entry);
    }
    for document in documents {
        let upload = &document.upload;
        let device = observe_device(&mut devices, &upload.device, document.updated_at);
        if announced
            .get(&(&upload.device.id, upload.day))
            .is_some_and(|entry| same_content(document, entry))
        {
            device.coverage.push(upload.coverage);
        }
        device.events.extend(
            upload
                .events
                .iter()
                .filter_map(|event| event.stored(timezone))
                .filter(|event| {
                    local.history_start <= event.occurred_at && event.occurred_at <= local.now
                }),
        );
        remote_quotas.extend(upload.quota_snapshots.iter().cloned());
    }
    let own = devices.remove(&current.id).unwrap_or_default();
    let local_events: Vec<_> = local
        .events
        .iter()
        .cloned()
        .filter_map(|mut event| {
            event.local_day = local_day(event.occurred_at, timezone)?;
            Some(event)
        })
        .collect();
    let mut compatible = true;
    let local_signatures: HashSet<_> = local_events
        .iter()
        .map(|event| event.signature.as_slice())
        .collect();
    let overlapping_own = own
        .events
        .into_iter()
        .filter(|event| local_signatures.contains(event.signature.as_slice()));
    let (own_events, _) = unique_events(
        local_events.iter().cloned().chain(overlapping_own),
        None,
        &mut compatible,
    );
    for device in devices.values_mut() {
        (device.events, _) =
            unique_events(std::mem::take(&mut device.events), None, &mut compatible);
    }
    let all_events = own_events.iter().cloned().chain(
        devices
            .values()
            .flat_map(|device| device.events.iter().cloned()),
    );
    let today = local_day(local.now, timezone);
    let (combined_events, duplicate_tokens) = unique_events(all_events, today, &mut compatible);

    let quota_history = merged_quota_history(local, remote_quotas);
    let reference = quota_history.iter().rev().find(|quota| {
        local
            .snapshot
            .quota
            .as_ref()
            .is_none_or(|header| header.limit_id == quota.limit_id)
    });
    let boundaries = reference.map_or_else(Vec::new, |quota| {
        reconcile::shared_cycles(quota, &quota_history)
    });
    // 保留未同步时使用的本机口径和最新主动额度；日期和周期按当前查看端的时区重算。
    let shared_snapshot = |events: &[StoredUsageEvent]| {
        snapshot(
            local,
            events,
            reference,
            &quota_history,
            &boundaries,
            timezone,
        )
    };
    let local_snapshot = shared_snapshot(&local_events);
    let combined_snapshot = if compatible {
        shared_snapshot(&combined_events)
    } else {
        local_snapshot.clone()
    };
    let device_rows = std::iter::once(DeviceUsage {
        device: current.clone(),
        is_local: true,
        updated_at: Some(local.snapshot.last_updated_at),
        snapshot: local_snapshot,
        coverage: local.coverage.into_iter().collect(),
    })
    .chain(devices.into_values().map(|row| DeviceUsage {
        device: row.device.expect("all device rows have an identity"),
        is_local: false,
        updated_at: row.updated_at.map(|time| time as f64),
        snapshot: shared_snapshot(&row.events),
        coverage: merge_coverage(row.coverage),
    }))
    .collect();
    UsagePresentation {
        snapshot: combined_snapshot,
        devices: device_rows,
        combined_available: compatible && !sync.awaiting_first_manifest,
        sync,
        duplicate_tokens: if compatible { duplicate_tokens } else { 0 },
    }
}

fn observe_device<'a>(
    devices: &'a mut BTreeMap<String, DeviceRecords>,
    device: &SyncDevice,
    updated_at: i64,
) -> &'a mut DeviceRecords {
    let row = devices.entry(device.id.clone()).or_default();
    if row.updated_at.is_none_or(|time| updated_at > time) {
        row.updated_at = Some(updated_at);
        row.device = Some(device.clone());
    }
    row
}

fn unique_events(
    events: impl IntoIterator<Item = StoredUsageEvent>,
    duplicate_day: Option<NaiveDate>,
    compatible: &mut bool,
) -> (Vec<StoredUsageEvent>, i64) {
    let mut unique = HashMap::<Vec<u8>, (StoredUsageEvent, bool)>::new();
    let mut duplicate_tokens = 0_i64;
    for event in events {
        match unique.entry(event.signature.clone()) {
            hash_map::Entry::Vacant(entry) => {
                entry.insert((event, false));
            }
            hash_map::Entry::Occupied(mut entry) => {
                let (first, model_conflict) = entry.get_mut();
                // 同一签名沿用本地索引使用的毫秒精度。
                if (first.occurred_at * 1000.0).round() != (event.occurred_at * 1000.0).round()
                    || first.usage != event.usage
                {
                    *compatible = false;
                } else {
                    if Some(event.local_day) == duplicate_day {
                        duplicate_tokens = duplicate_tokens.saturating_add(event.usage.total());
                    }
                    if !*model_conflict && let Some(model) = event.model {
                        match first.model.as_ref() {
                            None => first.model = Some(model),
                            Some(first_model)
                                if duplicate_day.is_some() && first_model != &model =>
                            {
                                first.model = None;
                                *model_conflict = true;
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        }
    }
    (
        unique.into_values().map(|(event, _)| event).collect(),
        duplicate_tokens,
    )
}

fn merged_quota_history(local: &LocalUsageData, remote: Vec<QuotaSnapshot>) -> Vec<QuotaSnapshot> {
    let mut observations = HashMap::<(String, u64), Option<QuotaSnapshot>>::new();
    for quota in local
        .quota_history
        .iter()
        .cloned()
        .chain(remote)
        .filter(|quota| quota.fetched_at <= local.now)
    {
        let time = if quota.fetched_at == 0.0 {
            0
        } else {
            quota.fetched_at.to_bits()
        };
        let key = (quota.limit_id.clone(), time);
        match observations.entry(key) {
            hash_map::Entry::Vacant(entry) => {
                entry.insert(Some(quota));
            }
            hash_map::Entry::Occupied(mut entry) => {
                if entry.get().as_ref() != Some(&quota) {
                    entry.insert(None);
                }
            }
        }
    }
    // 账号观察用于周周期展示。八周历史之外的周期跨度或错位采样没有可用的边界。
    const DISPLAY_WINDOW: f64 = 8.0 * 7.0 * 86_400.0;
    let mut quotas: Vec<_> = observations
        .into_values()
        .flatten()
        .filter(|quota| {
            quota.resets_at.max(quota.fetched_at) - quota.starts_at.min(quota.fetched_at)
                <= DISPLAY_WINDOW
        })
        .collect();
    quotas.sort_unstable_by(|a, b| {
        a.fetched_at
            .total_cmp(&b.fetched_at)
            .then_with(|| a.limit_id.cmp(&b.limit_id))
    });
    quotas
}

fn snapshot(
    local: &LocalUsageData,
    events: &[StoredUsageEvent],
    quota: Option<&QuotaSnapshot>,
    quota_history: &[QuotaSnapshot],
    boundaries: &[QuotaCycle],
    timezone: &impl TimeZone,
) -> UsageSnapshot {
    let mut cycles = boundaries.to_vec();
    reconcile::recalculate_cycle_usage(&mut cycles, events);
    let mut snapshot = reconcile::snapshot(
        SnapshotInput {
            now: local.now,
            quota,
            events,
            official_days: &[],
            cycles: &cycles,
            last_updated_at: local.snapshot.last_updated_at,
            quota_history,
            failed_sources: &local.failed_sources,
        },
        timezone,
    );
    snapshot.quota = local.snapshot.quota.clone();
    snapshot.quota_refresh_failed = local.snapshot.quota_refresh_failed;
    snapshot.status = local.snapshot.status;
    snapshot
}

fn merge_coverage(mut parts: Vec<Coverage>) -> Vec<Coverage> {
    parts.sort_unstable_by_key(|part| (part.from_ms, part.to_ms));
    let mut result: Vec<Coverage> = Vec::new();
    for part in parts {
        if let Some(last) = result.last_mut()
            && part.from_ms <= last.to_ms
        {
            last.to_ms = last.to_ms.max(part.to_ms);
        } else {
            result.push(part);
        }
    }
    result
}
