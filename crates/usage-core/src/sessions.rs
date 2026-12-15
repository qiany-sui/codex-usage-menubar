use crate::model::{FileCursor, StoredUsageEvent, Timestamp, local_day, unix_seconds};
use crate::store::{SessionCheckpoint, Store};
use anyhow::{Context, Result};
use chrono::{NaiveDate, TimeZone, Utc};
mod record;
use record::{Delta, Entry, parse};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use walkdir::WalkDir;

pub const SESSION_DIRECTORIES: [&str; 2] = ["sessions", "archived_sessions"];

#[derive(Default)]
pub struct SessionIndexer {
    indexed: HashMap<PathBuf, (FileSnapshot, ScanOutcome)>,
    pub(crate) replay: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScanState {
    #[default]
    Complete,
    Partial,
    Retry,
    Unavailable,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct ScanOutcome {
    pub inserted: usize,
    pub state: ScanState,
    pub blocked_days: BTreeSet<NaiveDate>,
}

impl ScanOutcome {
    pub(crate) fn verified_ranges(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Vec<crate::model::Coverage> {
        use crate::model::{Coverage, ceil_millis, floor_millis};
        let (Some(mut start), Some(end)) = (ceil_millis(from), floor_millis(to)) else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        for day in &self.blocked_days {
            let midnight = day
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .timestamp_millis();
            if midnight >= end {
                break;
            }
            if midnight > start {
                ranges.push(Coverage {
                    from_ms: start,
                    to_ms: midnight,
                });
            }
            start = start.max(midnight + 86_400_000);
        }
        if start < end {
            ranges.push(Coverage {
                from_ms: start,
                to_ms: end,
            });
        }
        ranges
    }

    fn retry() -> Self {
        Self {
            state: ScanState::Retry,
            ..Self::default()
        }
    }

    fn block(&mut self, time: Option<Timestamp>) {
        if let Some(date) = time.and_then(|at| local_day(at, &Utc)) {
            self.blocked_days.insert(date);
            self.state = self.state.max(ScanState::Partial);
        } else {
            self.state = ScanState::Unavailable;
        }
    }
}

// 选择、监听和遍历共用同一规则。返回不可扫描的入口，不能由另一个空目录掩盖。
pub fn session_roots(home: &Path) -> Result<Vec<PathBuf>, &'static str> {
    let mut roots = Vec::new();
    for name in SESSION_DIRECTORIES {
        let path = home.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => roots.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(name),
        }
    }
    Ok(roots)
}

impl SessionIndexer {
    pub(crate) fn clear(&mut self) {
        self.indexed.clear();
    }

    pub(crate) fn retained_files(&self, cutoff: Timestamp) -> HashSet<Vec<u8>> {
        self.indexed
            .iter()
            .filter(|(_, (snapshot, _))| unix_seconds(snapshot.modified) >= cutoff)
            .map(|(path, _)| path_hash(path))
            .collect()
    }

    pub(crate) fn index(
        &mut self,
        home: &Path,
        cutoff: Timestamp,
        timezone: &impl TimeZone,
        store: &mut Store,
        quitting: &AtomicBool,
    ) -> Result<ScanOutcome> {
        let mut files = Vec::new();
        let roots = session_roots(home).map_err(anyhow::Error::msg)?;
        let root_found = !roots.is_empty();
        for root in roots {
            for entry in WalkDir::new(&root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|entry| {
                    !entry.file_type().is_symlink()
                        && (!entry.file_type().is_dir()
                            || entry
                                .metadata()
                                .map_or(true, |metadata| !is_link(&metadata)))
                })
            {
                anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
                let entry = entry?;
                if entry.file_type().is_file()
                    && entry.path().extension() == Some(OsStr::new("jsonl"))
                {
                    let metadata = entry.metadata()?;
                    if !is_link(&metadata) && unix_seconds(metadata.modified()?) >= cutoff {
                        files.push(entry.into_path());
                    }
                }
            }
        }
        files.sort_unstable();
        let present: HashSet<_> = files.iter().collect();
        self.indexed.retain(|path, _| present.contains(path));
        let mut scan = ScanOutcome {
            state: if root_found {
                ScanState::Complete
            } else {
                ScanState::Unavailable
            },
            ..ScanOutcome::default()
        };
        for path in files {
            anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
            let file = self.index_file(&path, timezone, store, quitting)?;
            scan.inserted += file.inserted;
            scan.state = scan.state.max(file.state);
            scan.blocked_days.extend(file.blocked_days);
        }
        // 最后一份副本可能消除前面的冲突，按整轮扫描结束后的结果判定。
        for time in store.conflict_times()? {
            scan.block(Some(time));
        }
        Ok(scan)
    }

