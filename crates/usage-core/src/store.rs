use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate};
use rusqlite::{Connection, Row, TransactionBehavior, params};

use crate::model::{
    FailureSource, FileCursor, QuotaCycle, QuotaReading, QuotaSnapshot, RefreshState, Status,
    StoredUsageEvent, Timestamp, TokenBreakdown,
};

mod index;
pub(crate) use index::SessionCheckpoint;

const SCHEMA_VERSION: i64 = 3;
const FAILURE_SOURCES: [FailureSource; 3] = [
    FailureSource::AccountInitialization,
    FailureSource::RateLimits,
    FailureSource::SessionIndexing,
];

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub(crate) struct Revision {
    pub events: u64,
    // 仅表示最近一次事件版本递增时，能否确定新插入记录的时间下界。
    pub inserted_from: Option<Timestamp>,
    pub quotas: u64,
}

pub struct Store {
    connection: Connection,
    revision: Revision,
    #[cfg(test)]
    pub(crate) event_reads: std::cell::Cell<usize>,
    #[cfg(test)]
    pub(crate) last_read_from: std::cell::Cell<Option<Timestamp>>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path).context("open database")?;
        schema_version(&connection)?;
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
            )
            .context("configure database")?;
        let mut store = Self {
            connection,
            revision: Revision::default(),
            #[cfg(test)]
            event_reads: Default::default(),
            #[cfg(test)]
            last_read_from: Default::default(),
        };
        store.migrate().context("migrate schema")?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = schema_version(&tx)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(index::INDEX_SCHEMA)?;
        let has_session_source: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('quota_snapshots')
                           WHERE name = 'is_from_session')",
            [],
            |row| row.get(0),
        )?;
        if !has_session_source {
            tx.execute_batch(
                "ALTER TABLE quota_snapshots ADD COLUMN is_from_session INTEGER NOT NULL DEFAULT 0;
                 UPDATE file_cursors SET committed_offset = 0, previous_input_tokens = NULL,
                   previous_cached_input_tokens = NULL, previous_output_tokens = NULL;",
            )?;
        }
        if version < SCHEMA_VERSION {
            let has_model: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('usage_events') WHERE name = 'model')",
                [],
                |row| row.get(0),
            )?;
            if !has_model {
                tx.execute_batch(
                    "ALTER TABLE usage_events ADD COLUMN model TEXT;
                     ALTER TABLE file_cursors ADD COLUMN model TEXT;",
                )?;
            }
            // 重扫保留的日志以补齐旧事件，同时保留原来的去重签名。
            tx.execute_batch(
                "UPDATE file_cursors SET committed_offset = 0, previous_input_tokens = NULL,
                   previous_cached_input_tokens = NULL, previous_output_tokens = NULL, model = NULL;",
            )?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        index::migrate_origins(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn revision(&self) -> Revision {
        self.revision
    }

    pub(crate) fn next_observation(&self, now: Timestamp) -> Result<Option<Timestamp>> {
        Ok(self.connection.prepare_cached(
            "SELECT MIN(t) FROM (SELECT MIN(occurred_at) AS t FROM usage_events WHERE occurred_at > ?1
             UNION ALL SELECT MIN(fetched_at) FROM quota_snapshots WHERE fetched_at > ?1)"
        )?.query_row([now], |row|row.get(0))?)
    }

    pub fn checkpoint(&self) -> Result<()> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    #[cfg(test)]
    pub fn insert(&mut self, events: &[StoredUsageEvent]) -> Result<usize> {
        ensure!(events.iter().all(valid_event), "invalid usage event");
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = tx.total_changes();
        let inserted = insert_events(&tx, events, |_, _| Ok(()))?;
        let changed = tx.total_changes() != before;
        tx.commit()?;
        if changed {
            self.revision.events += 1;
            self.revision.inserted_from = None;
        }
        Ok(inserted)
    }

    #[cfg(test)]
    pub fn ingest(
        &mut self,
        events: &[StoredUsageEvent],
        quotas: &[QuotaSnapshot],
        cursor: &FileCursor,
    ) -> Result<usize> {
        let checkpoint = SessionCheckpoint {
            offset: cursor.committed_offset,
            digest: vec![0; 32],
            invalid: false,
            stamp: vec![0; 16],
        };
        self.ingest_session(
            events,
            &Default::default(),
            quotas,
            cursor,
            &checkpoint,
            false,
        )
        .map(|(inserted, _)| inserted)
    }

    pub fn events(&self, from: Timestamp, to: Timestamp) -> Result<Vec<StoredUsageEvent>> {
        ensure!(
            from.is_finite() && to.is_finite(),
            "invalid event query bounds"
        );
        #[cfg(test)]
        self.event_reads.set(self.event_reads.get() + 1);
        #[cfg(test)]
        self.last_read_from.set(Some(from));
        let mut statement = self.connection.prepare(
            "SELECT signature, occurred_at, local_day, input_tokens,
                    cached_input_tokens, output_tokens, model
             FROM usage_events
             WHERE occurred_at >= ? AND occurred_at < ?
               AND signature NOT IN (SELECT signature FROM event_conflicts)
               AND signature NOT IN (
                 SELECT o.signature FROM event_origins o WHERE o.active = 0
                 AND NOT EXISTS (SELECT 1 FROM event_origins a WHERE a.signature = o.signature AND a.active = 1)
               )
             ORDER BY occurred_at ASC, signature ASC;",
        )?;
        let mut rows = statement.query([from, to])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            let event = StoredUsageEvent {
                signature: row.get(0)?,
                occurred_at: row.get(1)?,
                local_day: read_day(row.get_ref(2)?.as_str()?)?,
                usage: read_usage(row, 3)?,
                model: row.get(6)?,
            };
            ensure!(valid_event(&event), "corrupt usage event");
            events.push(event);
        }
        Ok(events)
    }

    pub fn cursor(&self, path_hash: &[u8]) -> Result<Option<FileCursor>> {
        let mut statement = self.connection.prepare(
            "SELECT device_id, inode, committed_offset, previous_input_tokens,
                    previous_cached_input_tokens, previous_output_tokens, model
             FROM file_cursors WHERE path_hash = ?;",
        )?;
        let mut rows = statement.query([path_hash])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let previous_total = match (row.get(3)?, row.get(4)?, row.get(5)?) {
            (None, None, None) => None,
            (Some(input_tokens), Some(cached_input_tokens), Some(output_tokens)) => {
                Some(TokenBreakdown {
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                })
            }
            _ => anyhow::bail!("corrupt file cursor counters"),
        };
        let cursor = FileCursor {
            path_hash: path_hash.to_vec(),
            device_id: row.get(0)?,
            inode: row.get(1)?,
            committed_offset: row.get(2)?,
            previous_total,
            model: row.get(6)?,
        };
        ensure!(valid_cursor(&cursor), "corrupt file cursor");
        Ok(Some(cursor))
    }

    #[cfg(test)]
    pub fn save_cursor(&mut self, cursor: &FileCursor) -> Result<()> {
        ensure!(valid_cursor(cursor), "invalid file cursor");
        upsert_cursor(&self.connection, cursor)
    }

    pub fn save_quota(&mut self, quota: &QuotaSnapshot) -> Result<()> {
        ensure!(valid_quota(quota), "invalid quota");
        if save_quota(&self.connection, quota, false)? {
            self.revision.quotas += 1;
        } else {
            // v3 的时间主键无法同时保存两个 ID。同一时刻的重复观测保持幂等，冲突保留原值。
            ensure!(
                self.latest_quota_at(quota.fetched_at)?.as_ref() == Some(quota),
                "conflicting active quota observation"
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn latest_quota(&self) -> Result<Option<QuotaSnapshot>> {
        self.latest_quota_at(Timestamp::MAX)
    }

    pub(crate) fn latest_quota_at(&self, now: Timestamp) -> Result<Option<QuotaSnapshot>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT limit_id, used_percent, window_duration_minutes, starts_at, resets_at, fetched_at
             FROM quota_snapshots WHERE is_from_session = 0 AND fetched_at <= ? ORDER BY fetched_at DESC LIMIT 1;",
        )?;
        let mut rows = statement.query([now])?;
        rows.next()?.map(read_quota).transpose()
    }

    pub(crate) fn quota_readings(
        &self,
        to: Timestamp,
        limit_id: &str,
    ) -> Result<Vec<QuotaReading>> {
        let db = &self.connection;
        let mut statement = db.prepare(
        "SELECT limit_id, used_percent, window_duration_minutes, starts_at, resets_at, fetched_at, is_from_session
         FROM quota_snapshots WHERE limit_id = ? AND fetched_at <= ? ORDER BY fetched_at ASC;",
    )?;
        let mut rows = statement.query(params![limit_id, to])?;
        let mut readings = Vec::new();
        while let Some(row) = rows.next()? {
            readings.push(QuotaReading {
                quota: read_quota(row)?,
                is_from_session: row.get(6)?,
            });
        }
        Ok(readings)
    }

    pub(crate) fn active_quota_history(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<QuotaSnapshot>> {
        let mut statement = self.connection.prepare(
            "SELECT limit_id, used_percent, window_duration_minutes, starts_at, resets_at, fetched_at
             FROM quota_snapshots
             WHERE is_from_session = 0 AND fetched_at >= ? AND fetched_at <= ?
             ORDER BY fetched_at ASC;",
        )?;
        let mut rows = statement.query([from, to])?;
        let mut quotas = Vec::new();
        while let Some(row) = rows.next()? {
            quotas.push(read_quota(row)?);
        }
        Ok(quotas)
    }

    pub fn save_refresh_state(&mut self, state: &RefreshState) -> Result<()> {
        ensure!(valid_refresh_state(state), "invalid refresh state");
        let [account, rate_limits, session_indexing] =
            FAILURE_SOURCES.map(|source| state.failed_sources.contains(&source));
        self.connection.execute(
            "INSERT INTO refresh_state (
               singleton_id, last_successful_quota_refresh_at, last_successful_official_usage_refresh_at,
               consecutive_failure_count, account_initialization_failed, rate_limits_failed,
               official_usage_failed, session_indexing_failed
              ) VALUES (1, ?, NULL, ?, ?, ?, 0, ?)
             ON CONFLICT(singleton_id) DO UPDATE SET
               last_successful_quota_refresh_at = excluded.last_successful_quota_refresh_at,
               consecutive_failure_count = excluded.consecutive_failure_count,
               account_initialization_failed = excluded.account_initialization_failed,
               rate_limits_failed = excluded.rate_limits_failed,
               session_indexing_failed = excluded.session_indexing_failed;",
            params![state.last_successful_quota_refresh_at,
                    state.consecutive_failure_count, account, rate_limits, session_indexing],
        )?;
        Ok(())
    }

    pub fn refresh_state(&self) -> Result<RefreshState> {
        let mut statement = self.connection.prepare(
            "SELECT last_successful_quota_refresh_at,
                    consecutive_failure_count, account_initialization_failed, rate_limits_failed,
                    session_indexing_failed
             FROM refresh_state WHERE singleton_id = 1;",
        )?;
        let mut rows = statement.query([])?;
        let Some(row) = rows.next()? else {
            return Ok(RefreshState::default());
        };
        let mut state = RefreshState {
            last_successful_quota_refresh_at: row.get(0)?,
            consecutive_failure_count: row.get(1)?,
            failed_sources: Default::default(),
        };
        for (column, source) in (2_usize..).zip(FAILURE_SOURCES) {
            match row.get::<_, i64>(column)? {
                0 => (),
                1 => {
                    state.failed_sources.insert(source);
                }
                _ => anyhow::bail!("corrupt refresh failure flag"),
            }
        }
        ensure!(valid_refresh_state(&state), "corrupt refresh state");
        Ok(state)
    }

    pub fn replace_cycles(&mut self, cycles: &[QuotaCycle]) -> Result<()> {
        ensure!(
            cycles.len() <= crate::model::CYCLE_COUNT,
            "too many quota cycles ({})",
            cycles.len()
        );
        ensure!(cycles.iter().all(valid_cycle), "invalid quota cycle");
        let mut cycles = cycles.iter().collect::<Vec<_>>();
        cycles.sort_by(|a, b| a.starts_at.total_cmp(&b.starts_at));
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM quota_cycles;", [])?;
        {
            let mut statement = tx.prepare(
                "INSERT INTO quota_cycles (
                   starts_at, ends_at, input_tokens, cached_input_tokens, output_tokens,
                   displayed_tokens, status, boundary_is_estimated
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?);",
            )?;
            for cycle in cycles {
                let status = match cycle.status {
                    Status::LocalLive => "localLive",
                    Status::Stale => "stale",
                    Status::Unavailable => "unavailable",
                };
                statement.execute(params![
                    cycle.starts_at,
                    cycle.ends_at,
                    cycle.usage.input_tokens,
                    cycle.usage.cached_input_tokens,
                    cycle.usage.output_tokens,
                    cycle.displayed_tokens,
                    status,
                    cycle.boundary_is_estimated
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cycles(&self) -> Result<Vec<QuotaCycle>> {
        let mut statement = self.connection.prepare(
            "SELECT starts_at, ends_at, input_tokens, cached_input_tokens, output_tokens,
                    displayed_tokens, status, boundary_is_estimated
             FROM quota_cycles ORDER BY starts_at ASC;",
        )?;
        let mut rows = statement.query([])?;
        let mut cycles = Vec::new();
        while let Some(row) = rows.next()? {
            let status = match row.get_ref(6)?.as_str()? {
                // v3 旧状态仍能解码，展示时只使用事件汇总。
                "localLive" | "calibrated" | "partiallyCalibrated" => Status::LocalLive,
                "stale" => Status::Stale,
                "unavailable" => Status::Unavailable,
                _ => anyhow::bail!("corrupt quota cycle status"),
            };
            let cycle = QuotaCycle {
                reading: Default::default(),
                starts_at: row.get(0)?,
                ends_at: row.get(1)?,
                usage: read_usage(row, 2)?,
                displayed_tokens: row.get(5)?,
                status,
                boundary_is_estimated: row.get(7)?,
                quota_used_percent: None,
                last_recorded_quota: None,
                daily_usage: None,
            };
            ensure!(valid_cycle(&cycle), "corrupt quota cycle");
            cycles.push(cycle);
        }
        Ok(cycles)
    }

    pub(crate) fn quota_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .connection
            .prepare("SELECT DISTINCT limit_id FROM quota_snapshots;")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn prune_before(
        &mut self,
        events_before: Timestamp,
        anchors: &[(String, Timestamp)],
        retained_files: &std::collections::HashSet<Vec<u8>>,
    ) -> Result<()> {
        ensure!(events_before.is_finite(), "invalid usage prune cutoff");
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute(
            "DELETE FROM usage_events WHERE occurred_at < ?;",
            [events_before],
        )?;
        let mut statement = tx.prepare_cached(
            "DELETE FROM quota_snapshots
             WHERE limit_id = ?1 AND fetched_at < ?2 AND fetched_at != ?3 AND fetched_at NOT IN (
               SELECT MAX(fetched_at) FROM quota_snapshots
               WHERE limit_id = ?1 AND fetched_at < ?2 AND is_from_session = 0
               HAVING COUNT(*) > 0
             );",
        )?;
        let mut quota_removed = 0;
        for (limit_id, predecessor) in anchors {
            quota_removed += statement.execute(params![limit_id, events_before, predecessor])?;
        }
        drop(statement);
        if removed > 0 {
            // 与裁剪原子提交。即便旧日志已移走，回拨重启后也不能重新宣称这段历史完整。
            tx.execute(
                "INSERT INTO usage_retention (id,retained_since) VALUES (1,?)
                 ON CONFLICT(id) DO UPDATE SET retained_since=MAX(retained_since,excluded.retained_since)",
                [events_before],
            )?;
        }
        // 旧 Swift 记录没有来源标记。仍在扫描范围内的日志也需要保留游标，避免每次启动重读。
        {
            let mut candidates = tx.prepare(
                "SELECT c.path_hash FROM session_checkpoints c WHERE c.invalid=0
                 AND NOT EXISTS (SELECT 1 FROM event_origins o WHERE o.path_hash=c.path_hash)
                 AND NOT EXISTS (SELECT 1 FROM session_quota_origins o WHERE o.path_hash=c.path_hash)",
            )?;
            let mut remove = tx.prepare("DELETE FROM file_cursors WHERE path_hash=?")?;
            for hash in candidates.query_map([], |row| row.get::<_, Vec<u8>>(0))? {
                let hash = hash?;
                if !retained_files.contains(&hash) {
                    remove.execute([hash])?;
                }
            }
        }
        tx.execute(
            "DELETE FROM session_checkpoints WHERE NOT EXISTS (
                SELECT 1 FROM file_cursors f WHERE f.path_hash=session_checkpoints.path_hash
            )",
            [],
        )?;
        tx.commit()?;
        if removed != 0 {
            self.revision.events += 1;
            self.revision.inserted_from = None;
        }
        self.revision.quotas += u64::from(quota_removed != 0);
        Ok(())
    }
}

fn schema_version(db: &Connection) -> Result<i64> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version <= SCHEMA_VERSION,
        "unsupported usage database version {version}"
    );
    Ok(version)
}

fn insert_events(
    db: &Connection,
    events: &[StoredUsageEvent],
    mut on_insert: impl FnMut(&StoredUsageEvent, bool) -> Result<()>,
) -> Result<usize> {
    let mut insert = db.prepare_cached(
        "INSERT OR IGNORE INTO usage_events (
           signature, occurred_at, local_day, input_tokens, cached_input_tokens, output_tokens, model
         ) VALUES (?, ?, ?, ?, ?, ?, ?);",
    )?;
    let mut backfill = db.prepare_cached(
        "UPDATE usage_events SET model = ? WHERE signature = ? AND model IS NULL;",
    )?;
    let mut inserted = 0;
    for event in events {
        let changes = insert.execute(params![
            event.signature,
            event.occurred_at,
            event.local_day.to_string(),
            event.usage.input_tokens,
            event.usage.cached_input_tokens,
            event.usage.output_tokens,
            event.model,
        ])?;
        inserted += changes;
        on_insert(event, changes == 1)?;
        if changes == 0
            && let Some(model) = &event.model
        {
            backfill.execute(params![model, event.signature])?;
        }
    }
    Ok(inserted)
}

