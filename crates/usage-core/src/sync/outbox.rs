use super::protocol::{DAY_MS, SyncEvent, Upload, day_start, quota_order, utc_day};
use super::{Coverage, LocalUsageData, SyncDevice};
use crate::model::{QuotaSnapshot, StoredUsageEvent};
use anyhow::Result;
use chrono::NaiveDate;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

// 每个引擎的设备身份固定。只留上一版本的原始数据引用和每日指纹，按需生成协议对象。
#[derive(Default)]
pub(super) struct Outbox {
    events: Arc<Vec<StoredUsageEvent>>,
    quotas: Arc<Vec<QuotaSnapshot>>,
    pub days: BTreeMap<NaiveDate, Batch>,
    #[cfg(test)]
    pub hashed: usize,
}

pub(super) struct Batch {
    pub coverage: Coverage,
    pub fingerprint: String,
    events: Range<usize>,
    quotas: Range<usize>,
}

impl Outbox {
    pub fn prepare(&mut self, local: &LocalUsageData, device: &SyncDevice) -> Result<()> {
        let mut next = Self {
            events: local.events.clone(),
            quotas: local.quota_history.clone(),
            ..Self::default()
        };
        for coverage in local.verified_coverage() {
            let (Some(first), Some(last)) = (
                utc_day(coverage.from_ms),
                utc_day(coverage.to_ms.saturating_sub(1)),
            ) else {
                continue;
            };
            for day in first.iter_days().take_while(|day| *day <= last) {
                let start = day_start(day)?;
                let from = start.max(coverage.from_ms);
                let end = start + DAY_MS;
                // 数据库按观测时间升序提供两个切片。当天较新的主动额度可独立于扫描水位上传。
                let events = |ms: i64| {
                    next.events
                        .partition_point(|event| (event.occurred_at * 1000.).round() < ms as f64)
                };
                let quotas = |ms: i64| {
                    next.quotas
                        .partition_point(|q| (q.fetched_at * 1000.).floor() < ms as f64)
                };
                let mut batch = Batch {
                    coverage: Coverage {
                        from_ms: from,
                        to_ms: end.min(coverage.to_ms),
                    },
                    events: events(from)..events(end),
                    quotas: quotas(from)..quotas(end),
                    fingerprint: String::new(),
                };
                let prior = self.days.get(&day).filter(|old| {
                    same_slice(&self.events, &old.events, &next.events, &batch.events)
                        && same_slice(&self.quotas, &old.quotas, &next.quotas, &batch.quotas)
                });
                batch.fingerprint = if let Some(old) = prior {
                    old.fingerprint.clone()
                } else {
                    #[cfg(test)]
                    {
                        next.hashed += 1;
                    }
                    next.document(device, day, &batch, false).fingerprint()?
                };
                next.days.insert(day, batch);
            }
        }
        *self = next;
        Ok(())
    }

    pub fn document(
        &self,
        device: &SyncDevice,
        day: NaiveDate,
        batch: &Batch,
        coverage_only: bool,
    ) -> Upload {
        let mut upload = Upload {
            protocol_version: 1,
            device: device.clone(),
            day,
            coverage: batch.coverage,
            events: Vec::new(),
            quota_snapshots: Vec::new(),
        };
        if !coverage_only {
            upload.events = self.events[batch.events.clone()]
                .iter()
                .map(SyncEvent::from)
                .collect();
            upload.events.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            upload.quota_snapshots = self.quotas[batch.quotas.clone()].to_vec();
            upload.quota_snapshots.sort_unstable_by(quota_order);
        }
        upload
    }
}

fn same_slice<T: PartialEq>(
    a: &Arc<Vec<T>>,
    left: &Range<usize>,
    b: &Arc<Vec<T>>,
    right: &Range<usize>,
) -> bool {
    (left == right && Arc::ptr_eq(a, b)) || a[left.clone()] == b[right.clone()]
}
