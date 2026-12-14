use super::{CredentialStore, LocalUsageData, RemoteSnapshot, SyncSettings};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use usage_core::sync::SyncEngine;

pub(crate) struct SyncUpdate {
    pub(super) generation: u64,
    pub(super) remote: Result<RemoteSnapshot, &'static str>,
    pub(super) finished: bool,
}

struct Job {
    generation: u64,
    settings: SyncSettings,
    local: LocalUsageData,
}

/// 只保留最新任务。网络线程独占凭据、HTTP 连接和同步数据库。
pub(super) struct SyncWorker {
    generation: Arc<AtomicU64>,
    slot: Arc<Mutex<Option<Job>>>,
    wake: mpsc::SyncSender<()>,
}

impl SyncWorker {
    pub(super) fn spawn(
        cache: PathBuf,
        quitting: Arc<AtomicBool>,
        credentials: impl CredentialStore + Send + 'static,
        publish: impl Fn(Box<SyncUpdate>) + Send + 'static,
    ) -> Self {
        let (wake, receive) = mpsc::sync_channel(1);
        let slot = Arc::new(Mutex::new(None::<Job>));
        let generation = Arc::new(AtomicU64::new(0));
        let worker = Self {
            generation: generation.clone(),
            slot: slot.clone(),
            wake,
        };
        let thread = std::thread::Builder::new()
            .name("device-sync".into())
            .spawn(move || {
                let mut active: Option<(u64, SyncEngine)> = None;
                while receive.recv().is_ok() && !quitting.load(Ordering::Acquire) {
                    let Some(job) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
                        if active
                            .as_ref()
                            .is_some_and(|(id, _)| *id != generation.load(Ordering::Acquire))
                        {
                            active = None;
                        }
                        continue;
                    };
                    let interrupted = || {
                        quitting.load(Ordering::Acquire)
                            || generation.load(Ordering::Acquire) != job.generation
                    };
                    let send = |remote, finished| {
                        if !interrupted() {
                            publish(Box::new(SyncUpdate {
                                generation: job.generation,
                                remote,
                                finished,
                            }));
                        }
                    };
                    if interrupted() {
                        continue;
                    }
                    if active.as_ref().is_none_or(|(id, _)| *id != job.generation) {
                        active = None;
                        let opened = job.settings.config().and_then(|config| {
                            let token = job.settings.read_token(&credentials)?;
                            SyncEngine::open(&cache, config, token)
                                .map_err(|_| "无法打开设备同步缓存，请检查应用数据目录。")
                        });
                        let mut engine = match opened {
                            Ok(engine) => engine,
                            Err(error) => {
                                send(Err(error), true);
                                continue;
                            }
                        };
                        // 首次同步先发缓存，离线时也能看到上次成功的设备合计。
                        send(Ok(engine.remote_snapshot(&job.local)), false);
                        active = Some((job.generation, engine));
                    }
                    if let Some((_, engine)) = active.as_mut() {
                        engine.sync_interruptible(&job.local, job.local.now, interrupted);
                        if !interrupted() {
                            send(Ok(engine.remote_snapshot(&job.local)), true);
                        }
                    }
                }
            });
        if thread.is_err() {
            eprintln!("无法启动设备同步线程。");
        }
        worker
    }

    pub(super) fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Acquire) == generation
    }

    pub(super) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.queue(None);
    }

    pub(super) fn submit(&self, settings: SyncSettings, local: LocalUsageData) -> bool {
        self.queue(Some(Job {
            generation: self.generation.load(Ordering::Acquire),
            settings,
            local,
        }))
    }

    fn queue(&self, job: Option<Job>) -> bool {
        let Ok(mut slot) = self.slot.lock() else {
            return false;
        };
        *slot = job;
        !matches!(
            self.wake.try_send(()),
            Err(mpsc::TrySendError::Disconnected(_))
        )
    }
}
