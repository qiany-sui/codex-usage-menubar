use super::*;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

// 仅新增可重建的索引元数据，Swift v3 原表和签名不变。没有来源行的旧事件始终保留。
pub(super) const INDEX_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS usage_retention (
        id INTEGER PRIMARY KEY CHECK(id=1), retained_since REAL NOT NULL
    );
    CREATE TABLE IF NOT EXISTS session_checkpoints (
        path_hash BLOB PRIMARY KEY NOT NULL, committed_offset INTEGER NOT NULL,
        digest BLOB NOT NULL, invalid INTEGER NOT NULL, stamp BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS event_origins (
        signature BLOB NOT NULL REFERENCES usage_events(signature) ON DELETE CASCADE,
        path_hash BLOB NOT NULL, estimated INTEGER NOT NULL, active INTEGER NOT NULL,
        input_tokens INTEGER, cached_input_tokens INTEGER, output_tokens INTEGER, model TEXT,
        PRIMARY KEY (signature, path_hash)
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS event_conflicts (
        signature BLOB PRIMARY KEY NOT NULL REFERENCES usage_events(signature) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS origins_by_file ON event_origins(path_hash);
    CREATE INDEX IF NOT EXISTS inactive_origins ON event_origins(signature) WHERE active = 0;
    CREATE TABLE IF NOT EXISTS session_quota_origins (
        fetched_at REAL NOT NULL REFERENCES quota_snapshots(fetched_at) ON DELETE CASCADE,
        path_hash BLOB NOT NULL, PRIMARY KEY (fetched_at, path_hash)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS quota_origins_by_file ON session_quota_origins(path_hash);
    CREATE TABLE IF NOT EXISTS session_quota_values (
        fetched_at REAL NOT NULL, path_hash BLOB NOT NULL, limit_id TEXT NOT NULL,
        used_percent REAL NOT NULL, window_duration_minutes INTEGER NOT NULL,
        starts_at REAL NOT NULL, resets_at REAL NOT NULL,
        PRIMARY KEY (fetched_at,path_hash,limit_id,used_percent,window_duration_minutes,starts_at,resets_at),
        FOREIGN KEY (fetched_at,path_hash) REFERENCES session_quota_origins ON DELETE CASCADE
    ) WITHOUT ROWID;
";

pub(super) fn migrate_origins(db: &Connection) -> Result<()> {
    let has_values: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('event_origins') WHERE name='input_tokens')",
        [],
        |row| row.get(0),
    )?;
    if !has_values {
        // 旧索引只存共用结果。保留已移走的日志，磁盘上仍有副本的签名需要重新核对。
        db.execute_batch(
            "ALTER TABLE event_origins ADD COLUMN input_tokens INTEGER;
             ALTER TABLE event_origins ADD COLUMN cached_input_tokens INTEGER;
             ALTER TABLE event_origins ADD COLUMN output_tokens INTEGER;
             ALTER TABLE event_origins ADD COLUMN model TEXT;
             UPDATE event_origins SET (input_tokens,cached_input_tokens,output_tokens,model) =
               (SELECT input_tokens,cached_input_tokens,output_tokens,model FROM usage_events e
                WHERE e.signature=event_origins.signature) WHERE active=1;
             INSERT OR IGNORE INTO session_quota_values
               SELECT fetched_at,path_hash,limit_id,used_percent,window_duration_minutes,starts_at,resets_at
               FROM session_quota_origins JOIN quota_snapshots USING(fetched_at) WHERE is_from_session=1;
             UPDATE session_checkpoints SET digest=X'' WHERE path_hash IN (
               SELECT path_hash FROM event_origins WHERE active=1 AND signature IN
                 (SELECT signature FROM event_origins WHERE active=1 GROUP BY signature HAVING COUNT(*)>1)
               UNION SELECT path_hash FROM session_quota_origins WHERE fetched_at IN
                 (SELECT fetched_at FROM session_quota_origins GROUP BY fetched_at HAVING COUNT(*)>1)
             );",
        )?;
    }
    Ok(())
}

pub(crate) struct SessionCheckpoint {
    pub offset: i64,
    pub digest: Vec<u8>,
    pub invalid: bool,
    pub stamp: Vec<u8>,
}

impl Store {
    pub(crate) fn retained_since(&self) -> Result<Option<Timestamp>> {
        Ok(self
            .connection
            .query_row(
                "SELECT retained_since FROM usage_retention WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn conflict_times(&self) -> Result<Vec<Timestamp>> {
        let mut query = self.connection.prepare_cached(
            // 前序累计值可能在另一个 UTC 日，核实前不能上传任一冲突副本涉及的用量。
            "SELECT occurred_at FROM event_origins JOIN usage_events USING(signature)
             WHERE active=1 AND path_hash IN (
                SELECT path_hash FROM event_origins WHERE active=1
                  AND signature IN (SELECT signature FROM event_conflicts)
             )",
        )?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn origin_times(&self, path_hash: &[u8]) -> Result<Vec<Timestamp>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT occurred_at FROM usage_events JOIN event_origins USING (signature)
             WHERE path_hash=?1 AND active=1
             UNION ALL SELECT fetched_at FROM session_quota_origins WHERE path_hash=?1",
        )?;
        Ok(statement
            .query_map([path_hash], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn session_checkpoint(&self, hash: &[u8]) -> Result<Option<SessionCheckpoint>> {
        Ok(self.connection.prepare_cached(
            "SELECT committed_offset, digest, invalid, stamp FROM session_checkpoints WHERE path_hash = ?"
        )?.query_row([hash], |row| Ok(SessionCheckpoint {
            offset: row.get(0)?, digest: row.get(1)?, invalid: row.get(2)?, stamp:row.get(3)?
        })).optional()?)
    }

    pub(crate) fn ingest_session(
        &mut self,
        events: &[StoredUsageEvent],
        estimated: &HashSet<Vec<u8>>,
        quotas: &[QuotaSnapshot],
        cursor: &FileCursor,
        checkpoint: &SessionCheckpoint,
        rewritten: bool,
    ) -> Result<(usize, bool)> {
        ensure!(
            events.iter().all(valid_event)
                && quotas.iter().all(valid_quota)
                && valid_cursor(cursor),
            "invalid session records"
        );
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = tx.total_changes();
        let mut affected = HashSet::new();
        if rewritten {
            // 同一文件改写只撤回本次仍有效的来源。即使新文件已不含该签名，也要恢复其它副本的值。
            let mut withdraw = tx.prepare_cached(
                "UPDATE event_origins SET active=0 WHERE path_hash=? AND active=1 RETURNING signature",
            )?;
            for signature in withdraw.query_map([&cursor.path_hash], |row| row.get(0))? {
                affected.insert(signature?);
            }
        }
        let mut legacy_conflict = false;
        let inserted = insert_events(&tx, events, |event, inserted| {
            if !inserted {
                let (usage, tracked): (TokenBreakdown, bool) = tx
                    .prepare_cached(
                        "SELECT input_tokens,cached_input_tokens,output_tokens,
                         EXISTS(SELECT 1 FROM event_origins WHERE signature = e.signature)
                         FROM usage_events e WHERE signature = ?",
                    )?
                    .query_row([&event.signature], |row| {
                        Ok((read_usage(row, 0)?, row.get(3)?))
                    })?;
                if !tracked {
                    // 旧 Swift 事件没有来源证明，不能按当前文件重算。
                    legacy_conflict |= usage != event.usage;
                    return Ok(());
                }
                affected.insert(event.signature.clone());
            }
            tx.prepare_cached(
                "INSERT INTO event_origins (signature,path_hash,estimated,active,
                    input_tokens,cached_input_tokens,output_tokens,model) VALUES (?,?,?,1,?,?,?,?)
                 ON CONFLICT(signature,path_hash) DO UPDATE SET active=1, estimated=excluded.estimated,
                   input_tokens=excluded.input_tokens, cached_input_tokens=excluded.cached_input_tokens,
                   output_tokens=excluded.output_tokens, model=excluded.model
                 WHERE event_origins.active=0 OR event_origins.estimated>excluded.estimated",
            )?
            .execute(params![event.signature, cursor.path_hash, estimated.contains(&event.signature),
                event.usage.input_tokens, event.usage.cached_input_tokens, event.usage.output_tokens, event.model])?;
            Ok(())
        })?;
        for signature in affected {
            reconcile_event(&tx, &signature)?;
        }
        let events_changed = tx.total_changes() != before;
        let before = tx.total_changes();
        if rewritten {
            replay_remaining_quotas(&tx, &cursor.path_hash)?;
        }
        for quota in quotas {
            let tracked = tx
                .prepare_cached(
                    "SELECT NOT EXISTS(SELECT 1 FROM quota_snapshots WHERE fetched_at=?1)
                     OR EXISTS(SELECT 1 FROM session_quota_origins WHERE fetched_at=?1)",
                )?
                .query_row([quota.fetched_at], |row| row.get::<_, bool>(0))?;
            if tracked {
                record_quota(&tx, &cursor.path_hash, quota)?;
            }
        }
        let quota_changed = tx.total_changes() != before;
        upsert_cursor(&tx, cursor)?;
        tx.prepare_cached(
            "INSERT INTO session_checkpoints VALUES (?,?,?,?,?)
             ON CONFLICT(path_hash) DO UPDATE SET committed_offset = excluded.committed_offset,
               digest = excluded.digest, invalid = excluded.invalid, stamp = excluded.stamp",
        )?
        .execute(params![
            cursor.path_hash,
            checkpoint.offset,
            checkpoint.digest,
            checkpoint.invalid || legacy_conflict,
            checkpoint.stamp
        ])?;
        tx.commit()?;
        if events_changed {
            self.revision.events += 1;
            self.revision.inserted_from = if !rewritten && inserted == events.len() {
                events
                    .iter()
                    .map(|e| e.occurred_at)
                    .min_by(Timestamp::total_cmp)
            } else {
                None
            };
        }
        self.revision.quotas += u64::from(quota_changed);
        Ok((inserted, legacy_conflict))
    }
}

// 同一签名的原始累计值相同，但各副本的前序记录、模型可能不同。只比较最可信的一组。
fn reconcile_event(db: &Connection, signature: &[u8]) -> Result<()> {
    let best = db.prepare_cached(
        "SELECT MIN(input_tokens),MIN(cached_input_tokens),MIN(output_tokens),
           CASE WHEN MIN(model)=MAX(model) THEN MIN(model) END,
           MIN(input_tokens)<>MAX(input_tokens) OR MIN(cached_input_tokens)<>MAX(cached_input_tokens)
             OR MIN(output_tokens)<>MAX(output_tokens)
         FROM event_origins WHERE signature=?1 AND active=1 AND estimated=(
           SELECT MIN(estimated) FROM event_origins WHERE signature=?1 AND active=1
         ) GROUP BY signature",
    )?
    .query_row([signature], |row| {
        Ok((
            read_usage(row, 0)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, bool>(4)?,
        ))
    })
    .optional()?;
    if let Some((usage, model, conflict)) = best {
        if conflict {
            db.prepare_cached("INSERT OR IGNORE INTO event_conflicts VALUES (?)")?
                .execute([signature])?;
            return Ok(());
        }
        db.prepare_cached(
            "UPDATE usage_events SET input_tokens=?,cached_input_tokens=?,output_tokens=?,model=?
             WHERE signature=?",
        )?
        .execute(params![
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.output_tokens,
            model,
            signature
        ])?;
    }
    db.prepare_cached("DELETE FROM event_conflicts WHERE signature=?")?
        .execute([signature])?;
    Ok(())
}

fn record_quota(db: &Connection, path_hash: &[u8], quota: &QuotaSnapshot) -> Result<()> {
    save_quota(db, quota, true)?;
    db.prepare_cached("INSERT OR IGNORE INTO session_quota_origins VALUES (?,?)")?
        .execute(params![quota.fetched_at, path_hash])?;
    db.prepare_cached("INSERT OR IGNORE INTO session_quota_values VALUES (?,?,?,?,?,?,?)")?
        .execute(params![
            quota.fetched_at,
            path_hash,
            quota.limit_id,
            quota.used_percent,
            quota.window_duration_minutes,
            quota.starts_at,
            quota.resets_at
        ])?;
    Ok(())
}

fn replay_remaining_quotas(db: &Connection, path_hash: &[u8]) -> Result<()> {
    // 同一时刻可能有多个不同读数。只重放这次改写涉及的记录，继续沿用原有取舍规则。
    let mut remaining = db.prepare_cached(
        "SELECT v.limit_id,v.used_percent,v.window_duration_minutes,v.starts_at,v.resets_at,v.fetched_at,v.path_hash
         FROM session_quota_values v JOIN quota_snapshots q USING(fetched_at)
         WHERE q.is_from_session=1 AND v.path_hash<>?1 AND v.fetched_at IN
           (SELECT fetched_at FROM session_quota_origins WHERE path_hash=?1)",
    )?;
    let mut rows = remaining.query([path_hash])?;
    let mut surviving = Vec::new();
    while let Some(row) = rows.next()? {
        surviving.push((row.get::<_, Vec<u8>>(6)?, read_quota(row)?));
    }
    db.execute(
        "DELETE FROM quota_snapshots WHERE is_from_session=1 AND fetched_at IN
         (SELECT fetched_at FROM session_quota_origins WHERE path_hash=?)",
        [path_hash],
    )?;
    db.execute(
        "DELETE FROM session_quota_origins WHERE path_hash=?",
        [path_hash],
    )?;
    for (source, quota) in surviving {
        record_quota(db, &source, &quota)?;
    }
    Ok(())
}
