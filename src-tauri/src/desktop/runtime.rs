use super::watch::SessionWatch;
use super::*;

pub(super) fn worker(
    app: AppHandle,
    desktop: Arc<Desktop>,
    input: mpsc::Receiver<Request>,
    root: PathBuf,
    profile: PathBuf,
) {
    let preference = root.join("codex-home.txt");
    let mut core = open_service(&root, &profile, &preference, &desktop.quitting);
    let send = desktop.requests.clone();
    let mut sync = DeviceSync::load(&root, desktop.quitting.clone(), move |update| {
        let _ = send.send(Request::SyncUpdate(update));
    });
    let mut manual: Option<oneshot::Sender<bool>> = None;
    let mut watch = SessionWatch::default();
    let mut pending = Some(Request::Refresh(RefreshReason::Startup, None));
    let mut last_tick = Instant::now();
    #[cfg(target_os = "windows")]
    let mut light_taskbar = crate::windows::light_taskbar();
    loop {
        let before_wait = now();
        let request = pending
            .take()
            .or_else(|| input.recv_timeout(Duration::from_secs(1)).ok());
        if desktop.quitting.load(Ordering::Acquire) {
            if let Ok(core) = core
                && core.close().is_err()
            {
                eprintln!("退出时未能保存最后的额度或完成数据库检查点。");
            }
            app.exit(0);
            return;
        }

        #[cfg(target_os = "windows")]
        {
            // 单独切换 Windows 模式未必触发窗口主题事件，复用现有轮询更新托盘。
            let current_theme = crate::windows::light_taskbar();
            if current_theme != light_taskbar {
                light_taskbar = current_theme;
                if let Ok(view) = desktop.view.read() {
                    desktop.update_tray(&app, &view);
                }
            }
        }

        let clock = now();
        let woke = (clock - before_wait).abs() > 20.0;
        let elapsed = last_tick.elapsed();
        if let Ok(core) = core.as_mut() {
            match core.poll_quota(clock) {
                Ok(Some(snapshot)) => {
                    publish_current(&app, &desktop, core, &mut sync, snapshot, clock, None);
                }
                Ok(None) => (),
                Err(_) => {
                    desktop.show_error(&app, Some(core), "读取额度更新失败，请点击刷新重试。", true)
                }
            }
        }
        let mut changes = Vec::new();
        let refresh = match request {
            Some(Request::Refresh(RefreshReason::Manual, Some(reply))) if sync.syncing() => {
                let _ = reply.send(false);
                continue;
            }
            Some(Request::Refresh(reason, reply)) => Some((reason, reply)),
            Some(Request::SyncUpdate(update)) => {
                if !sync.accept(*update) {
                    continue;
                }
                // 合并时读取本地最新版本，防止网络慢时覆盖新采集的日志。
                let succeeded = republish(&app, &desktop, &mut core, &mut sync, clock, None);
                if !sync.syncing()
                    && let Some(reply) = manual.take()
                {
                    let _ = reply.send(succeeded);
                }
                continue;
            }
            Some(Request::SyncSettings(reply)) => {
                let _ = reply.send(sync.settings());
                continue;
            }
            Some(Request::ApplySyncSettings(settings, reply)) => {
                let _ = reply.send(Ok(sync.apply_saved(settings)));
                manual = None;
                republish(&app, &desktop, &mut core, &mut sync, clock, Some(true));
                continue;
            }
            Some(Request::Home(path)) => {
                if core.is_err() {
                    core = open_service(&root, &profile, &preference, &desktop.quitting);
                }
                match core.as_mut() {
                    Ok(core) => match select_home(&preference, core, path) {
                        Ok(()) => {
                            manual = None;
                            sync.invalidate();
                            Some((RefreshReason::Manual, None))
                        }
                        Err(message) => {
                            desktop.show_error(&app, Some(core), message, false);
                            None
                        }
                    },
                    Err(_) => {
                        desktop.show_error(
                            &app,
                            None,
                            "无法打开用量数据库，请检查应用数据目录。",
                            true,
                        );
                        None
                    }
                }
            }
            Some(Request::Quit) => continue,
            None if woke => Some((RefreshReason::Wake, None)),
            None if elapsed >= Duration::from_secs(60) => {
                last_tick = Instant::now();
                Some((RefreshReason::Scheduled, None))
            }
            None => watch.take_changes().map(|paths| {
                changes = paths;
                (RefreshReason::SessionsChanged, None)
            }),
        };

        if let Some((reason, reply)) = refresh {
            if core.is_err() {
                core = open_service(&root, &profile, &preference, &desktop.quitting);
            }
            let succeeded = if let Ok(core) = core.as_mut() {
                let succeeded =
                    refresh_and_publish(&app, &desktop, core, &mut sync, reason, clock, &changes);
                watch.ensure(core.codex_home());
                succeeded
            } else {
                desktop.show_error(&app, None, "无法打开用量数据库，请检查应用数据目录。", true);
                false
            };
            if let Some(reply) = reply {
                if sync.syncing() {
                    manual = Some(reply);
                } else {
                    let _ = reply.send(succeeded);
                }
            }
        }
    }
}