    pub(crate) fn update_known(
        &mut self,
        home: &Path,
        paths: &[PathBuf],
        store: &mut Store,
        quitting: &AtomicBool,
    ) -> Result<bool> {
        for path in paths {
            // 只接受本次目录遍历中见过的文件。父目录也可能在两次通知之间变成链接。
            if !self.indexed.contains_key(path)
                || !path.starts_with(home)
                || path
                    .ancestors()
                    .skip(1)
                    .take_while(|p| *p != home)
                    .any(|dir| !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !is_link(&m)))
            {
                return Ok(false);
            }
            anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
            match self.index_file(path, &chrono::Local, store, quitting) {
                Ok(scan) if scan.state == ScanState::Complete => {}
                Err(error) if error.downcast_ref::<rusqlite::Error>().is_some() => {
                    return Err(error);
                }
                _ => return Ok(false),
            }
        }
        Ok(store.conflict_times()?.is_empty())
    }

    fn index_file(
        &mut self,
        path: &Path,
        timezone: &impl TimeZone,
        store: &mut Store,
        quitting: &AtomicBool,
    ) -> Result<ScanOutcome> {
        let Some(opened) = open_session(path)? else {
            return Ok(ScanOutcome::retry());
        };
        self.scan_opened(path, opened, timezone, store, quitting)
    }

