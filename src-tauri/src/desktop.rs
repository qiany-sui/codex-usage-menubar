use crate::desktop_sync::{DeviceSync, SyncConnectionInput, SyncSettingsInput, SyncSettingsView};
use anyhow::{Context, Result};
use chrono::Local;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, mpsc};
use std::time::{Duration, Instant, SystemTime};
#[cfg(not(target_os = "macos"))]
use tauri::LogicalSize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, PhysicalPosition, Rect, RunEvent, State,
    WebviewWindow, WindowEvent,
};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;
use usage_core::model::{Status, UsageSnapshot, instant, unix_seconds};
use usage_core::service::{RefreshReason, UsageService};
use usage_core::sessions::SESSION_DIRECTORIES;
use usage_core::sync::UsagePresentation;

const WINDOW: &str = "usage";
const EVENT: &str = "usage-snapshot";
const PANEL_HIDDEN: &str = "usage-panel-hidden";
const TRAY: &str = "usage";

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewState {
    #[serde(flatten)]
    presentation: Option<UsagePresentation>,
    codex_home: Option<String>,
    observed_at: Option<f64>,
    message: Option<String>,
    refreshing: bool,
    #[serde(skip)]
    tray_refresh_error: Option<&'static str>,
}

impl ViewState {
    fn snapshot(&self) -> Option<&UsageSnapshot> {
        self.presentation.as_ref().map(|view| &view.snapshot)
    }
}

type SettingsResult = Result<SyncSettingsView, &'static str>;

enum Request {
    Refresh(RefreshReason, Option<oneshot::Sender<bool>>),
    Home(PathBuf),
    SyncSettings(oneshot::Sender<SettingsResult>),
    SaveSyncSettings(SyncSettingsInput, oneshot::Sender<SettingsResult>),
    Quit,
}

struct Desktop {
    requests: mpsc::Sender<Request>,
    view: RwLock<ViewState>,
    quitting: Arc<AtomicBool>,
    panel: PanelAutoHide,
    pending_settings: AtomicUsize,
}

#[derive(Default)]
struct PanelAutoHide {
    choosing_home: AtomicBool,
    paused: AtomicBool,
}

impl PanelAutoHide {
    fn should_hide(&self) -> bool {
        !self.choosing_home.load(Ordering::Acquire) && !self.paused.load(Ordering::Acquire)
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    fn hidden(&self) {
        self.set_paused(false);
    }
}

impl Desktop {
    fn publish(&self, app: &AppHandle, view: ViewState) {
        if let Ok(mut latest) = self.view.write() {
            *latest = view.clone();
        }
        self.update_tray(app, &view);
        let _ = app.emit(EVENT, view);
    }

    fn update_tray(&self, app: &AppHandle, view: &ViewState) {
        if let Some(tray) = app.tray_by_id(TRAY) {
            let labels = tray_labels(view, now());
            let _ = tray.set_tooltip(Some(labels.1));
            #[cfg(target_os = "macos")]
            let _ = tray.set_title(labels.0);
            #[cfg(target_os = "windows")]
            {
                // Windows 托盘不支持标题，把与悬停提示相同的数字绘制到图标里。
                let icon = view
                    .snapshot()
                    .and_then(|snapshot| snapshot.quota.as_ref())
                    .and_then(|quota| {
                        let remaining = (100.0 - quota.used_percent).clamp(0.0, 100.0);
                        crate::windows::quota_icon(
                            &format!("{remaining:.0}"),
                            crate::windows::light_taskbar(),
                        )
                        .ok()
                    })
                    .or_else(|| app.default_window_icon().cloned());
                let _ = tray.set_icon(icon);
            }
        }
    }

    fn show_error(
        &self,
        app: &AppHandle,
        core: Option<&UsageService>,
        message: &'static str,
        refresh_failed: bool,
    ) {
        let mut view = self
            .view
            .read()
            .map(|view| view.clone())
            .unwrap_or_default();
        view.message = Some(message.to_string());
        view.codex_home = core.and_then(codex_home_text);
        view.refreshing = false;
        if refresh_failed {
            view.tray_refresh_error = Some(message);
        }
        self.publish(app, view);
    }

