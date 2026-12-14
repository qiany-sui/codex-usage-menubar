use super::{DayDocument, StoredUsageEvent, local_day, unique_events};
use chrono::{NaiveDate, TimeZone};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default)]
pub(super) struct EventIndex {
    // 同一设备同一天的正文由 v1 revision 唯一标识，覆盖时间单独更新。
    revisions: BTreeMap<(String, NaiveDate), String>,
    signatures: HashMap<Vec<u8>, f64>,
    pub(super) devices: BTreeMap<String, Vec<StoredUsageEvent>>,
    pub(super) combined: Vec<StoredUsageEvent>,
    pub(super) compatible: bool,
}

impl EventIndex {
    pub(super) fn update(
        &mut self,
        local: &[StoredUsageEvent],
        previous: Option<&[StoredUsageEvent]>,
        documents: &[&DayDocument],
        device_id: &str,
        window: std::ops::RangeInclusive<f64>,
        timezone: &impl TimeZone,
    ) {
        let revisions: BTreeMap<_, _> = documents
            .iter()
            .map(|doc| {
                (
                    (doc.upload.device.id.clone(), doc.upload.day),
                    doc.revision.clone(),
                )
            })
            .collect();
        let mut from = f64::NEG_INFINITY;
        if self.compatible
            && !self.revisions.is_empty()
            && let Some(old) = previous
        {
            // 先找最早变动的 UTC 日期。已确认的前缀不必再次解码、分配、排序。
            let changed_day = revisions
                .iter()
                .chain(&self.revisions)
                .filter(|(key, _)| revisions.get(*key) != self.revisions.get(*key))
                .map(|((_, day), _)| *day)
                .min();
            let local_change = first_change(old, local);
            let day = changed_day.into_iter().chain(local_change).min();
            let Some(day) = day else {
                return;
            };
            from = day.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() as f64;
        }
        self.revisions = revisions;
        self.compatible = true;
        for rows in self
            .devices
            .values_mut()
            .chain(std::iter::once(&mut self.combined))
        {
            rows.truncate(rows.partition_point(|e| e.occurred_at < from));
        }
        self.devices.retain(|_, events| !events.is_empty());
        let mut changed: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for doc in documents {
            let day = doc
                .upload
                .day
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .timestamp() as f64;
            if day < from {
                continue;
            }
            changed
                .entry(doc.upload.device.id.clone())
                .or_default()
                .extend(
                    doc.upload
                        .events
                        .iter()
                        .filter_map(|e| e.stored(timezone))
                        .filter(|e| window.contains(&e.occurred_at)),
                );
        }
        let own = changed.remove(device_id).unwrap_or_default();
        let suffix = &local[local.partition_point(|e| e.occurred_at < from)..];
        // 同一签名不能跨日。发现与缓存前缀重叠时回到全量校验，保留冲突及模型去重语义。
        self.signatures.retain(|_, at| *at < from);
        if suffix
            .iter()
            .chain(&own)
            .chain(changed.values().flatten())
            .any(|e| self.signatures.contains_key(e.signature.as_slice()))
        {
            return self.update(local, None, documents, device_id, window, timezone);
        }
        for event in suffix.iter().chain(&own).chain(changed.values().flatten()) {
            self.signatures
                .entry(event.signature.clone())
                .and_modify(|v| *v = v.min(event.occurred_at))
                .or_insert(event.occurred_at);
        }
        let signatures: HashSet<_> = suffix.iter().map(|e| e.signature.as_slice()).collect();
        let overlapping = own
            .iter()
            .filter(|e| signatures.contains(e.signature.as_slice()))
            .cloned();
        let own_events = unique_events(
            suffix.iter().cloned().chain(overlapping),
            false,
            &mut self.compatible,
        );
        for events in changed.values_mut() {
            *events = unique_events(std::mem::take(events), false, &mut self.compatible);
        }
        self.combined.extend(unique_events(
            own_events
                .into_iter()
                .chain(changed.values().flatten().cloned()),
            true,
            &mut self.compatible,
        ));
        for (id, rows) in changed {
            self.devices.entry(id).or_default().extend(rows);
        }
    }
}

fn first_change(old: &[StoredUsageEvent], next: &[StoredUsageEvent]) -> Option<NaiveDate> {
    if std::ptr::eq(old, next) {
        return None;
    }
    let split = old
        .iter()
        .zip(next)
        .position(|(a, b)| a != b)
        .unwrap_or(old.len().min(next.len()));
    old.get(split)
        .into_iter()
        .chain(next.get(split))
        .filter_map(|e| local_day(e.occurred_at, &chrono::Utc))
        .min()
}