    fn scan_opened(
        &mut self,
        path: &Path,
        source: (File, FileSnapshot),
        timezone: &impl TimeZone,
        store: &mut Store,
        quitting: &AtomicBool,
    ) -> Result<ScanOutcome> {
        let (mut file, opened) = source;
        if let Some((snapshot, previous)) = self.indexed.get(path)
            && snapshot == &opened
        {
            return Ok(ScanOutcome {
                inserted: 0,
                ..previous.clone()
            });
        }

        let path_hash = path_hash(path);
        let previous = store.cursor(&path_hash)?;
        let checkpoint = store.session_checkpoint(&path_hash)?;
        let same_file = previous
            .as_ref()
            .filter(|cursor| cursor.device_id == opened.device_id && cursor.inode == opened.inode);
        let mut cursor = FileCursor {
            path_hash,
            device_id: opened.device_id,
            inode: opened.inode,
            committed_offset: 0,
            previous_total: None,
            model: None,
        };
        // 原 v3 游标沿用已提交位置，只为这个位置补上检查点。
        let mut scan = ScanOutcome::default();
        let mut rewritten = previous.is_some();
        let mut prefix = Sha256::new();
        let mut inferred = false;
        let stamp = [
            opened.changed.0.to_be_bytes(),
            opened.changed.1.to_be_bytes(),
        ]
        .concat();
        if let Some(old) =
            same_file.filter(|old| !self.replay && old.committed_offset <= opened.size)
        {
            let resume = match checkpoint.as_ref() {
                None => true,
                Some(check)
                    if check.offset == old.committed_offset
                        && check.digest.len() == 33
                        && matches!(check.digest[0], MEASURED | INFERRED) =>
                {
                    if !check.invalid && check.stamp == stamp && check.offset == opened.size {
                        if FileSnapshot::new(&file)? != opened {
                            return Ok(ScanOutcome::retry());
                        }
                        self.indexed.insert(path.to_owned(), (opened, scan.clone()));
                        return Ok(scan);
                    }
                    hash_range(&mut file, &mut prefix, 0, old.committed_offset, quitting)?;
                    let unchanged = prefix.clone().finalize()[..] == check.digest[1..];
                    if unchanged && check.invalid {
                        // 重新定位坏行。已提交的前缀未被替换，其它日期的有效记录仍可使用。
                        rewritten = false;
                    }
                    if unchanged && !check.invalid {
                        inferred = check.digest[0] == INFERRED;
                        true
                    } else {
                        false
                    }
                }
                // 旧检查点只校验首尾，首次重读以恢复完整摘要和可追溯的增量。
                _ => false,
            };
            if resume {
                if checkpoint.is_none() {
                    hash_range(&mut file, &mut prefix, 0, old.committed_offset, quitting)?;
                }
                rewritten = false;
                cursor = old.clone();
            } else {
                prefix = Sha256::new();
            }
        }
        file.seek(SeekFrom::Start(cursor.committed_offset as u64))?;
        let expected = (opened.size - cursor.committed_offset) as u64;
        let mut reader = BufReader::new((&mut file).take(expected));
        let mut line = Vec::new();
        let mut events = Vec::new();
        let mut estimated = HashSet::new();
        let mut quotas = Vec::new();
        let mut tail = false;
        let mut missing_baseline = false;
        loop {
            anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
            line.clear();
            // 限制单条 JSON 的缓冲区。超大行跳到下个边界，不把正文写入数据库。
            const MAX_LINE: u64 = 16 * 1024 * 1024;
            let count = (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                if count as u64 == MAX_LINE {
                    let mut next = prefix.clone();
                    next.update(&line);
                    let Some(rest) = skip_to_boundary(&mut reader, quitting, &mut next)? else {
                        tail = true;
                        break;
                    };
                    prefix = next;
                    cursor.committed_offset += (count + rest) as i64;
                    if line.windows(13).take(4096).any(|w| w == b"\"token_count\"") {
                        scan.block(None);
                    }
                    continue;
                }
                tail = true;
                break;
            }
            prefix.update(&line);
            cursor.committed_offset += count as i64;
            match parse(&line) {
                Some(Entry::Model(model)) => cursor.model = model,
                Some(Entry::Token(record)) => {
                    if let Some(quota) = record.quota.clone() {
                        quotas.push(quota);
                    }
                    let isolated_total = record.last.is_none() && cursor.previous_total.is_none();
                    // 坏行两侧的累计差可能跨日，不把未知的增量全算到下次上报当天。
                    let uncertain =
                        missing_baseline && record.total.is_some() && record.last.is_none();
                    if record.total.is_some() {
                        missing_baseline = false;
                    }
                    match record.ingest(&mut cursor.previous_total, &mut inferred) {
                        Delta::Usage(_) if uncertain => scan.block(Some(record.occurred_at)),
                        Delta::Skip => (),
                        Delta::Invalid => scan.block(Some(record.occurred_at)),
                        Delta::Usage(usage) => {
                            let day = local_day(record.occurred_at, timezone)
                                .context("invalid local date")?;
                            let signature = record.signature();
                            if isolated_total {
                                estimated.insert(signature.clone());
                            }
                            events.push(StoredUsageEvent {
                                signature,
                                occurred_at: record.occurred_at,
                                local_day: day,
                                usage,
                                model: cursor.model.clone(),
                            });
                        }
                    }
                }
                Some(Entry::InvalidToken(time)) => {
                    missing_baseline = true;
                    scan.block(time);
                }
                None => {}
            }
        }

        if FileSnapshot::new(&file)? != opened
            || open_session(path)?.is_none_or(|(_, current)| current != opened)
            || (rewritten && (tail || cursor.committed_offset == 0))
        {
            return Ok(ScanOutcome::retry());
        }
        let invalid = scan.state != ScanState::Complete;
        if rewritten && invalid {
            // 损坏的替换文件不能撤销原记录。原文件涉及的日期也不能继续声明完整。
            for time in store
                .origin_times(&cursor.path_hash)?
                .into_iter()
                .chain(events.iter().map(|e| e.occurred_at))
                .chain(quotas.iter().map(|q| q.fetched_at))
            {
                scan.block(Some(time));
            }
            self.indexed.insert(path.to_owned(), (opened, scan.clone()));
            return Ok(scan);
        }
        let digest = checkpoint_digest(prefix, inferred);
        let checkpoint = SessionCheckpoint {
            offset: cursor.committed_offset,
            digest,
            invalid,
            stamp,
        };
        let (inserted, conflict) = store.ingest_session(
            &events,
            &estimated,
            &quotas,
            &cursor,
            &checkpoint,
            rewritten,
        )?;
        scan.inserted = inserted;
        if conflict {
            for event in events {
                scan.block(Some(event.occurred_at));
            }
        }
        if tail {
            scan.state = scan.state.max(ScanState::Retry);
        }
        self.indexed.insert(path.to_owned(), (opened, scan.clone()));
        Ok(scan)
    }
}

