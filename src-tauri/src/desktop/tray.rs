use super::*;

impl Desktop {
    pub(super) fn update_tray(&self, app: &AppHandle, view: &ViewState) {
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
                        let remaining = quota.remaining_percent();
                        crate::windows::quota_icon(
                            &format!("{remaining}"),
                            crate::windows::light_taskbar(),
                        )
                        .ok()
                    })
                    .or_else(|| app.default_window_icon().cloned());
                let _ = tray.set_icon(icon);
            }
        }
    }
}

pub(super) fn tray_labels(view: &ViewState, clock: f64) -> (Option<String>, String) {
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
        let remaining = quota.remaining_percent();
        tooltip.push_str(&format!(" · 周额度剩余 {remaining}%"));
        if let Some(time) = instant(quota.fetched_at) {
            tooltip.push_str(&format!(
                "\n额度获取于 {}",
                time.with_timezone(&Local).format("%Y-%m-%d %H:%M")
            ));
        }
        Some(format!(
            "{remaining}%{}",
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
