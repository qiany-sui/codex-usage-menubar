use super::*;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

// 仅新增可重建的索引元数据，Swift v3 原表和签名不变。没有来源行的旧事件始终保留。
pub(super) const INDEX_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS session_checkpoints (
        path_hash BLOB PRIMARY KEY NOT NULL, committed_offset INTEGER NOT NULL,
        digest BLOB NOT NULL, invalid INTEGER NOT NULL, stamp BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS event_origins (
        signature BLOB NOT NULL REFERENCES usage_events(signature) ON DELETE CASCADE,
        path_hash BLOB NOT NULL, estimated INTEGER NOT NULL, active INTEGER NOT NULL,
        PRIMARY KEY (signature, path_hash)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS origins_by_file ON event_origins(path_hash);
    CREATE INDEX IF NOT EXISTS inactive_origins ON event_origins(signature) WHERE active = 0;
";

pub(crate) struct SessionCheckpoint {
    pub offset: i64,
    pub digest: Vec<u8>,
    pub invalid: bool,
    pub stamp: Vec<u8>,
}

impl Store {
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
        if rewritten {
            // 同一文件改写只撤回它自己的贡献。其它副本、已移走的日志与旧库记录仍可统计。
            tx.execute(
                "UPDATE event_origins SET active = 0 WHERE path_hash = ?",
                [&cursor.path_hash],
            )?;
        }
        let mut conflict = false;
        let inserted = insert_events(&tx, events, |event, inserted| {
            let isolated = estimated.contains(&event.signature);
            if !inserted {
                let (usage, supplied): (TokenBreakdown, Option<bool>) = tx
                    .prepare_cached(
                        "SELECT input_tokens,cached_input_tokens,output_tokens,
                     (SELECT MIN(estimated) FROM event_origins WHERE signature = e.signature)
                     FROM usage_events e WHERE signature = ?",
                    )?
                    .query_row([&event.signature], |row| {
                        Ok((read_usage(row, 0)?, row.get(3)?))
                    })?;
                if usage != event.usage {
                    match (supplied, isolated) {
                        // 只用有前序的增量补正本版新建的孤立累计记录，不重算旧 v3 数字。
                        (Some(true), false) => {
                            tx.prepare_cached("UPDATE usage_events SET input_tokens = ?,cached_input_tokens = ?,output_tokens = ? WHERE signature = ?")?
                                .execute(params![event.usage.input_tokens,event.usage.cached_input_tokens,event.usage.output_tokens,event.signature])?;
                        }
                        (Some(false), true) => (),
                        _ => conflict = true,
                    }
                }
                if supplied.is_none() {
                    return Ok(());
                }
            }
            tx.prepare_cached(
                "INSERT INTO event_origins (signature,path_hash,estimated,active) VALUES (?,?,?,1)
                 ON CONFLICT(signature,path_hash) DO UPDATE SET active = 1,
                   estimated = MIN(event_origins.estimated, excluded.estimated)
                 WHERE event_origins.active = 0 OR event_origins.estimated > excluded.estimated",
            )?
            .execute(params![event.signature, cursor.path_hash, isolated])?;
            Ok(())
        })?;
        let events_changed = tx.total_changes() != before;
        let before = tx.total_changes();
        for quota in quotas {
            save_quota(&tx, quota, true)?;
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
            checkpoint.invalid || conflict,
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
        Ok((inserted, conflict))
    }
}
