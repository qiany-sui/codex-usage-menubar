use super::*;
use crate::model::QuotaCycle;
use crate::store::Revision;
use chrono::FixedOffset;

pub(super) struct Projection {
    pub data: LocalUsageData,
    version: Revision,
    cycles: Vec<QuotaCycle>,
    zone: FixedOffset,
    next_observation: Option<Timestamp>,
    expires: Timestamp,
}

pub(crate) fn quota_history(
    store: &Store,
    from: Timestamp,
    to: Timestamp,
    limit_id: &str,
) -> Result<Vec<QuotaSnapshot>> {
    let mut merged =
        reconcile::reconciled_session_quota_history(store.quota_readings(to, limit_id)?);
    // 筛完补采读数再取有效前驱，保证重置和跨夜判断仍有锚点。
    let skip = merged
        .partition_point(|q| q.fetched_at < from)
        .saturating_sub(1);
    merged.drain(..skip);
    Ok(merged)
}

pub(crate) fn prune_local_usage(
    store: &mut Store,
    cutoff: Timestamp,
    indexer: &SessionIndexer,
) -> Result<()> {
    let mut anchors = Vec::new();
    for id in store.quota_ids()? {
        let history = quota_history(store, cutoff, 64_092_211_200.0, &id)?;
        let predecessor = history.first().map_or(cutoff, |q| q.fetched_at.min(cutoff));
        anchors.push((id, predecessor));
    }
    store.prune_before(cutoff, &anchors, &indexer.retained_files(cutoff))
}

impl UsageService {
    pub(super) fn history_start(
        &self,
        now: Timestamp,
        quota: Option<&QuotaSnapshot>,
    ) -> Result<Timestamp> {
        let start = local_window_start(now).context("invalid local history date")?;
        let quota_start = quota
            .filter(|q| crate::model::is_weekly(q.window_duration_minutes))
            .map_or(start, |q| {
                q.starts_at
                    - CYCLE_HISTORY_COUNT as f64 * q.window_duration_minutes as Timestamp * 60.0
            });
        let oldest = self
            .store
            .cycles()?
            .first()
            .map_or(start, |cycle| cycle.starts_at);
        Ok(start.min(quota_start).min(oldest))
    }

    pub(super) fn project(&mut self, now: Timestamp) -> Result<&Projection> {
        let local = instant(now).context("invalid clock")?.with_timezone(&Local);
        let version = self.store.revision();
        let state = self.store.refresh_state()?;
        let quota = self.store.latest_quota_at(now)?;
        let start = self.history_start(now, quota.as_ref())?;
        let same_window = self.projection.as_ref().filter(|old| {
            old.zone == *local.offset()
                && old.data.now <= now
                && old.next_observation.is_none_or(|next| now < next)
                && start >= old.data.history_start
                && old
                    .data
                    .events
                    .first()
                    .is_none_or(|e| e.occurred_at >= start)
        });
        let previous = same_window.filter(|old| old.version.events == version.events);
        let reusable = previous.is_some_and(|old| {
            old.version == version
                && old.data.failed_sources == state.failed_sources
                && old.data.snapshot.today.day == local.date_naive()
                && (now == old.data.now || old.data.snapshot.can_advance_clock())
                && old
                    .data
                    .quota_history
                    .first()
                    .is_none_or(|q| q.fetched_at >= start)
                && now < old.expires
        });
        if reusable {
            let cached = self.projection.as_mut().unwrap();
            cached.data.snapshot.advance_clock(cached.data.now, now);
            cached.data.now = now;
            cached.data.history_start = start;
            return Ok(cached);
        }

        let events = if let Some(old) = previous {
            Arc::clone(&old.data.events)
        } else {
            // 单次纯插入只重读最早新增时刻起的记录，包含同毫秒的并列事件和迟到数据。
            // 跨越多个提交、原地改写或补正旧值时统一回退整段查询。
            let (prefix, from) = match (same_window, version.inserted_from) {
                (Some(old), Some(first)) if old.version.events + 1 == version.events => {
                    let count = old
                        .data
                        .events
                        .partition_point(|event| event.occurred_at < first);
                    (&old.data.events[..count], first.max(start))
                }
                _ => (&[][..], start),
            };
            let mut events = self.store.events(from, now.next_up())?;
            for event in &mut events {
                event.local_day =
                    local_day(event.occurred_at, &Local).context("invalid event date")?;
            }
            if prefix.is_empty() {
                Arc::new(events)
            } else {
                let mut combined = Vec::with_capacity(prefix.len() + events.len());
                combined.extend_from_slice(prefix);
                combined.append(&mut events);
                Arc::new(combined)
            }
        };
        let active = self.store.active_quota_history(start, now)?;
        let mut cycles = self.store.cycles()?;
        let mut history = Vec::new();
        if let Some(quota) = &quota {
            history = quota_history(&self.store, start, now, &quota.limit_id)?;
            cycles = reconcile::update_cycles(&cycles, quota, &events, &active);
        }
        let last_updated_at = quota
            .iter()
            .map(|q| q.fetched_at)
            .chain(events.last().map(|event| event.occurred_at))
            .max_by(Timestamp::total_cmp)
            .unwrap_or(now);
        let snapshot = reconcile::snapshot(
            SnapshotInput {
                now,
                quota: quota.as_ref(),
                events: &events,
                cycles: &cycles,
                last_updated_at,
                quota_history: &history,
                failed_sources: &state.failed_sources,
            },
            &Local,
        );
        let expires = quota
            .iter()
            .chain(history.last())
            .flat_map(|q| {
                [
                    q.starts_at,
                    q.resets_at,
                    q.fetched_at + NEARBY_READING_SECONDS,
                    (q.fetched_at + NEARBY_READING_SECONDS).next_up(),
                ]
            })
            .chain(cycles.iter().flat_map(|c| [c.starts_at, c.ends_at]))
            .filter(|&time| time > now)
            .min_by(f64::total_cmp)
            .unwrap_or(f64::INFINITY);
        let session_hints = history
            .into_iter()
            .filter(|q| {
                q.fetched_at >= start
                    && active
                        .binary_search_by(|a| a.fetched_at.total_cmp(&q.fetched_at))
                        .is_err()
            })
            .collect();
        let projection = Projection {
            data: LocalUsageData {
                now,
                snapshot,
                events,
                quota_history: Arc::new(active),
                session_hints: Arc::new(session_hints),
                failed_sources: state.failed_sources,
                coverage: None,
                verified_ranges: Vec::new(),
                history_start: start,
            },
            cycles,
            version,
            zone: *local.offset(),
            next_observation: self.store.next_observation(now)?,
            expires,
        };
        Ok(self.projection.insert(projection))
    }