fn upsert_cursor(db: &Connection, cursor: &FileCursor) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO file_cursors (
           path_hash, device_id, inode, committed_offset, previous_input_tokens,
           previous_cached_input_tokens, previous_output_tokens, model
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(path_hash) DO UPDATE SET
           device_id = excluded.device_id, inode = excluded.inode, committed_offset = excluded.committed_offset,
           previous_input_tokens = excluded.previous_input_tokens,
           previous_cached_input_tokens = excluded.previous_cached_input_tokens,
           previous_output_tokens = excluded.previous_output_tokens, model = excluded.model;",
    )?.execute(params![
        cursor.path_hash, cursor.device_id, cursor.inode, cursor.committed_offset,
        cursor.previous_total.map(|total| total.input_tokens),
        cursor.previous_total.map(|total| total.cached_input_tokens),
        cursor.previous_total.map(|total| total.output_tokens), cursor.model,
    ])?;
    Ok(())
}

fn save_quota(db: &Connection, quota: &QuotaSnapshot, is_from_session: bool) -> Result<bool> {
    let changed=db.prepare_cached(
        "INSERT INTO quota_snapshots (
           fetched_at, limit_id, used_percent, window_duration_minutes, starts_at, resets_at, is_from_session
         ) VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(fetched_at) DO UPDATE SET
           limit_id = excluded.limit_id, used_percent = excluded.used_percent,
           window_duration_minutes = excluded.window_duration_minutes,
           starts_at = excluded.starts_at, resets_at = excluded.resets_at, is_from_session = excluded.is_from_session
         WHERE quota_snapshots.is_from_session = 1 AND (excluded.is_from_session = 0 OR (
           (excluded.limit_id,excluded.used_percent,excluded.window_duration_minutes,excluded.starts_at,excluded.resets_at)
             != (quota_snapshots.limit_id,quota_snapshots.used_percent,quota_snapshots.window_duration_minutes,
                 quota_snapshots.starts_at,quota_snapshots.resets_at) AND (
           (excluded.limit_id = quota_snapshots.limit_id
             AND excluded.window_duration_minutes = quota_snapshots.window_duration_minutes
             AND ABS(excluded.starts_at - quota_snapshots.starts_at) <= 60
             AND NOT (quota_snapshots.used_percent = 0 AND excluded.starts_at < quota_snapshots.starts_at)
             AND excluded.used_percent >= quota_snapshots.used_percent)
           OR (excluded.limit_id = quota_snapshots.limit_id
             AND excluded.window_duration_minutes = quota_snapshots.window_duration_minutes
             AND excluded.starts_at > quota_snapshots.starts_at
             AND (excluded.starts_at - quota_snapshots.starts_at > 60 OR excluded.used_percent = 0))
           OR (excluded.limit_id = 'codex' AND quota_snapshots.limit_id != 'codex')
         )));",
    )?.execute(params![quota.fetched_at, quota.limit_id, quota.used_percent,
        quota.window_duration_minutes, quota.starts_at, quota.resets_at, is_from_session])?;
    Ok(changed != 0)
}

