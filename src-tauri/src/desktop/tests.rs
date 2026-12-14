use super::runtime::{codex_home_text, refresh_succeeded};
use super::tray::tray_labels;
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
    assert!(!refresh_succeeded(&presentation));
    presentation.sync.configured = true;
    assert!(!refresh_succeeded(&presentation));
    presentation.sync.error = None;
    assert!(!refresh_succeeded(&presentation));
    presentation.combined_available = true;
    presentation.sync.syncing = true;
    assert!(!refresh_succeeded(&presentation));
    presentation.sync.syncing = false;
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
    snapshot.quota.as_mut().unwrap().used_percent = 37.5;
    snapshot.quota_refresh_failed = false;
    view.replace(ViewState {
        presentation: Some(UsagePresentation::local(snapshot.clone())),
        observed_at: Some(clock),
        ..ViewState::default()
    });
    assert_eq!(view.remaining_percent, Some(63));
    assert_eq!(tray_labels(&view, clock).0.as_deref(), Some("63%"));
    assert!(!view.quota_stale);
    view.replace(ViewState {
        observed_at: Some(clock + 601.),
        ..view.clone()
    });
    assert!(view.quota_stale);
    snapshot.quota_refresh_failed = true;
    snapshot.quota = None;
    view.presentation = Some(UsagePresentation::local(snapshot));
    assert!(tray_labels(&view, clock).1.contains("刷新失败"));
    Ok(())
}

#[test]
fn snapshots_are_ordered_even_at_the_same_clock() {
    let mut view = ViewState::default();
    let older = view.clone();
    view.replace(older.clone());
    view.replace(older);
    assert_eq!(view.revision, 2);
}

#[test]
fn real_local_scan_states_render_in_overview_and_trend() -> anyhow::Result<()> {
    use chrono::TimeZone;
    let root = tempfile::tempdir()?;
    let time = Local
        .with_ymd_and_hms(2026, 10, 22, 12, 0, 0)
        .earliest()
        .unwrap();
    let now = time.timestamp() as f64;
    let record = |n: i64| {
        serde_json::json!({"timestamp":(time-chrono::Duration::seconds(1)).to_rfc3339(),
        "type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{
        "input_tokens":n,"cached_input_tokens":0,"output_tokens":0}}}})
        .to_string()
            + "\n"
    };
    let mut views = std::collections::BTreeMap::new();
    for (name, contents) in [
        ("unscanned", None),
        ("empty", Some(String::new())),
        ("tail", Some(record(20).trim_end().into())),
        ("invalid", Some(record(-1))),
        ("partial", Some(record(20) + &record(-1))),
    ] {
        let home = root.path().join(name);
        fs::create_dir_all(&home)?;
        let mut core =
            UsageService::open(&home.join("test.sqlite"), home.clone(), Some(home.clone()))?;
        if let Some(contents) = contents {
            fs::create_dir(home.join("sessions"))?;
            if !contents.is_empty() {
                fs::write(home.join("sessions/sample.jsonl"), contents)?;
            }
            core.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
        }
        let local = core.local_usage(now)?;
        views.insert(
            name,
            ViewState {
                presentation: Some(UsagePresentation::local_scan(
                    local.snapshot.clone(),
                    Some(&local),
                )),
                observed_at: Some(now),
                ..ViewState::default()
            },
        );
    }
    let input = root.path().join("views.json");
    fs::write(&input, serde_json::to_vec(&views)?)?;
    let output = std::process::Command::new("node")
        .arg("../tests/render-local.mjs")
        .arg(input)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