fn open_session(path: &Path) -> Result<Option<(File, FileSnapshot)>> {
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => metadata,
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let opened = FileSnapshot::new(&file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.dev() as i64, before.ino() as i64) != (opened.device_id, opened.inode) {
            return Ok(None);
        }
    }
    #[cfg(windows)]
    let _ = before;
    Ok(Some((file, opened)))
}

// 超长行只查找换行边界，不分配与正文大小成比例的内存，也不提交未完成的行。
fn skip_to_boundary(
    reader: &mut impl BufRead,
    quitting: &AtomicBool,
    digest: &mut Sha256,
) -> Result<Option<usize>> {
    let mut bytes = 0;
    loop {
        anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(None);
        }
        if let Some(last) = buffer.iter().position(|&b| b == b'\n') {
            digest.update(&buffer[..=last]);
            reader.consume(last + 1);
            return Ok(Some(bytes + last + 1));
        }
        digest.update(buffer);
        let n = buffer.len();
        reader.consume(n);
        bytes += n;
    }
}

// 文件增长也可能伴随旧内容改写。分块校验已提交的全部字节，追加只解析新增的 JSON。
fn hash_range(
    file: &mut File,
    digest: &mut Sha256,
    from: i64,
    to: i64,
    quitting: &AtomicBool,
) -> Result<()> {
    file.seek(SeekFrom::Start(from as u64))?;
    let mut buffer = [0u8; 65536];
    let mut left = to - from;
    while left > 0 {
        anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
        let size = left.min(buffer.len() as i64) as usize;
        file.read_exact(&mut buffer[..size])?;
        digest.update(&buffer[..size]);
        left -= size as i64;
    }
    Ok(())
}

// 新摘要前缀记录差分基线的来源。Swift v3 游标和既有检查点表结构保持不变。
const MEASURED: u8 = 1;
const INFERRED: u8 = 2;
fn checkpoint_digest(prefix: Sha256, inferred: bool) -> Vec<u8> {
    let mut digest = vec![if inferred { INFERRED } else { MEASURED }];
    digest.extend(prefix.finalize());
    digest
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn path_hash(path: &Path) -> Vec<u8> {
    Sha256::digest(swift_path(path).as_bytes()).to_vec()
}

fn swift_path(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(component),
        }
    }
    normalized.to_string_lossy().into_owned()
}

#[derive(Debug, PartialEq, Eq)]
struct FileSnapshot {
    device_id: i64,
    inode: i64,
    size: i64,
    modified: std::time::SystemTime,
    changed: (i64, i64),
}

impl FileSnapshot {
    fn new(file: &File) -> Result<Self> {
        let metadata = file.metadata()?;
        anyhow::ensure!(
            metadata.is_file() && !is_link(&metadata),
            "invalid session file"
        );
        #[cfg(unix)]
        let (device_id, inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.dev() as i64,
                metadata.ino() as i64,
                (metadata.ctime(), metadata.ctime_nsec()),
            )
        };
        #[cfg(windows)]
        let (device_id, inode, changed) = windows_identity(file)?;
        Ok(Self {
            device_id,
            inode,
            changed,
            size: metadata.len().try_into()?,
            modified: metadata.modified()?,
        })
    }
}

#[cfg(windows)]
fn windows_identity(file: &File) -> Result<(i64, i64, (i64, i64))> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    let handle = file.as_raw_handle();
    // 两个 Win32 API 都只填充调用方提供的结构。
    unsafe {
        if GetFileInformationByHandle(handle, &mut info) == 0
            || GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    let inode = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((
        i64::from(info.dwVolumeSerialNumber),
        inode as i64,
        (basic.ChangeTime, 0),
    ))
}

#[cfg(test)]
mod tests;
