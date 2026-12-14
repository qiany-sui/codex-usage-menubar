use crate::model::{FileCursor, StoredUsageEvent, Timestamp, local_day, unix_seconds};
use crate::store::{SessionCheckpoint, Store};
use anyhow::{Context, Result};
use chrono::TimeZone;
mod record;
use record::{Delta, Entry, parse};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use walkdir::WalkDir;

pub const SESSION_DIRECTORIES: [&str; 2] = ["sessions", "archived_sessions"];

#[derive(Default)]
pub struct SessionIndexer {
    indexed: HashMap<PathBuf, (FileSnapshot, ScanState)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ScanState {
    #[default]
    Complete,
    Partial,
    Retry,
    Unavailable,
}

#[derive(Debug, Default)]
pub(crate) struct ScanOutcome {
    pub inserted: usize,
    pub state: ScanState,
}

impl ScanOutcome {
    fn retry() -> Self {
        Self {
            state: ScanState::Retry,
            inserted: 0,
        }
    }
}

impl SessionIndexer {
    pub(crate) fn index(
        &mut self,
        home: &Path,
        cutoff: Timestamp,
        timezone: &impl TimeZone,
        store: &mut Store,
        quitting: &AtomicBool,
    ) -> Result<ScanOutcome> {
        let mut files = Vec::new();
        let mut root_found = false;
        for directory in SESSION_DIRECTORIES {
            let root = home.join(directory);
            match fs::symlink_metadata(&root) {
                Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => root_found = true,
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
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
        Ok(true)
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
        if let Some((snapshot, state)) = self.indexed.get(path)
            && snapshot == &opened
        {
            return Ok(ScanOutcome {
                state: *state,
                ..ScanOutcome::default()
            });
        }

        let path_hash = Sha256::digest(swift_path(path).as_bytes()).to_vec();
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
        let mut invalid = false;
        let mut rewritten = previous.is_some() && same_file.is_none();
        let stamp = [
            opened.changed.0.to_be_bytes(),
            opened.changed.1.to_be_bytes(),
        ]
        .concat();
        if let Some(old) = same_file.filter(|old| old.committed_offset <= opened.size) {
            if let Some(check) = &checkpoint.filter(|check| old.committed_offset == check.offset) {
                // 等长改写可能仅改变文件中部。即使首尾相同，元数据变化仍须从头重读。
                if (old.committed_offset == opened.size && check.stamp != stamp)
                    || fingerprint(&mut file, old.committed_offset)? != check.digest
                {
                    rewritten = true;
                } else {
                    invalid = check.invalid;
                    if old.committed_offset == opened.size {
                        if FileSnapshot::new(&file)? != opened {
                            return Ok(ScanOutcome::retry());
                        }
                        let state = if invalid {
                            ScanState::Partial
                        } else {
                            ScanState::Complete
                        };
                        self.indexed.insert(path.to_owned(), (opened, state));
                        return Ok(ScanOutcome {
                            state,
                            ..ScanOutcome::default()
                        });
                    }
                }
            }
            if !rewritten {
                cursor = old.clone();
            }
        } else if same_file.is_some() {
            rewritten = true;
        }
        file.seek(SeekFrom::Start(cursor.committed_offset as u64))?;
        let expected = (opened.size - cursor.committed_offset) as u64;
        let mut reader = BufReader::new((&mut file).take(expected));
        let mut line = Vec::new();
        let mut events = Vec::new();
        let mut estimated = HashSet::new();
        let mut quotas = Vec::new();
        let mut tail = false;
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
                if count as u64 == MAX_LINE
                    && let Some(rest) = skip_to_boundary(&mut reader, quitting)?
                {
                    cursor.committed_offset += (count + rest) as i64;
                    invalid |= line.windows(13).take(4096).any(|w| w == b"\"token_count\"");
                    continue;
                }
                tail = true;
                break;
            }
            cursor.committed_offset += count as i64;
            match parse(&line) {
                Some(Entry::Model(model)) => cursor.model = model,
                Some(Entry::Token(record)) => {
                    if let Some(quota) = record.quota.clone() {
                        quotas.push(quota);
                    }
                    let isolated_total = record.last.is_none() && cursor.previous_total.is_none();
                    match record.ingest(&mut cursor.previous_total) {
                        Delta::Skip => (),
                        Delta::Invalid => invalid = true,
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
                Some(Entry::InvalidToken) => invalid = true,
                None => {}
            }
        }

        let digest = fingerprint(&mut file, cursor.committed_offset)?;
        if FileSnapshot::new(&file)? != opened
            || open_session(path)?.is_none_or(|(_, current)| current != opened)
            || (rewritten && (tail || invalid || cursor.committed_offset == 0))
        {
            return Ok(ScanOutcome::retry());
        }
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
        let state = if tail {
            ScanState::Retry
        } else if invalid || conflict {
            ScanState::Partial
        } else {
            ScanState::Complete
        };
        self.indexed.insert(path.to_owned(), (opened, state));
        Ok(ScanOutcome { inserted, state })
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
fn skip_to_boundary(reader: &mut impl BufRead, quitting: &AtomicBool) -> Result<Option<usize>> {
    let mut bytes = 0;
    loop {
        anyhow::ensure!(!quitting.load(Ordering::Acquire), "session scan cancelled");
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(None);
        }
        if let Some(last) = buffer.iter().position(|&b| b == b'\n') {
            reader.consume(last + 1);
            return Ok(Some(bytes + last + 1));
        }
        let n = buffer.len();
        reader.consume(n);
        bytes += n;
    }
}

// 校验已提交前缀首尾，追加时最多读取 8 KiB，摘要不保留日志正文。
fn fingerprint(file: &mut File, offset: i64) -> Result<Vec<u8>> {
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 4096];
    for start in [0, (offset - 4096).max(4096)] {
        if start >= offset {
            break;
        }
        file.seek(SeekFrom::Start(start as u64))?;
        let part = &mut buffer[..(offset - start).min(4096) as usize];
        file.read_exact(part)?;
        digest.update(part);
    }
    Ok(digest.finalize().to_vec())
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
