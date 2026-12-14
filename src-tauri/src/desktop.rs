use crate::desktop_sync::{
    DeviceSync, SyncConnectionInput, SyncSettings, SyncSettingsInput, SyncSettingsView, SyncUpdate,
};
use anyhow::{Context, Result};
use chrono::Local;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
use usage_core::sync::UsagePresentation;

mod runtime;
#[cfg(test)]
mod tests;
mod tray;
mod watch;

const WINDOW: &str = "usage";
const EVENT: &str = "usage-snapshot";
const PANEL_HIDDEN: &str = "usage-panel-hidden";
const TRAY: &str = "usage";

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewState {
    revision: u64,
    quota_stale: bool,
    remaining_percent: Option<u8>,
    notice: Option<Notice>,
    #[serde(flatten)]
    presentation: Option<UsagePresentation>,
    codex_home: Option<String>,
    observed_at: Option<f64>,
    message: Option<String>,
    refreshing: bool,
    #[serde(skip)]
    tray_refresh_error: Option<&'static str>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum Notice {
    MissingHome,
    InvalidHome,
}

impl ViewState {
    fn replace(&mut self, mut next: Self) {
        next.revision = self.revision + 1;
        if let Some(quota) = next.snapshot().and_then(|snapshot| snapshot.quota.as_ref()) {
            let remaining = quota.remaining_percent();
            next.quota_stale = quota.is_stale(next.observed_at.unwrap_or_else(now));
            next.remaining_percent = Some(remaining);
        }
        *self = next;
    }

    fn snapshot(&self) -> Option<&UsageSnapshot> {
        self.presentation.as_ref().map(|view| &view.snapshot)
    }
}

type SettingsResult = Result<SyncSettingsView, &'static str>;

enum Request {
    Refresh(RefreshReason, Option<oneshot::Sender<bool>>),
    Home(PathBuf),
    SyncUpdate(Box<SyncUpdate>),
    SyncSettings(oneshot::Sender<SettingsResult>),
    ApplySyncSettings(SyncSettings, oneshot::Sender<SettingsResult>),
    Quit,
}

struct Desktop {
    requests: mpsc::Sender<Request>,
    saving_settings: tokio::sync::Mutex<()>,
    view: RwLock<ViewState>,
    quitting: Arc<AtomicBool>,
    panel: PanelAutoHide,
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
        let Ok(mut latest) = self.view.write() else {
            return;
        };
        latest.replace(view);
        let view = latest.clone();
        drop(latest);
        self.update_tray(app, &view);
        let _ = app.emit(EVENT, view);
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
        view.notice = (!refresh_failed).then_some(Notice::InvalidHome);
        view.codex_home = core.and_then(runtime::codex_home_text);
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
    state
        .requests
        .send(Request::SyncSettings(reply))
        .map_err(|_| "设备同步服务已退出。")?;
    receive.await.map_err(|_| "设备同步服务已退出。")?
}

#[tauri::command]
async fn save_sync_settings(
    app: AppHandle,
    state: State<'_, Arc<Desktop>>,
    input: SyncSettingsInput,
) -> SettingsResult {
    // 串行化从读旧设置到启用新版本的全过程，但系统凭据弹窗不能占住用量线程。
    let _guard = state.saving_settings.lock().await;
    if state.quitting.load(Ordering::Acquire) {
        return Err("设备同步服务已退出。");
    }
    let root = data_directory(&app).map_err(|_| "无法读取应用数据目录。")?;
    let saved = crate::desktop_sync::save_in_background(
        root,
        input,
        crate::desktop_sync::NativeCredentials,
    )
    .await
    .map_err(|_| "同步设置保存未能完成，请重试。")??;
    let (reply, receive) = oneshot::channel();
    state
        .requests
        .send(Request::ApplySyncSettings(saved, reply))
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
                saving_settings: Default::default(),
                view: RwLock::new(ViewState {
                    refreshing: true,
                    ..ViewState::default()
                }),
                quitting: Arc::default(),
                panel: PanelAutoHide::default(),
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
                .spawn(move || runtime::worker(handle, desktop, input, root, profile))?;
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

fn now() -> f64 {
    unix_seconds(SystemTime::now())
}