    fn exit(&self) {
        if !self.quitting.swap(true, Ordering::AcqRel) {
            #[cfg(target_os = "windows")]
            let _ = crate::windows::companion::mark_quitting();
            let _ = self.requests.send(Request::Quit);
        }
    }
}

fn tray_labels(view: &ViewState, clock: f64) -> (Option<String>, String) {
    let snapshot = view.snapshot();
    let quota = snapshot.and_then(|snapshot| snapshot.quota.as_ref());
    let stale = quota.is_some_and(|quota| quota.is_stale(clock));
    let error = view.tray_refresh_error.or_else(|| {
        snapshot
            .is_some_and(|snapshot| snapshot.quota_refresh_failed)
            .then_some("暂时无法获取最新额度。")
    });
    let mut tooltip = String::from("Codex Usage");
    let title = if let Some(quota) = quota {
        let remaining = (100.0 - quota.used_percent).clamp(0.0, 100.0);
        tooltip.push_str(&format!(" · 周额度剩余 {remaining:.0}%"));
        if let Some(time) = instant(quota.fetched_at) {
            tooltip.push_str(&format!(
                "\n额度获取于 {}",
                time.with_timezone(&Local).format("%Y-%m-%d %H:%M")
            ));
        }
        Some(format!(
            "{remaining:.0}%{}",
            if stale || error.is_some() { " !" } else { "" }
        ))
    } else if error.is_some() {
        tooltip.push_str(" · 暂未取得周额度");
        Some("!".into())
    } else {
        None
    };
    if stale {
        tooltip.push_str("\n额度为上次记录");
    }
    if let Some(error) = error {
        tooltip.push_str("\n刷新失败 · ");
        tooltip.push_str(error);
    }
    (title, tooltip)
}

#[tauri::command]
fn current_usage(state: State<'_, Arc<Desktop>>) -> Result<ViewState, String> {
    state
        .view
        .read()
        .map(|value| value.clone())
        .map_err(|_| "无法读取当前用量".into())
}

#[tauri::command]
async fn refresh_usage(app: AppHandle) -> bool {
    let Some(desktop) = app.try_state::<Arc<Desktop>>() else {
        return false;
    };
    request_manual_refresh(&desktop.requests).await
}

async fn request_manual_refresh(requests: &mpsc::Sender<Request>) -> bool {
    let (reply, receive) = oneshot::channel();
    requests
        .send(Request::Refresh(RefreshReason::Manual, Some(reply)))
        .is_ok()
        && receive.await.unwrap_or(false)
}

#[tauri::command]
async fn sync_settings(state: State<'_, Arc<Desktop>>) -> SettingsResult {
    let (reply, receive) = oneshot::channel();
    state.pending_settings.fetch_add(1, Ordering::Release);
    state
        .requests
        .send(Request::SyncSettings(reply))
        .map_err(|_| "设备同步服务已退出。")?;
    receive.await.map_err(|_| "设备同步服务已退出。")?
}

#[tauri::command]
async fn save_sync_settings(
    state: State<'_, Arc<Desktop>>,
    input: SyncSettingsInput,
) -> SettingsResult {
    let (reply, receive) = oneshot::channel();
    state.pending_settings.fetch_add(1, Ordering::Release);
    state
        .requests
        .send(Request::SaveSyncSettings(input, reply))
        .map_err(|_| "设备同步服务已退出。")?;
    receive.await.map_err(|_| "设备同步服务已退出。")?
}

#[tauri::command]
async fn test_sync_connection(
    app: AppHandle,
    input: SyncConnectionInput,
) -> Result<&'static str, &'static str> {
    let root = data_directory(&app).map_err(|_| "无法读取应用数据目录。")?;
    tauri::async_runtime::spawn_blocking(move || crate::desktop_sync::test_connection(&root, input))
        .await
        .map_err(|_| "同步连接测试未能完成，请重试。")?
}

#[tauri::command]
fn select_codex_home(app: AppHandle) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    if desktop.panel.choosing_home.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut dialog = app
        .dialog()
        .file()
        .set_title("选择包含 sessions 的 Codex Home");
    if let Some(window) = app.get_webview_window(WINDOW) {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder(move |selection| {
        desktop.panel.choosing_home.store(false, Ordering::Release);
        if let Some(path) = selection.and_then(|value| value.into_path().ok()) {
            let _ = desktop.requests.send(Request::Home(path));
        }
    });
}

#[tauri::command]
fn exit_usage(state: State<'_, Arc<Desktop>>) {
    state.exit();
}

#[tauri::command]
fn legacy_interface_style() -> Option<String> {
    #[cfg(target_os = "macos")]
    return crate::macos::legacy_interface_style();
    #[cfg(not(target_os = "macos"))]
    None
}

#[tauri::command]
fn hide_usage(window: WebviewWindow) {
    hide_panel(&window);
}

#[tauri::command]
fn set_panel_auto_hide_paused(state: State<'_, Arc<Desktop>>, paused: bool) {
    state.panel.set_paused(paused);
}

fn hide_panel(window: &WebviewWindow) {
    if let Some(desktop) = window.try_state::<Arc<Desktop>>() {
        desktop.panel.hidden();
    }
    let _ = window.hide();
    let _ = window.emit_to(
        EventTarget::webview_window(window.label()),
        PANEL_HIDDEN,
        (),
    );
}

#[tauri::command]
fn resize_usage_panel(window: WebviewWindow, has_model_rows: bool, has_device_rows: bool) {
    let height = if has_device_rows {
        564.0
    } else if has_model_rows {
        466.0
    } else {
        440.0
    };
    #[cfg(target_os = "macos")]
    crate::macos::panel::resize(&window, height);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window.set_size(LogicalSize::new(360.0, height));
        if let Some(rect) = window
            .app_handle()
            .tray_by_id(TRAY)
            .and_then(|tray| tray.rect().ok().flatten())
        {
            position_panel(&window, rect);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn position_panel(window: &WebviewWindow, rect: Rect) {
    // 不同显示器可能有不同缩放比例，先找托盘所在的屏幕，再计算面板位置。
    let icon = rect.position.to_physical::<f64>(1.0);
    let icon_size = rect.size.to_physical::<f64>(1.0);
    let x = icon.x + icon_size.width / 2.0;
    let y = icon.y + icon_size.height / 2.0;
    let Ok(Some(monitor)) = window.monitor_from_point(x, y) else {
        return;
    };
    let Ok(window_size) = window.outer_size() else {
        return;
    };
    let Ok(window_scale) = window.scale_factor() else {
        return;
    };
    let panel = window_size
        .to_logical::<f64>(window_scale)
        .to_physical::<f64>(monitor.scale_factor());
    let area = monitor.work_area();
    let left = f64::from(area.position.x);
    let top = f64::from(area.position.y);
    let right = left + f64::from(area.size.width);
    let bottom = top + f64::from(area.size.height);
    let gap = 4.0 * monitor.scale_factor();
    let below = icon.y + icon_size.height + gap;
    let preferred_y = if below + panel.height <= bottom {
        below
    } else {
        icon.y - panel.height - gap
    };
    let _ = window.set_position(PhysicalPosition::new(
        (x - panel.width / 2.0).clamp(left, (right - panel.width).max(left)),
        preferred_y.clamp(top, (bottom - panel.height).max(top)),
    ));
}

fn show_window(app: &AppHandle, refresh: bool, click: Option<(PhysicalPosition<f64>, Rect)>) {
    #[cfg(target_os = "windows")]
    if app
        .try_state::<Arc<Desktop>>()
        .is_some_and(|desktop| desktop.quitting.load(Ordering::Acquire))
    {
        return;
    }
    if let Some(window) = app.get_webview_window(WINDOW) {
        let visible_click = click.is_some() && window.is_visible().unwrap_or(false);
        #[cfg(target_os = "macos")]
        let same_screen = app
            .tray_by_id(TRAY)
            .and_then(|tray| crate::macos::panel::position(&window, &tray, click))
            .unwrap_or(false);
        #[cfg(not(target_os = "macos"))]
        let same_screen = true;
        if visible_click && same_screen {
            hide_panel(&window);
            return;
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(rect) = app
            .tray_by_id(TRAY)
            .and_then(|tray| tray.rect().ok().flatten())
        {
            position_panel(&window, rect);
        }
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if refresh && let Some(desktop) = app.try_state::<Arc<Desktop>>() {
            let _ = desktop
                .requests
                .send(Request::Refresh(RefreshReason::Opened, None));
        }
    }
}

pub fn run() -> Result<()> {
    #[cfg(target_os = "windows")]
    let quit = Arc::new(crate::windows::companion::QuitEvent::for_app()?);
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--companion") {
                show_window(app, true, None);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            current_usage,
            refresh_usage,
            sync_settings,
            save_sync_settings,
            test_sync_connection,
            select_codex_home,
            exit_usage,
            legacy_interface_style,
            hide_usage,
            set_panel_auto_hide_paused,
            resize_usage_panel
        ])
        .setup(move |app| {
            let app_handle = app.handle();
            let root = data_directory(app_handle)?;
            let profile = app.path().home_dir()?;
            #[cfg(target_os = "macos")]
            crate::macos::register_companion();
            let (requests, input) = mpsc::channel();
            let desktop = Arc::new(Desktop {
                requests,
                view: RwLock::new(ViewState {
                    refreshing: true,
                    ..ViewState::default()
                }),
                quitting: Arc::default(),
                panel: PanelAutoHide::default(),
                pending_settings: AtomicUsize::new(0),
            });
            app.manage(desktop.clone());

            #[cfg(target_os = "windows")]
            {
                app.manage(quit.clone());
                let companion_desktop = desktop.clone();
                let companion_app = app_handle.clone();
                std::thread::Builder::new()
                    .name("companion-exit".into())
                    .spawn(move || {
                        while !companion_desktop.quitting.load(Ordering::Acquire) {
                            match quit.wait(Duration::from_secs(1)) {
                                Ok(true) => {
                                    companion_desktop.exit();
                                    // 最后一次额度读取可能等待数秒，先收起界面，让后台完成保存。
                                    let closing_app = companion_app.clone();
                                    if let Err(error) =
                                        companion_app.run_on_main_thread(move || {
                                            if let Some(tray) = closing_app.tray_by_id(TRAY) {
                                                let _ = tray.set_visible(false);
                                            }
                                            if let Some(window) =
                                                closing_app.get_webview_window(WINDOW)
                                            {
                                                hide_panel(&window);
                                            }
                                        })
                                    {
                                        eprintln!("Could not hide exiting companion: {error:#}");
                                    }
                                    break;
                                }
                                Ok(false) => (),
                                Err(error) => {
                                    eprintln!("Companion exit listener failed: {error:#}");
                                    break;
                                }
                            }
                        }
                    })?;
                if let Err(error) = crate::windows::companion::ensure_watcher() {
                    eprintln!("Could not start Codex companion watcher: {error:#}");
                }
            }

            let open = MenuItem::with_id(app, "open", "打开 Codex Usage", true, None::<&str>)?;
            let refresh = MenuItem::with_id(app, "refresh", "刷新", true, None::<&str>)?;
            let home = MenuItem::with_id(app, "home", "选择目录…", true, None::<&str>)?;
            let close = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &refresh, &home, &close])?;
            TrayIconBuilder::with_id(TRAY)
                .icon(
                    app.default_window_icon()
                        .context("missing tray icon")?
                        .clone(),
                )
                .tooltip("Codex Usage")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let desktop = app.state::<Arc<Desktop>>();
                    match event.id().as_ref() {
                        "open" => show_window(app, true, None),
                        "refresh" => {
                            let _ = desktop
                                .requests
                                .send(Request::Refresh(RefreshReason::Manual, None));
                        }
                        "home" => {
                            show_window(app, false, None);
                            select_codex_home(app.clone());
                        }
                        "quit" => desktop.exit(),
                        _ => (),
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        position,
                        rect,
                        ..
                    } = event
                    {
                        show_window(tray.app_handle(), true, Some((position, rect)));
                    }
                })
                .build(app)?;

            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("usage-runtime".into())
                .spawn(move || worker(handle, desktop, input, root, profile))?;
            if !std::env::args_os().any(|arg| arg == "--companion") {
                show_window(app.handle(), false, None);
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } if window.label() == WINDOW => {
                api.prevent_close();
                if let Some(panel) = window.app_handle().get_webview_window(WINDOW) {
                    hide_panel(&panel);
                }
            }
            WindowEvent::Focused(false)
                if window.label() == WINDOW
                    && window.is_visible().unwrap_or(false)
                    && window
                        .try_state::<Arc<Desktop>>()
                        .is_some_and(|desktop| desktop.panel.should_hide()) =>
            {
                if let Some(panel) = window.app_handle().get_webview_window(WINDOW) {
                    hide_panel(&panel);
                }
            }
            _ => (),
        })
        .build(tauri::generate_context!())?;

    // 在事件循环启动前设置，否则 macOS 会先把应用加入程序坞。
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);

    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(app, true, None),
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            if let Some(desktop) = app.try_state::<Arc<Desktop>>() {
                api.prevent_exit();
                desktop.exit();
            }
        }
        _ => (),
    });
    Ok(())
}