fn read_quota(row: &Row<'_>) -> Result<QuotaSnapshot> {
    let quota = QuotaSnapshot {
        limit_id: row.get(0)?,
        used_percent: row.get(1)?,
        window_duration_minutes: row.get(2)?,
        starts_at: row.get(3)?,
        resets_at: row.get(4)?,
        fetched_at: row.get(5)?,
    };
    ensure!(valid_quota(&quota), "corrupt quota");
    Ok(quota)
}

fn read_day(text: &str) -> Result<NaiveDate> {
    let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").context("corrupt local day")?;
    ensure!(
        canonical_day(day) && day.to_string() == text,
        "corrupt local day"
    );
    Ok(day)
}

fn read_usage(row: &Row<'_>, first: usize) -> rusqlite::Result<TokenBreakdown> {
    Ok(TokenBreakdown {
        input_tokens: row.get(first)?,
        cached_input_tokens: row.get(first + 1)?,
        output_tokens: row.get(first + 2)?,
    })
}

fn canonical_day(day: NaiveDate) -> bool {
    (1..=9999).contains(&day.year())
}

fn valid_event(event: &StoredUsageEvent) -> bool {
    event.occurred_at.is_finite() && canonical_day(event.local_day) && event.usage.is_valid()
}

fn valid_cursor(cursor: &FileCursor) -> bool {
    cursor.committed_offset >= 0 && cursor.previous_total.is_none_or(TokenBreakdown::is_valid)
}

