use super::cache::same_content;
use super::protocol::{DayDocument, Entry};
use super::{Coverage, DeviceUsage, LocalUsageData, SyncDevice, SyncState, UsagePresentation};
use crate::model::{QuotaCycle, QuotaSnapshot, StoredUsageEvent, UsageSnapshot, local_day};
use crate::reconcile::{self, SnapshotInput};
use chrono::{Local, TimeZone};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, hash_map};
use std::sync::Arc;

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
    // 本机投影已经按时间排序，并按当前时区标记日期；通常可以直接借用。
    let local_events = if local
        .events
        .is_sorted_by(|a, b| a.occurred_at <= b.occurred_at)
        && local
            .events
            .iter()
            .all(|e| local_day(e.occurred_at, timezone) == Some(e.local_day))
    {
        Cow::Borrowed(local.events.as_slice())
    } else {
        let mut events: Vec<_> = local
            .events
            .iter()
            .cloned()
            .filter_map(|mut e| {
                e.local_day = local_day(e.occurred_at, timezone)?;
                Some(e)
            })
            .collect();
        events.sort_unstable_by(|a, b| a.occurred_at.total_cmp(&b.occurred_at));
        Cow::Owned(events)
    };
    let mut compatible = true;
    let combined_events = if own.events.is_empty() && devices.values().all(|d| d.events.is_empty())
    {
        None
    } else {
        let local_signatures: HashSet<_> = local_events
            .iter()
            .map(|event| event.signature.as_slice())
            .collect();
        let overlapping_own = own
            .events
            .into_iter()
            .filter(|event| local_signatures.contains(event.signature.as_slice()));
        let own_events = unique_events(
            local_events.iter().cloned().chain(overlapping_own),
            false,
            &mut compatible,
        );
        for device in devices.values_mut() {
            device.events =
                unique_events(std::mem::take(&mut device.events), false, &mut compatible);
        }
        let all_events = own_events.iter().cloned().chain(
            devices
                .values()
                .flat_map(|device| device.events.iter().cloned()),
        );
        Some(unique_events(all_events, true, &mut compatible))
    };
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
    let combined_snapshot = if compatible && let Some(combined) = combined_events {
        shared_snapshot(&combined)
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
    let mut view = UsagePresentation {
        snapshot: combined_snapshot,
        devices: device_rows,
        combined_available: compatible && !sync.awaiting_first_manifest,
        sync,
    };
    view.refresh_readings(Some(local), timezone);
    view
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
    cross_device: bool,
    compatible: &mut bool,
) -> Vec<StoredUsageEvent> {
    let mut unique = HashMap::<Vec<u8>, (StoredUsageEvent, bool)>::new();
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
                    if !*model_conflict && let Some(model) = event.model {
                        match first.model.as_ref() {
                            None => first.model = Some(model),
                            Some(first_model) if cross_device && first_model != &model => {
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
    let mut result: Vec<_> = unique.into_values().map(|(event, _)| event).collect();
    result.sort_unstable_by(|a, b| a.occurred_at.total_cmp(&b.occurred_at));
    result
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
    const DISPLAY_WINDOW: f64 = crate::model::HISTORY_DAYS as f64 * 86_400.0;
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

pub struct RemoteSnapshot {
    current: SyncDevice,
    pub state: SyncState,
    rows: Vec<(Entry, Option<Arc<DayDocument>>)>,
    cached: Option<CombinedView>,
}

struct CombinedView {
    events: Arc<Vec<StoredUsageEvent>>,
    quotas: Arc<Vec<QuotaSnapshot>>,
    observed: f64,
    expires: f64,
    start: f64,
    result: UsagePresentation,
}

impl RemoteSnapshot {
    pub(super) fn new(
        current: SyncDevice,
        state: SyncState,
        rows: impl Iterator<Item = (Entry, Option<Arc<DayDocument>>)>,
    ) -> Self {
        Self {
            current,
            state,
            rows: rows.collect(),
            cached: None,
        }
    }

    pub fn presentation(&mut self, local: &LocalUsageData) -> UsagePresentation {
        // 事件和额度观测均由本机投影共享。失效边界之外，即使数据未变也必须重算。
        if let Some(cache) = self.cached.as_mut()
            && Arc::ptr_eq(&cache.events, &local.events)
            && Arc::ptr_eq(&cache.quotas, &local.quota_history)
            && cache.start == local.history_start
            && cache.observed <= local.now
            && local.now < cache.expires
        {
            let view = &mut cache.result;
            view.snapshot.advance_clock(cache.observed, local.now);
            for device in &mut view.devices {
                device.snapshot.advance_clock(cache.observed, local.now);
                if device.is_local {
                    device.coverage = local.coverage.into_iter().collect();
                }
            }
            view.sync = self.state.clone();
            view.refresh_readings(Some(local), &Local);
            cache.observed = local.now;
            return view.clone();
        }
        let first =
            crate::model::floor_millis(local.history_start).and_then(super::protocol::utc_day);
        let rows = self
            .rows
            .iter()
            .filter(|(entry, _)| first.is_none_or(|start| entry.day >= start));
        let documents = rows.clone().filter_map(|(_, doc)| doc.as_deref());
        let result = build(
            local,
            &self.current,
            documents.clone(),
            rows.map(|(entry, _)| entry),
            self.state.clone(),
            &Local,
        );
        let expires = documents
            .flat_map(|doc| {
                doc.upload
                    .events
                    .iter()
                    .map(|e| e.occurred_at_ms as f64 / 1000.0)
                    .chain(doc.upload.quota_snapshots.iter().flat_map(|q| {
                        [
                            q.fetched_at,
                            q.starts_at,
                            q.resets_at,
                            (q.fetched_at + crate::model::NEARBY_READING_SECONDS).next_up(),
                        ]
                    }))
            })
            .filter(|t| *t > local.now)
            .min_by(f64::total_cmp)
            .unwrap_or(f64::INFINITY);
        self.cached = Some(CombinedView {
            events: local.events.clone(),
            quotas: local.quota_history.clone(),
            observed: local.now,
            expires,
            start: local.history_start,
            result: result.clone(),
        });
        result
    }
}