fn republish(
    app: &AppHandle,
    desktop: &Desktop,
    core: &mut Result<UsageService>,
    sync: &mut DeviceSync,
    clock: f64,
    transfer: Option<bool>,
) -> bool {
    if let Ok(core) = core.as_mut()
        && let Ok(snapshot) = core.current(clock)
    {
        return publish_current(app, desktop, core, sync, snapshot, clock, transfer);
    }
    // 切换配置后，即使本机读库失败也不能继续展示旧服务器的合计。
    let message = "无法读取用量数据库，请检查应用数据目录。";
    let previous = desktop.view.read().ok().and_then(|view| {
        let presentation = view.presentation.as_ref()?;
        Some(
            presentation
                .devices
                .iter()
                .find(|device| device.is_local)
                .map_or(&presentation.snapshot, |device| &device.snapshot)
                .clone(),
        )
    });
    desktop.publish(
        app,
        ViewState {
            presentation: previous.map(|snapshot| sync.local(snapshot, None)),
            observed_at: Some(clock),
            message: Some(message.into()),
            tray_refresh_error: Some(message),
            ..ViewState::default()
        },
    );
    false
}

fn open_service(
    root: &Path,
    profile: &Path,
    preference: &Path,
    quitting: &Arc<AtomicBool>,
) -> Result<UsageService> {
    fs::create_dir_all(root)?;
    let saved = fs::read_to_string(preference)
        .ok()
        .map(PathBuf::from)
        .filter(|path| UsageService::valid_selected_home(path));
    #[cfg(target_os = "macos")]
    let saved = saved.or_else(crate::macos::legacy_home);
    UsageService::open(&root.join("usage.sqlite"), profile.to_path_buf(), saved)
        .map(|service| service.with_quit_signal(quitting.clone()))
}

fn select_home(
    preference: &Path,
    core: &mut UsageService,
    path: PathBuf,
) -> Result<(), &'static str> {
    const INVALID: &str = "请选择包含 sessions 或 archived_sessions 的可读目录。";
    let text = path.to_str().ok_or(INVALID)?;
    match usage_core::service::session_roots(&path) {
        Err("sessions") => {
            return Err("无法扫描 sessions，请使用可读的普通目录，不能使用链接或联接点。");
        }
        Err(_) => {
            return Err("无法扫描 archived_sessions，请使用可读的普通目录，不能使用链接或联接点。");
        }
        Ok(roots) if roots.is_empty() || !path.is_absolute() => return Err(INVALID),
        Ok(_) => (),
    }
    let temporary = preference.with_extension("tmp");
    fs::write(&temporary, text)
        .and_then(|_| fs::rename(temporary, preference))
        .map_err(|_| "无法保存 Codex Home，请检查应用数据目录。")?;
    core.select_home(path).map_err(|_| INVALID)
}

