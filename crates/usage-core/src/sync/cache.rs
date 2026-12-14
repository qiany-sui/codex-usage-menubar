use super::protocol::{DayDocument, DayKey, Entry, MAX_BYTES};
use anyhow::{Result, ensure};
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct CachedDay {
    pub entry: Option<Entry>,
    pub document: Option<Arc<DayDocument>>,
    pub sent: Option<(String, String)>,
    pub upload_attempts: i64,
    pub download_attempts: i64,
}

pub(super) struct Cache {
    db: Connection,
    pub days: BTreeMap<DayKey, CachedDay>,
    pub has_manifest: bool,
    pub last_success: Option<f64>,
    loaded_from: Option<NaiveDate>,
}

impl Cache {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS days (
                device TEXT NOT NULL, day TEXT NOT NULL, entry BLOB, document BLOB,
                applied_entry BLOB,
                fingerprint TEXT, sent_revision TEXT, upload_attempts INTEGER NOT NULL DEFAULT 0,
                download_attempts INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (device, day)
            );
            CREATE INDEX IF NOT EXISTS days_by_day ON days (day);
            CREATE TABLE IF NOT EXISTS pending (
                device TEXT NOT NULL, day TEXT NOT NULL, is_upload INTEGER NOT NULL,
                PRIMARY KEY (device, day, is_upload)
            );
            CREATE TABLE IF NOT EXISTS last_sync (id INTEGER PRIMARY KEY CHECK(id = 1), time REAL);",
        )?;
        let last_sync = db
            .query_row("SELECT time FROM last_sync WHERE id = 1", [], |row| {
                row.get::<_, Option<f64>>(0)
            })
            .optional()?;
        Ok(Self {
            db,
            days: BTreeMap::new(),
            has_manifest: last_sync.is_some(),
            last_success: last_sync.flatten().filter(|time| time.is_finite()),
            loaded_from: None,
        })
    }

    pub fn load_window(&mut self, from: NaiveDate) -> Result<()> {
        if let Some(previous) = self.loaded_from
            && previous <= from
        {
            if previous < from {
                self.days.retain(|(_, day), _| *day >= from);
                self.loaded_from = Some(from);
            }
            return Ok(());
        }
        let mut days = BTreeMap::new();
        {
            let mut statement = self.db.prepare(
                "SELECT device, day, entry,
                    CASE WHEN length(document) <= ? THEN document END,
                    fingerprint, sent_revision, upload_attempts, download_attempts, applied_entry
                 FROM days WHERE day >= ?",
            )?;
            let mut rows = statement.query(params![MAX_BYTES as i64, from.to_string()])?;
            while let Some(row) = rows.next()? {
                let device = row.get::<_, String>(0)?;
                let text_day = row.get::<_, String>(1)?;
                let Ok(day) = text_day.parse::<NaiveDate>() else {
                    continue;
                };
                if day.to_string() != text_day {
                    continue;
                }
                let key = (device, day);
                let entry = row
                    .get_ref(2)?
                    .as_blob()
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Entry>(bytes).ok())
                    .filter(|entry| entry.validate().is_ok() && entry.key() == key);
                let mut document = row
                    .get_ref(3)?
                    .as_blob()
                    .ok()
                    .and_then(|bytes| DayDocument::decode(bytes).ok())
                    .filter(|document| document.entry().key() == key);
                if let Some(document) = &mut document {
                    let applied = row
                        .get_ref(8)?
                        .as_blob()
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Entry>(bytes).ok())
                        .filter(|entry| entry.validate().is_ok());
                    if let Some(metadata) = &applied {
                        apply_metadata(document, metadata);
                    }
                }
                let sent = row
                    .get::<_, Option<String>>(4)?
                    .zip(row.get::<_, Option<String>>(5)?);
                days.insert(
                    key,
                    CachedDay {
                        entry,
                        document: document.map(Arc::new),
                        sent,
                        upload_attempts: row.get(6)?,
                        download_attempts: row.get(7)?,
                    },
                );
            }
        }
        self.days = days;
        self.loaded_from = Some(from);
        Ok(())
    }

    pub fn pending_count(&self) -> Result<usize> {
        let from = self
            .loaded_from
            .map(|day| day.to_string())
            .unwrap_or_default();
        let count = self.db.query_row(
            "SELECT COUNT(DISTINCT day) FROM pending WHERE day >= ?",
            [from],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(usize::try_from(count)?)
    }

    pub fn update_upload_queue<'a>(
        &mut self,
        device_id: &str,
        verified_days: impl Iterator<Item = NaiveDate>,
        keys: impl IntoIterator<Item = &'a DayKey>,
    ) -> Result<()> {
        let wanted: BTreeSet<_> = keys.into_iter().map(|key| key.1).collect();
        let tx = self.db.transaction()?;
        let verified: BTreeSet<_> = verified_days.collect();
        if let (Some(from), Some(to)) = (verified.first(), verified.last()) {
            let mut statement = tx.prepare_cached("SELECT day FROM pending WHERE device = ? AND day BETWEEN ? AND ? AND is_upload = 1")?;
            let recorded = statement
                .query_map(
                    params![device_id, from.to_string(), to.to_string()],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for text in recorded {
                let day = text.parse::<NaiveDate>()?;
                if verified.contains(&day) && !wanted.contains(&day) {
                    set_pending(&tx, device_id, day, true, false)?;
                }
            }
        }
        for day in wanted {
            set_pending(&tx, device_id, day, true, true)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_entries(
        &mut self,
        from: NaiveDate,
        entries: impl IntoIterator<Item = Entry>,
    ) -> Result<()> {
        let mut retained = BTreeSet::new();
        let changed: Vec<_> = entries
            .into_iter()
            .filter(|entry| {
                let key = entry.key();
                let previous = self.days.get(&key).and_then(|row| row.entry.as_ref());
                retained.insert(key);
                previous != Some(entry)
            })
            .collect();
        let removed: Vec<_> = self
            .days
            .iter()
            .filter(|(key, row)| key.1 >= from && row.entry.is_some() && !retained.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        if self.has_manifest && removed.is_empty() && changed.is_empty() {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        for (device, day) in &removed {
            tx.execute(
                "UPDATE days SET entry = NULL WHERE device = ? AND day = ?",
                params![device, day.to_string()],
            )?;
            set_pending(&tx, device, *day, false, false)?;
        }
        for entry in &changed {
            let applied = should_apply(self.days.get(&entry.key()), entry);
            let bytes = serde_json::to_vec(entry)?;
            tx.execute(
                "INSERT INTO days (device, day, entry, applied_entry) VALUES (?, ?, ?, ?)
                 ON CONFLICT(device, day) DO UPDATE SET entry = excluded.entry,
                    applied_entry = COALESCE(excluded.applied_entry, days.applied_entry)",
                params![
                    entry.device.id,
                    entry.day.to_string(),
                    bytes,
                    applied.then_some(&bytes)
                ],
            )?;
            set_pending(&tx, &entry.device.id, entry.day, false, !applied)?;
        }
        // 空清单也是已知状态；和清单内容一起提交，日期传输失败仍可恢复。
        tx.execute("INSERT OR IGNORE INTO last_sync (id) VALUES (1)", [])?;
        tx.commit()?;
        self.has_manifest = true;
        for key in removed {
            if let Some(row) = self.days.get_mut(&key) {
                row.entry = None;
            }
        }
        for entry in changed {
            self.observe_entry(entry);
        }
        Ok(())
    }

    pub fn save_sent(&mut self, entry: Entry, fingerprint: String) -> Result<()> {
        let applied = should_apply(self.days.get(&entry.key()), &entry);
        let bytes = serde_json::to_vec(&entry)?;
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO days (device, day, entry, fingerprint, sent_revision, applied_entry) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(device, day) DO UPDATE SET entry = excluded.entry,
                fingerprint = excluded.fingerprint, sent_revision = excluded.sent_revision,
                applied_entry = COALESCE(excluded.applied_entry, days.applied_entry)",
            params![
                entry.device.id, entry.day.to_string(), bytes, fingerprint, entry.revision,
                applied.then_some(&bytes)
            ],
        )?;
        set_pending(&tx, &entry.device.id, entry.day, true, false)?;
        set_pending(&tx, &entry.device.id, entry.day, false, !applied)?;
        tx.commit()?;
        let row = self.days.entry(entry.key()).or_default();
        row.sent = Some((fingerprint, entry.revision.clone()));
        self.observe_entry(entry);
        Ok(())
    }

    pub fn save_document(
        &mut self,
        document: DayDocument,
        expected: &Entry,
        raw: &[u8],
    ) -> Result<()> {
        ensure!(
            same_content(&document, expected),
            "sync document differs from manifest"
        );
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO days (device, day, document, applied_entry) VALUES (?, ?, ?, ?)
             ON CONFLICT(device, day) DO UPDATE SET document = excluded.document, applied_entry = excluded.applied_entry",
            params![expected.device.id, expected.day.to_string(), raw, serde_json::to_vec(&document.entry())?],
        )?;
        set_pending(&tx, &expected.device.id, expected.day, false, false)?;
        tx.commit()?;
        self.days.entry(expected.key()).or_default().document = Some(Arc::new(document));
        Ok(())
    }

    pub fn attempt(&mut self, key: &DayKey, upload: bool) -> Result<()> {
        let statement = if upload {
            "INSERT INTO days (device, day, upload_attempts) VALUES (?, ?, 1)
             ON CONFLICT(device, day) DO UPDATE SET upload_attempts = upload_attempts + 1"
        } else {
            "INSERT INTO days (device, day, download_attempts) VALUES (?, ?, 1)
             ON CONFLICT(device, day) DO UPDATE SET download_attempts = download_attempts + 1"
        };
        self.db
            .execute(statement, params![key.0, key.1.to_string()])?;
        let row = self.days.entry(key.clone()).or_default();
        if upload {
            row.upload_attempts += 1;
        } else {
            row.download_attempts += 1;
        }
        Ok(())
    }

    pub fn finish_transfer(&mut self, successful_at: Option<f64>) -> Result<()> {
        let tx = self.db.transaction()?;
        if let Some(from) = self.loaded_from {
            // 只有服务端完成本轮核验后才回收窗口外缓存。待上传数据和断网时的旧缓存保留。
            tx.execute(
                "DELETE FROM pending WHERE day < ? AND is_upload=0",
                [from.to_string()],
            )?;
            tx.execute(
                "DELETE FROM days WHERE (day < ? OR entry IS NULL) AND NOT EXISTS (
                    SELECT 1 FROM pending p WHERE p.device=days.device AND p.day=days.day AND p.is_upload=1
                )", [from.to_string()])?;
        }
        if let Some(time) = successful_at {
            tx.execute(
                "INSERT INTO last_sync (id, time) VALUES (1, ?)
                 ON CONFLICT(id) DO UPDATE SET time = excluded.time",
                [time],
            )?;
        }
        tx.commit()?;
        // 清单退出的正文已不再可信。同一版本重新出现也要重新下载，避免只在内存里命中旧值。
        for row in self.days.values_mut().filter(|row| row.entry.is_none()) {
            row.document = None;
            row.sent = None;
        }
        self.last_success = successful_at.or(self.last_success);
        Ok(())
    }

    fn observe_entry(&mut self, entry: Entry) {
        let row = self.days.entry(entry.key()).or_default();
        if let Some(document) = &mut row.document
            && same_content(document, &entry)
            && (document.upload.coverage != entry.coverage
                || document.updated_at != entry.updated_at)
        {
            apply_metadata(Arc::make_mut(document), &entry);
        }
        row.entry = Some(entry);
    }
}

fn set_pending(
    tx: &Transaction<'_>,
    device_id: &str,
    day: NaiveDate,
    is_upload: bool,
    pending: bool,
) -> Result<()> {
    let statement = if pending {
        "INSERT OR IGNORE INTO pending (device, day, is_upload) VALUES (?, ?, ?)"
    } else {
        "DELETE FROM pending WHERE device = ? AND day = ? AND is_upload = ?"
    };
    tx.execute(statement, params![device_id, day.to_string(), is_upload])?;
    Ok(())
}

pub(super) fn same_content(document: &DayDocument, entry: &Entry) -> bool {
    document.revision == entry.revision
        && document.upload.device == entry.device
        && document.upload.day == entry.day
        && document.upload.events.len() == entry.event_count
        && document.upload.quota_snapshots.len() == entry.quota_count
}

fn apply_metadata(document: &mut DayDocument, entry: &Entry) {
    if same_content(document, entry) {
        document.upload.coverage = entry.coverage;
        document.updated_at = entry.updated_at;
    }
}

fn should_apply(row: Option<&CachedDay>, entry: &Entry) -> bool {
    row.and_then(|row| row.document.as_ref())
        .is_some_and(|document| same_content(document, entry))
}