fn valid_quota(quota: &QuotaSnapshot) -> bool {
    quota.used_percent.is_finite()
        && quota.used_percent >= 0.0
        && quota.window_duration_minutes > 0
        && quota.starts_at.is_finite()
        && quota.resets_at.is_finite()
        && quota.fetched_at.is_finite()
}

fn valid_refresh_state(state: &RefreshState) -> bool {
    state.consecutive_failure_count >= 0
        && state
            .last_successful_quota_refresh_at
            .is_none_or(f64::is_finite)
}

fn valid_cycle(cycle: &QuotaCycle) -> bool {
    cycle.starts_at.is_finite()
        && cycle.ends_at.is_finite()
        && cycle.usage.is_valid()
        && cycle.displayed_tokens >= 0
        && cycle.ends_at >= cycle.starts_at
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS file_cursors (
      path_hash BLOB PRIMARY KEY NOT NULL,
      device_id INTEGER NOT NULL,
      inode INTEGER NOT NULL,
      committed_offset INTEGER NOT NULL,
      previous_input_tokens INTEGER,
      previous_cached_input_tokens INTEGER,
      previous_output_tokens INTEGER
    );

    CREATE TABLE IF NOT EXISTS usage_events (
      signature BLOB PRIMARY KEY NOT NULL,
      occurred_at REAL NOT NULL,
      local_day TEXT NOT NULL,
      input_tokens INTEGER NOT NULL CHECK(input_tokens >= 0),
      cached_input_tokens INTEGER NOT NULL CHECK(cached_input_tokens >= 0),
      output_tokens INTEGER NOT NULL CHECK(output_tokens >= 0)
    );

    CREATE INDEX IF NOT EXISTS usage_events_occurred_at ON usage_events(occurred_at);
    CREATE INDEX IF NOT EXISTS usage_events_local_day ON usage_events(local_day);

    CREATE TABLE IF NOT EXISTS official_usage_days (
      local_day TEXT PRIMARY KEY NOT NULL,
      tokens INTEGER NOT NULL CHECK(tokens >= 0),
      fetched_at REAL NOT NULL
    );

    CREATE TABLE IF NOT EXISTS quota_snapshots (
      fetched_at REAL PRIMARY KEY NOT NULL,
      limit_id TEXT NOT NULL,
      used_percent REAL NOT NULL,
      window_duration_minutes INTEGER NOT NULL,
      starts_at REAL NOT NULL,
      resets_at REAL NOT NULL
    );

    CREATE TABLE IF NOT EXISTS quota_cycles (
      starts_at REAL PRIMARY KEY NOT NULL,
      ends_at REAL NOT NULL,
      input_tokens INTEGER NOT NULL,
      cached_input_tokens INTEGER NOT NULL,
      output_tokens INTEGER NOT NULL,
      displayed_tokens INTEGER NOT NULL,
      status TEXT NOT NULL,
      boundary_is_estimated INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS refresh_state (
      singleton_id INTEGER PRIMARY KEY NOT NULL CHECK(singleton_id = 1),
      last_successful_quota_refresh_at REAL,
      last_successful_official_usage_refresh_at REAL,
      consecutive_failure_count INTEGER NOT NULL CHECK(consecutive_failure_count >= 0),
      account_initialization_failed INTEGER NOT NULL CHECK(account_initialization_failed IN (0, 1)),
      rate_limits_failed INTEGER NOT NULL CHECK(rate_limits_failed IN (0, 1)),
      official_usage_failed INTEGER NOT NULL CHECK(official_usage_failed IN (0, 1)),
      session_indexing_failed INTEGER NOT NULL CHECK(session_indexing_failed IN (0, 1))
    );";

#[cfg(test)]
mod tests;