pub(super) fn codex_home_text(core: &UsageService) -> Option<String> {
    core.codex_home()
        .map(|home| home.to_string_lossy().into_owned())
}

fn refresh_and_publish(
    app: &AppHandle,
    desktop: &Desktop,
    core: &mut UsageService,
    sync: &mut DeviceSync,
    reason: RefreshReason,
    clock: f64,
    changes: &[PathBuf],
) -> bool {
    let codex_home = codex_home_text(core);
    let preview = |snapshot| {
        if reason == RefreshReason::SessionsChanged {
            return;
        }
        // 配置同步后，刷新过程中的本机快照不能替换已展示的设备合计。
        let mut view = desktop
            .view
            .read()
            .map(|view| view.clone())
            .unwrap_or_default();
        if !sync.enabled() || view.presentation.is_none() {
            view.presentation = Some(sync.local(snapshot, None));
            view.observed_at = Some(clock);
        }
        view.codex_home = codex_home.clone();
        view.message = None;
        view.notice = None;
        view.refreshing = true;
        desktop.publish(app, view);
    };
    let result = if changes.is_empty() {
        core.refresh(reason, clock, preview)
    } else {
        core.refresh_files(changes, clock)
    };
    match result {
        Ok(snapshot) => publish_current(
            app,
            desktop,
            core,
            sync,
            snapshot,
            now(),
            (reason != RefreshReason::SessionsChanged).then_some(reason == RefreshReason::Manual),
        ),
        Err(_) => {
            desktop.show_error(app, Some(core), "读取用量失败，请点击刷新重试。", true);
            false
        }
    }
}

pub(super) fn refresh_succeeded(presentation: &UsagePresentation) -> bool {
    !matches!(
        presentation.snapshot.status,
        Status::Stale | Status::Unavailable
    ) && !presentation.snapshot.quota_refresh_failed
        && presentation.sync.error.is_none()
        && !presentation.sync.syncing
        && (!presentation.sync.configured
            || (presentation.combined_available && !presentation.sync.awaiting_first_manifest))
}

fn publish_current(
    app: &AppHandle,
    desktop: &Desktop,
    core: &mut UsageService,
    sync: &mut DeviceSync,
    snapshot: UsageSnapshot,
    clock: f64,
    transfer: Option<bool>,
) -> bool {
    let codex_home = codex_home_text(core);
    let local = core.local_usage(clock);
    let message = if codex_home.is_none() {
        Some("未找到 Codex Home。".into())
    } else if local.as_ref().is_ok_and(|data| {
        data.failed_sources
            .contains(&usage_core::model::FailureSource::SessionIndexing)
    }) {
        Some("本机日志尚未完整读取，当前用量可能不全。".into())
    } else if !core.has_server() {
        Some("官方额度暂不可用，继续显示已记录用量。".into())
    } else if snapshot.quota.is_none() {
        Some("暂未取得官方周额度，请确认 Codex CLI 已登录。".into())
    } else {
        None
    };
    let publish = |presentation: UsagePresentation| {
        let succeeded = refresh_succeeded(&presentation);
        desktop.publish(
            app,
            ViewState {
                presentation: Some(presentation),
                codex_home: codex_home.clone(),
                observed_at: Some(clock),
                message: message.clone(),
                refreshing: false,
                notice: codex_home.is_none().then_some(Notice::MissingHome),
                ..ViewState::default()
            },
        );
        succeeded
    };
    let Ok(local) = local else {
        let mut presentation = sync.local(snapshot, None);
        presentation.sync.error = Some("无法读取本机用量，请点击刷新重试。".into());
        return publish(presentation);
    };
    if !sync.enabled() {
        return publish(sync.local(local.snapshot.clone(), Some(&local)));
    }
    if let Some(manual) = transfer
        && !desktop.quitting.load(Ordering::Acquire)
    {
        sync.start(&local, manual);
    }
    publish(sync.presentation(&local))
}