fn data_directory(app: &AppHandle) -> Result<PathBuf> {
    // 路径沿用两个 Swift 版本的数据库位置。
    Ok(app.path().local_data_dir()?.join("Codex Usage"))
}

fn worker(
    app: AppHandle,
    desktop: Arc<Desktop>,
    input: mpsc::Receiver<Request>,
    root: PathBuf,
    profile: PathBuf,
) {
    let preference = root.join("codex-home.txt");
    let mut core = open_service(&root, &profile, &preference, &desktop.quitting);
    let mut sync = DeviceSync::load(&root);
    let changed = Arc::new(AtomicBool::new(false));
    let mut watched_home: Option<PathBuf> = None;
    let mut watcher: Option<RecommendedWatcher> = None;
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
            if let Ok(core) = core {
                let _ = core.close();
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
        let refresh = match request {
            Some(Request::Refresh(reason, reply)) => Some((reason, reply)),
            Some(Request::SyncSettings(reply)) => {
                desktop.pending_settings.fetch_sub(1, Ordering::AcqRel);
                let _ = reply.send(sync.settings());
                continue;
            }
            Some(Request::SaveSyncSettings(settings, reply)) => {
                desktop.pending_settings.fetch_sub(1, Ordering::AcqRel);
                let result = sync.save(settings);
                let saved = result.is_ok();
                let _ = reply.send(result);
                if saved {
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
                    match core.as_mut() {
                        Ok(core) => {
                            if let Some(snapshot) = core.current(clock).ok().or(previous) {
                                publish_current(
                                    &app,
                                    &desktop,
                                    core,
                                    &mut sync,
                                    snapshot,
                                    clock,
                                    Some(true),
                                );
                            }
                        }
                        Err(_) => desktop.publish(
                            &app,
                            ViewState {
                                presentation: previous.map(|snapshot| sync.local(snapshot, None)),
                                codex_home: None,
                                observed_at: Some(clock),
                                message: Some("无法打开用量数据库，请检查应用数据目录。".into()),
                                refreshing: false,
                                tray_refresh_error: Some(
                                    "无法打开用量数据库，请检查应用数据目录。",
                                ),
                            },
                        ),
                    }
                }
                continue;
            }
            Some(Request::Home(path)) => {
                if core.is_err() {
                    core = open_service(&root, &profile, &preference, &desktop.quitting);
                }
                match core.as_mut() {
                    Ok(core) => match select_home(&preference, core, path) {
                        Ok(()) => Some((RefreshReason::Manual, None)),
                        Err(_) => {
                            desktop.show_error(
                                &app,
                                Some(core),
                                "请选择包含 sessions 或 archived_sessions 的可读目录。",
                                false,
                            );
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
            None if changed.swap(false, Ordering::AcqRel) => {
                Some((RefreshReason::SessionsChanged, None))
            }
            None => None,
        };

        if let Some((reason, reply)) = refresh {
            if core.is_err() {
                core = open_service(&root, &profile, &preference, &desktop.quitting);
            }
            let succeeded = if let Ok(core) = core.as_mut() {
                let succeeded = refresh_and_publish(&app, &desktop, core, &mut sync, reason, clock);
                let home = core.codex_home();
                if watched_home != home {
                    watcher = home
                        .as_ref()
                        .and_then(|home| watch(home, Arc::clone(&changed)).ok());
                    watched_home = home;
                }
                succeeded
            } else {
                desktop.show_error(&app, None, "无法打开用量数据库，请检查应用数据目录。", true);
                false
            };
            if let Some(reply) = reply {
                let _ = reply.send(succeeded);
            }
        } else if let Ok(core) = core.as_mut() {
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
        // 直到切换 Codex Home 或退出，持续持有目录监听。
        let _ = watcher.as_ref();
    }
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

fn select_home(preference: &Path, core: &mut UsageService, path: PathBuf) -> Result<()> {
    let text = path.to_str().context("invalid Codex Home path")?;
    anyhow::ensure!(
        UsageService::valid_selected_home(&path),
        "invalid Codex Home"
    );
    let temporary = preference.with_extension("tmp");
    fs::write(&temporary, text)?;
    fs::rename(temporary, preference)?;
    core.select_home(path)
}

fn codex_home_text(core: &UsageService) -> Option<String> {
    core.codex_home()
        .map(|home| home.to_string_lossy().into_owned())
}

fn refresh_and_publish(
    app: &AppHandle,
    desktop: &Desktop,
    core: &mut UsageService,
    sync: &mut DeviceSync,
    reason: RefreshReason,
    now: f64,
) -> bool {
    let codex_home = codex_home_text(core);
    match core.refresh(reason, now, |snapshot| {
        // 配置同步后，刷新过程中的本机快照不能替换已展示的设备合计。
        let mut view = desktop
            .view
            .read()
            .map(|view| view.clone())
            .unwrap_or_default();
        if !sync.enabled() || view.presentation.is_none() {
            view.presentation = Some(sync.local(snapshot, None));
            view.observed_at = Some(now);
        }
        view.codex_home = codex_home.clone();
        view.message = None;
        view.refreshing = true;
        desktop.publish(app, view);
    }) {
        Ok(snapshot) => publish_current(
            app,
            desktop,
            core,
            sync,
            snapshot,
            now,
            (reason != RefreshReason::SessionsChanged).then_some(reason == RefreshReason::Manual),
        ),
        Err(_) => {
            desktop.show_error(app, Some(core), "读取用量失败，请点击刷新重试。", true);
            false
        }
    }
}

fn refresh_succeeded(presentation: &UsagePresentation) -> bool {
    !matches!(
        presentation.snapshot.status,
        Status::Stale | Status::Unavailable
    ) && !presentation.snapshot.quota_refresh_failed
        && (!presentation.sync.configured || presentation.sync.error.is_none())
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
    let message = if codex_home.is_none() {
        Some("未找到 Codex Home。".into())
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
                tray_refresh_error: None,
            },
        );
        succeeded
    };
    if !sync.enabled() {
        return publish(sync.local(snapshot, None));
    }
    let Ok(local) = core.local_usage(clock) else {
        let mut presentation = sync.local(snapshot, None);
        presentation.sync.error = Some("无法读取待同步的用量，请点击刷新重试。".into());
        return publish(presentation);
    };
    let attempt = transfer.filter(|manual| sync.due(*manual));
    if attempt.is_some() {
        if !sync.is_open() {
            let mut presentation = sync.local(local.snapshot.clone(), local.coverage);
            presentation.sync.syncing = true;
            publish(presentation);
        }
        sync.start();
    }
    let mut presentation = sync.presentation(&local);
    let transfer = attempt.filter(|_| sync.is_open() && !desktop.quitting.load(Ordering::Acquire));
    presentation.sync.syncing = transfer.is_some();
    if let Some(manual) = transfer {
        publish(presentation);
        sync.transfer(&local, clock, manual, || {
            desktop.quitting.load(Ordering::Acquire)
                || desktop.pending_settings.load(Ordering::Acquire) != 0
        });
        if desktop.quitting.load(Ordering::Acquire) {
            return false;
        }
        presentation = sync.presentation(&local);
    }
    publish(presentation)
}

fn watch(home: &Path, changed: Arc<AtomicBool>) -> Result<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|event| !matches!(event.kind, EventKind::Access(_))) {
            changed.store(true, Ordering::Release);
        }
    })?;
    for directory in SESSION_DIRECTORIES {
        let path = home.join(directory);
        if fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        {
            watcher.watch(&path, RecursiveMode::Recursive)?;
        }
    }
    Ok(watcher)
}

