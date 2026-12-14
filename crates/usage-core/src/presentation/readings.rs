use super::*;
use crate::model::{
    FailureSource, LocalUsageData, Recording, SCAN_INTERVAL_SECONDS, TokenReading, ceil_millis,
    floor_millis, local_day,
};
use crate::reconcile::{day_start, next_day_start};
use chrono::{NaiveDate, TimeZone};
use std::collections::HashMap;

// 同一自然日可能跨两个周期。按展示区间分别计算覆盖和重复量。
#[derive(Hash, PartialEq, Eq)]
enum Period {
    Day(NaiveDate),
    Cycle(u64),
    Slice(u64, NaiveDate),
}

#[derive(Default)]
struct Contributions {
    tokens: i64,
    complete: usize,
    received: usize,
}

fn interval(from: Timestamp, to: Timestamp) -> Option<Coverage> {
    let from_ms = ceil_millis(from)?;
    let to_ms = floor_millis(to)?;
    (from_ms < to_ms).then_some(Coverage { from_ms, to_ms })
}

fn annotate(
    snapshot: &mut UsageSnapshot,
    now: Timestamp,
    timezone: &impl TimeZone,
    mut read: impl FnMut(Period, Option<Coverage>, i64) -> TokenReading,
) {
    for day in &mut snapshot.recent_days {
        let range = day_start(day.day, timezone)
            .zip(next_day_start(day.day, timezone))
            .and_then(|(start, (_, end))| interval(start, end.min(now)));
        day.reading = read(Period::Day(day.day), range, day.displayed_tokens);
        if day.day == snapshot.today.day {
            snapshot.today.reading = day.reading;
        }
    }
    for cycle in snapshot
        .current_cycle
        .iter_mut()
        .chain(&mut snapshot.cycle_history)
    {
        let id = cycle.starts_at.to_bits();
        cycle.reading = read(
            Period::Cycle(id),
            interval(cycle.starts_at, cycle.ends_at.min(now)),
            cycle.displayed_tokens,
        );
        for day in cycle.daily_usage.iter_mut().flatten() {
            day.reading = read(
                Period::Slice(id, day.day),
                interval(day.starts_at, day.ends_at.min(now)),
                day.displayed_tokens,
            );
        }
    }
}

fn classify(coverage: &[Coverage], range: Option<Coverage>, tokens: i64) -> Recording {
    // 连续的日分片已在进入展示层时合并。
    if let Some(range) = range {
        for part in coverage {
            if part.contains(range) {
                return Recording::Complete;
            }
            if part.from_ms < range.to_ms && range.from_ms < part.to_ms {
                return Recording::Partial;
            }
        }
    }
    if tokens > 0 {
        Recording::Partial
    } else {
        Recording::Missing
    }
}

impl UsagePresentation {
    pub(crate) fn refresh_readings(
        &mut self,
        local: Option<&LocalUsageData>,
        timezone: &impl TimeZone,
    ) {
        let now = local.map_or(self.snapshot.last_updated_at, |data| data.now);
        self.sync.upload_blocked =
            self.sync.configured && local.is_some_and(LocalUsageData::scan_failed);
        // 界面发布通常晚于整目录扫描。只对本机按最近成功扫描时刻判断，绝不延长上传范围。
        let scanned = local
            .and_then(|data| {
                let end = data.coverage?.to_ms;
                let time = end as f64 / 1000.0;
                ((0.0..=SCAN_INTERVAL_SECONDS).contains(&(now - time))
                    && local_day(time, timezone) == Some(self.snapshot.today.day)
                    && !data
                        .failed_sources
                        .contains(&FailureSource::SessionIndexing)
                    && data
                        .events
                        .last()
                        .is_none_or(|e| floor_millis(e.occurred_at).is_some_and(|t| t <= end)))
                .then_some(time)
            })
            .unwrap_or(now);
        if self.devices.is_empty() {
            let ranges = local.map_or(&[][..], LocalUsageData::verified_coverage);
            annotate(&mut self.snapshot, scanned, timezone, |_, range, tokens| {
                let coverage = classify(ranges, range, tokens);
                TokenReading {
                    coverage,
                    visible: tokens > 0 || coverage == Recording::Complete,
                    duplicate_tokens: 0,
                }
            });
            return;
        }
        let mut sums = HashMap::<Period, Contributions>::new();
        for device in &mut self.devices {
            annotate(
                &mut device.snapshot,
                if device.is_local { scanned } else { now },
                timezone,
                |period, range, tokens| {
                    let coverage = classify(&device.coverage, range, tokens);
                    let row = sums.entry(period).or_default();
                    row.tokens = row.tokens.saturating_add(tokens);
                    row.complete += usize::from(coverage == Recording::Complete);
                    row.received += usize::from(coverage != Recording::Missing);
                    TokenReading {
                        visible: tokens > 0 || coverage == Recording::Complete,
                        coverage,
                        duplicate_tokens: 0,
                    }
                },
            );
        }
        annotate(&mut self.snapshot, now, timezone, |period, _, tokens| {
            let row = sums.remove(&period).unwrap_or_default();
            let coverage = if row.complete > 0 && row.complete == self.devices.len() {
                Recording::Complete
            } else if row.received > 0 {
                Recording::Partial
            } else {
                Recording::Missing
            };
            let visible =
                self.combined_available && (tokens > 0 || coverage == Recording::Complete);
            TokenReading {
                visible,
                coverage,
                duplicate_tokens: if visible {
                    row.tokens.saturating_sub(tokens).max(0)
                } else {
                    0
                },
            }
        });
    }

    pub fn awaiting(
        snapshot: UsageSnapshot,
        device: SyncDevice,
        local: Option<&LocalUsageData>,
    ) -> Self {
        let mut view = Self::local(snapshot);
        view.sync.configured = true;
        view.sync.awaiting_first_manifest = true;
        view.devices.push(DeviceUsage {
            device,
            is_local: true,
            updated_at: None,
            snapshot: view.snapshot.clone(),
            coverage: local.map_or_else(Vec::new, |data| data.verified_coverage().to_vec()),
        });
        view.refresh_readings(local, &chrono::Local);
        view
    }
}