    pub(super) fn finish_refresh(&mut self, now: Timestamp) -> Result<UsageSnapshot> {
        let projection = self.project(now)?;
        let snapshot = projection.data.snapshot.clone();
        let cycles = projection.cycles.clone();
        if snapshot.quota.is_some() && cycles != self.store.cycles()? {
            self.store.replace_cycles(&cycles)?;
        }
        let cutoff = match &snapshot.quota {
            Some(quota) => retention_cutoff(&cycles, quota, now)?,
            // 尚无官方周期，给可能的九个最长周窗口留足 70 个完整自然日。
            None => local_day(now, &Local)
                .and_then(|day| day.checked_sub_days(Days::new(70)))
                .and_then(|day| reconcile::day_start(day, &Local))
                .map(|at| cycles.first().map_or(at, |old| at.min(old.starts_at))),
        };
        if let Some(cutoff) = cutoff
            && self.last_cleanup.is_none_or(|previous| cutoff != previous)
        {
            prune_local_usage(&mut self.store, cutoff, &self.indexer)?;
            self.retained_since = self.store.retained_since()?;
            self.last_cleanup = Some(cutoff);
        }
        Ok(snapshot)
    }
}

// 按查看端的自然日移动窗口，避免无额度时每毫秒变更一次覆盖起点、使统计缓存失效。
fn local_window_start(now: Timestamp) -> Option<Timestamp> {
    let day = local_day(now, &Local)?.checked_sub_days(Days::new(HISTORY_DAYS))?;
    reconcile::day_start(day, &Local)
}

// 保留至少 56 个完整自然日以及当前额度窗口前八周。展示截断或连续提前重置都不应缩短这个范围。
fn retention_cutoff(
    cycles: &[QuotaCycle],
    quota: &QuotaSnapshot,
    now: Timestamp,
) -> Result<Option<Timestamp>> {
    if !crate::model::is_weekly(quota.window_duration_minutes) {
        return Ok(None);
    }
    let Some(midnight) = local_window_start(now) else {
        return Ok(None);
    };
    let start =
        quota.starts_at - (HISTORY_DAYS / 7) as f64 * quota.window_duration_minutes as f64 * 60.;
    Ok(cycles
        .first()
        .map(|first| first.starts_at.min(midnight).min(start)))
}
