use anyhow::Result;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use usage_core::service::SESSION_DIRECTORIES;

#[derive(Default)]
struct Changes {
    full: bool,
    paths: BTreeSet<PathBuf>,
}

impl Changes {
    fn record(&mut self, event: Event) {
        if self.full {
            return;
        }
        if event.need_rescan() {
            self.full = true;
            return;
        }
        match event.kind {
            EventKind::Access(_) => (),
            EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_) | ModifyKind::Any)
                if !event.paths.is_empty() =>
            {
                // 重复写入只保留一次通知。路径数过多时统一扫描，避免在后台无限排队。
                for path in event.paths {
                    if path.extension().is_none_or(|ext| ext != "jsonl") || self.paths.len() >= 128
                    {
                        self.full = true;
                        break;
                    }
                    self.paths.insert(path);
                }
            }
            _ => self.full = true,
        }
    }
}

#[derive(Default)]
pub(super) struct SessionWatch {
    active: Option<(Vec<PathBuf>, RecommendedWatcher)>,
    changed: Arc<Mutex<Changes>>,
    failed: Arc<AtomicBool>,
}

impl SessionWatch {
    // 空列表表示需要重新枚举目录，None 表示无变化。
    pub(super) fn take_changes(&self) -> Option<Vec<PathBuf>> {
        let mut pending = self.changed.lock().unwrap_or_else(|e| e.into_inner());
        let changes = std::mem::take(&mut *pending);
        if changes.full {
            Some(Vec::new())
        } else if changes.paths.is_empty() {
            None
        } else {
            Some(changes.paths.into_iter().collect())
        }
    }

    pub(super) fn ensure(&mut self, home: Option<PathBuf>) {
        let paths: Vec<_> = home
            .iter()
            .flat_map(|home| SESSION_DIRECTORIES.map(|dir| home.join(dir)))
            .filter(|path| {
                fs::symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
            })
            .collect();
        let retry = self.failed.swap(false, Ordering::AcqRel);
        if !retry && self.active.as_ref().is_some_and(|(old, _)| *old == paths) {
            return;
        }
        if paths.is_empty() {
            self.active = None;
            return;
        }
        // 新创建的目录在下一次定时刷新时补上监听。失败时仍有定时扫描兜底。
        self.active = self.watch(&paths).ok().map(|watcher| {
            // 注册完成后再核对一次，补上扫描与建立监听之间的空档。
            self.changed.lock().unwrap_or_else(|e| e.into_inner()).full = true;
            (paths, watcher)
        });
    }

    fn watch(&self, paths: &[PathBuf]) -> Result<RecommendedWatcher> {
        let changed = self.changed.clone();
        let failed = self.failed.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let mut changes = changed.lock().unwrap_or_else(|e| e.into_inner());
                match event {
                    Err(_) => {
                        failed.store(true, Ordering::Release);
                        changes.full = true;
                    }
                    Ok(event) => changes.record(event),
                }
            })?;
        for path in paths {
            watcher.watch(path, RecursiveMode::Recursive)?;
        }
        Ok(watcher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_writes_and_rechecks_the_tree_on_structural_changes() {
        let watch = SessionWatch::default();
        let record = |event| watch.changed.lock().unwrap().record(event);
        let write = Event::new(EventKind::Modify(ModifyKind::Any)).add_path("known.jsonl".into());
        record(write.clone());
        record(write.clone());
        assert_eq!(
            watch.take_changes(),
            Some(vec![PathBuf::from("known.jsonl")])
        );
        assert_eq!(watch.take_changes(), None);
        record(write.clone());
        record(Event::new(EventKind::Create(
            notify::event::CreateKind::File,
        )));
        record(write.clone());
        assert_eq!(watch.take_changes(), Some(vec![]));
        record(write.set_flag(notify::event::Flag::Rescan));
        assert_eq!(watch.take_changes(), Some(vec![]));
        assert_eq!(watch.take_changes(), None);
    }
}