fn now() -> f64 {
    unix_seconds(SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_usage_without_a_codex_home_serializes_null() -> anyhow::Result<()> {
        let value = serde_json::to_value(ViewState::default())?;
        assert_eq!(value.get("codexHome"), Some(&serde_json::Value::Null));
        Ok(())
    }

    #[test]
    fn current_usage_reports_the_resolved_codex_home() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("custom Codex Home");
        fs::create_dir_all(home.join("sessions"))?;
        let core = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            Some(home.clone()),
        )?;
        let view = ViewState {
            codex_home: codex_home_text(&core),
            ..ViewState::default()
        };
        assert_eq!(
            serde_json::to_value(view)?["codexHome"],
            home.to_string_lossy().as_ref()
        );
        Ok(())
    }

    #[test]
    fn either_settings_or_the_directory_picker_can_hold_the_panel_open() {
        let guard = PanelAutoHide::default();
        assert!(guard.should_hide());
        guard.set_paused(true);
        assert!(!guard.should_hide());
        guard.choosing_home.store(true, Ordering::Release);
        guard.hidden();
        assert!(!guard.should_hide());
        guard.choosing_home.store(false, Ordering::Release);
        assert!(guard.should_hide());
    }

    #[test]
    fn manual_refresh_awaits_its_own_result() -> anyhow::Result<()> {
        let (requests, receive) = mpsc::channel();
        for succeeded in [true, false] {
            requests.send(Request::Refresh(RefreshReason::Opened, None))?;
            let submit = requests.clone();
            let task =
                tauri::async_runtime::spawn(async move { request_manual_refresh(&submit).await });

            assert!(matches!(
                receive.recv_timeout(Duration::from_secs(2))?,
                Request::Refresh(RefreshReason::Opened, None)
            ));
            let Request::Refresh(RefreshReason::Manual, Some(reply)) =
                receive.recv_timeout(Duration::from_secs(2))?
            else {
                panic!("manual refresh needs a dedicated completion channel");
            };
            assert!(reply.send(succeeded).is_ok());
            assert_eq!(tauri::async_runtime::block_on(task)?, succeeded);
        }
        drop(receive);
        assert!(!tauri::async_runtime::block_on(request_manual_refresh(
            &requests
        )));
        Ok(())
    }

    #[test]
    fn manual_refresh_requires_healthy_usage_quota_and_enabled_sync() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let mut core = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            None,
        )?;
        let mut presentation = UsagePresentation::local(core.current(1_700_000_000.0)?);
        for status in [Status::Stale, Status::Unavailable] {
            presentation.snapshot.status = status;
            assert!(!refresh_succeeded(&presentation));
        }

        presentation.snapshot.status = Status::LocalLive;
        presentation.snapshot.quota_refresh_failed = true;
        assert!(!refresh_succeeded(&presentation));

        presentation.snapshot.quota_refresh_failed = false;
        presentation.sync.error = Some("sync authentication failed".into());
        assert!(refresh_succeeded(&presentation));
        presentation.sync.configured = true;
        assert!(!refresh_succeeded(&presentation));
        presentation.sync.error = None;
        assert!(refresh_succeeded(&presentation));
        Ok(())
    }

    #[test]
    fn tray_warns_when_a_quota_is_stale_or_refresh_fails() -> anyhow::Result<()> {
        use chrono::{Local, TimeZone};
        use usage_core::model::QuotaSnapshot;

        let clock = 1_700_000_000.0;
        let root = tempfile::tempdir()?;
        let mut core = UsageService::open(
            &root.path().join("usage.sqlite"),
            root.path().to_path_buf(),
            None,
        )?;
        let mut snapshot = core.current(clock)?;
        snapshot.quota = Some(QuotaSnapshot {
            limit_id: "codex".into(),
            used_percent: 23.0,
            window_duration_minutes: 10080,
            starts_at: clock - 900.0,
            resets_at: clock + 3_600.0,
            fetched_at: clock,
        });
        let mut view = ViewState {
            presentation: Some(UsagePresentation::local(snapshot.clone())),
            ..ViewState::default()
        };
        let (title, tooltip) = tray_labels(&view, clock);
        let local = Local
            .timestamp_opt(1_700_000_000, 0)
            .unwrap()
            .format("%Y-%m-%d %H:%M");
        assert_eq!(title.as_deref(), Some("77%"));
        assert!(tooltip.contains(&local.to_string()));
        let (title, tooltip) = tray_labels(&view, clock + 601.0);
        assert_eq!(title.as_deref(), Some("77% !"));
        assert!(tooltip.contains("上次记录") && tooltip.contains(&local.to_string()));
        snapshot.quota_refresh_failed = true;
        view.presentation = Some(UsagePresentation::local(snapshot.clone()));
        let (title, tooltip) = tray_labels(&view, clock);
        assert_eq!(title.as_deref(), Some("77% !"));
        assert!(tooltip.contains("刷新失败") && tooltip.contains(&local.to_string()));
        snapshot.quota = None;
        view.presentation = Some(UsagePresentation::local(snapshot));
        assert!(tray_labels(&view, clock).1.contains("刷新失败"));
        Ok(())
    }
}
