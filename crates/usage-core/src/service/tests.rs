use super::*;
use crate::model::{FileCursor, StoredUsageEvent, TokenBreakdown};
use std::fs;

#[test]
fn history_uses_local_tokens_and_keeps_the_official_cache() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut service = UsageService::open(
        &root.path().join("usage.sqlite"),
        root.path().to_path_buf(),
        None,
    )?;
    let now = 1_785_000_000.0;
    let occurred_at = now - 86_400.0;
    let day = local_day(occurred_at, &Local).unwrap();
    service.store.insert(&[StoredUsageEvent {
        signature: vec![0xAB; 32],
        occurred_at,
        local_day: day,
        usage: TokenBreakdown {
            input_tokens: 70,
            cached_input_tokens: 10,
            output_tokens: 30,
        },
        model: Some("first-model".into()),
    }])?;
    let legacy = rusqlite::Connection::open(root.path().join("usage.sqlite"))?;
    legacy.execute(
        "INSERT INTO official_usage_days VALUES (?1,9000,?2)",
        rusqlite::params![day.to_string(), now],
    )?;
    let snapshot = service.current(now)?;
    let past = snapshot
        .recent_days
        .iter()
        .find(|row| row.day == day)
        .unwrap();
    assert_eq!(past.displayed_tokens, 100);
    assert_eq!(
        legacy.query_row("SELECT tokens FROM official_usage_days", [], |row| row
            .get::<_, i64>(0))?,
        9000
    );
    Ok(())
}

#[test]
fn sync_export_uses_scan_watermark_and_uncorrected_active_quota() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join("codex");
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions)?;
    fs::write(
        sessions.join("fixture.jsonl"),
        include_str!("../../tests/fixtures/session-repeated-token-count.jsonl"),
    )?;
    let start = 1_792_598_400.0;
    let scanned_at = start + 16.0 * 86_400.0;
    let mut service = UsageService::open(
        &root.path().join("usage.sqlite"),
        root.path().to_path_buf(),
        Some(home.clone()),
    )?;
    let quota = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 18.0,
        window_duration_minutes: 10_080,
        starts_at: scanned_at - 3000.0,
        resets_at: scanned_at + 601_800.0,
        fetched_at: scanned_at - 600.0,
    };
    let hint = QuotaSnapshot {
        used_percent: 22.0,
        fetched_at: scanned_at - 300.0,
        ..quota.clone()
    };
    service.store.save_quota(&quota)?;
    service.store.ingest(
        &[],
        &[hint],
        &FileCursor {
            path_hash: vec![0x41; 32],
            device_id: 0,
            inode: 0,
            committed_offset: 0,
            previous_total: None,
            model: None,
        },
    )?;
    assert_eq!(service.local_usage(scanned_at)?.coverage, None);
    let mut state = RefreshState::default();
    let mut failed = false;
    service.index(&mut state, &mut failed, start, scanned_at)?;
    assert!(!failed);
    let now = scanned_at + 60.0;
    let exported = service.local_usage(now)?;
    assert_eq!(
        exported.coverage,
        Some(Coverage {
            from_ms: (start * 1000.0) as i64,
            to_ms: (scanned_at * 1000.0) as i64,
        })
    );
    assert!(
        !exported.events.is_empty(),
        "the real JSONL fixture was indexed"
    );
    assert_eq!(exported.quota_history.as_slice(), [quota]);

    service.quitting.store(true, Ordering::Release);
    assert!(service.index(&mut state, &mut failed, start, now).is_err());
    service.quitting.store(false, Ordering::Release);
    assert_eq!(service.local_usage(now)?.coverage, exported.coverage);
    Ok(())
}

#[test]
fn missing_saved_home_is_not_passed_to_codex() -> Result<()> {
    let root = tempfile::tempdir()?;
    let selected = root.path().join("selected");
    fs::create_dir_all(selected.join("sessions"))?;
    let service = UsageService::open(
        &root.path().join("usage.sqlite"),
        root.path().to_path_buf(),
        Some(selected.clone()),
    )?;
    assert_eq!(service.selected_home(), Some(selected.as_path()));
    fs::rename(&selected, root.path().join("moved"))?;
    assert_eq!(service.selected_home(), None);
    Ok(())
}

#[test]
fn preview_final_export_and_idle_refresh_share_a_single_event_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join("sessions"))?;
    let mut service = UsageService::open(
        &root.path().join("data.sqlite"),
        root.path().into(),
        Some(root.path().into()),
    )?;
    let now = 1_785_000_000.0;
    let mut preview = None;
    let snapshot = service.refresh(RefreshReason::SessionsChanged, now, |s| preview = Some(s))?;
    assert_eq!(preview.unwrap(), snapshot);
    let a = service.local_usage(now)?;
    service.refresh(RefreshReason::SessionsChanged, now + 10.0, |_| {})?;
    let b = service.local_usage(now + 10.0)?;
    assert!(Arc::ptr_eq(&a.events, &b.events));
    assert_eq!(service.store.event_reads.get(), 1);
    assert!(b.coverage.unwrap().to_ms > a.coverage.unwrap().to_ms);
    Ok(())
}

#[test]
fn projection_expires_at_midnight_reset_future_event_and_stale_threshold() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut service = UsageService::open(&dir.path().join("db"), dir.path().into(), None)?;
    let midnight = Local
        .with_ymd_and_hms(2026, 10, 22, 0, 0, 0)
        .earliest()
        .unwrap()
        .timestamp() as f64;
    let now = midnight - 100.;
    let reset = now + 1200.;
    service.store.insert(&[StoredUsageEvent {
        occurred_at: now + 10.,
        signature: vec![1; 32],
        model: None,
        local_day: local_day(now, &Local).unwrap(),
        usage: TokenBreakdown {
            input_tokens: 10,
            ..Default::default()
        },
    }])?;
    service.store.save_quota(&QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 12.,
        starts_at: reset - 604800.,
        resets_at: reset,
        window_duration_minutes: 10080,
        fetched_at: now,
    })?;
    assert_eq!(service.current(now)?.today.displayed_tokens, 0);
    assert_eq!(service.current(now + 10.)?.today.displayed_tokens, 10);
    assert_eq!(service.current(midnight)?.today.displayed_tokens, 0);
    assert_eq!(
        service.current(midnight)?.recent_days[5].displayed_tokens,
        10
    );
    assert_eq!(
        service.current(now + 600.)?.status,
        crate::model::Status::LocalLive
    );
    assert_eq!(
        service.current(now + 601.)?.status,
        crate::model::Status::Stale
    );
    assert!(service.current(reset - 1.)?.current_cycle.is_some());
    assert!(service.current(reset)?.current_cycle.is_none());
    Ok(())
}

#[test]
fn future_quota_cannot_replace_the_current_header_early() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut service =
        UsageService::open(&root.path().join("data.sqlite"), root.path().into(), None)?;
    let now = 1_785_000_000.;
    let current = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 10.,
        window_duration_minutes: 10_080,
        starts_at: now - 10.,
        resets_at: now + 604790.,
        fetched_at: now,
    };
    let future = QuotaSnapshot {
        used_percent: 20.,
        fetched_at: now + 60.,
        ..current.clone()
    };
    service.store.save_quota(&current)?;
    service.store.save_quota(&future)?;
    assert_eq!(service.current(now)?.quota, Some(current));
    assert_eq!(service.current(now + 60.)?.quota, Some(future));
    Ok(())
}

#[test]
fn incremental_read_reuses_only_the_prefix_before_the_earliest_insert() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let path = dir.join("a.jsonl");
    let row = |minute: u32| {
        serde_json::json!({
            "timestamp": format!("2024-01-01T11:{minute:02}:00Z"), "type":"event_msg",
            "payload":{"type":"token_count","info":{"last_token_usage":{
                "input_tokens":minute, "cached_input_tokens":0, "output_tokens":1
            }}}
        })
        .to_string()
            + "\n"
    };
    let now = 1_704_110_400.;
    let mut service = UsageService::open(
        &root.path().join("usage.sqlite"),
        root.path().into(),
        Some(root.path().into()),
    )?;
    fs::write(&path, row(40) + &row(50))?;
    service.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
    let initial = service.local_usage(now)?;
    fs::write(&path, row(40) + &row(50) + &row(55) + &row(45))?;
    service.refresh_files(std::slice::from_ref(&path), now + 1.)?;
    let next = service.local_usage(now + 1.)?;
    assert_eq!(initial.events.len(), 2);
    assert_eq!(next.events.len(), 4);
    assert_eq!(service.store.last_read_from.get(), Some(now - 15. * 60.));
    assert_eq!(
        next.events
            .iter()
            .map(|e| e.usage.input_tokens)
            .collect::<Vec<_>>(),
        [40, 45, 50, 55]
    );
    // 重写可能令任何旧事件失效，此时必须按整个窗口查询。
    fs::write(&path, row(58))?;
    service.refresh_files(&[path], now + 2.)?;
    let rewritten = service.local_usage(now + 2.)?;
    assert_eq!(rewritten.events.len(), 1);
    assert_eq!(
        service.store.last_read_from.get(),
        Some(rewritten.history_start)
    );
    Ok(())
}

#[test]
fn midnight_projection_starts_a_new_cycle_day_on_the_next_tick() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut service = UsageService::open(&dir.path().join("db"), dir.path().into(), None)?;
    let midnight = Local
        .with_ymd_and_hms(2026, 10, 22, 0, 0, 0)
        .earliest()
        .unwrap()
        .timestamp() as f64;
    service.store.save_quota(&QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 20.,
        starts_at: midnight - 86400.,
        resets_at: midnight + 6. * 86400.,
        window_duration_minutes: 10080,
        fetched_at: midnight - 10.,
    })?;
    for with_event in [false, true] {
        if with_event {
            service.store.insert(&[StoredUsageEvent {
                occurred_at: midnight,
                signature: vec![5; 32],
                model: None,
                local_day: local_day(midnight, &Local).unwrap(),
                usage: TokenBreakdown {
                    input_tokens: 15,
                    ..Default::default()
                },
            }])?;
        }
        service.current(midnight)?;
        for delta in [0.001, 10.] {
            let warm = service.current(midnight + delta)?;
            service.projection = None;
            let cold = service.current(midnight + delta)?;
            assert_eq!(
                warm.current_cycle.as_ref().unwrap().daily_usage,
                cold.current_cycle.as_ref().unwrap().daily_usage
            );
        }
    }
    Ok(())
}

#[test]
fn enabling_sync_with_empty_manifest_preserves_confirmed_midnight_hint() -> Result<()> {
    use crate::sync::{SyncConfig, SyncDevice, SyncEngine, SyncPlatform};
    let dir = tempfile::tempdir()?;
    let mut service = UsageService::open(&dir.path().join("db"), dir.path().into(), None)?;
    let midnight = Local
        .with_ymd_and_hms(2026, 10, 22, 0, 0, 0)
        .earliest()
        .unwrap()
        .timestamp() as f64;
    let quota = |delta, percent| QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: percent,
        starts_at: midnight - 86400.,
        resets_at: midnight + 6. * 86400.,
        window_duration_minutes: 10080,
        fetched_at: midnight + delta,
    };
    service.store.save_quota(&quota(-10800., 10.))?;
    service.store.save_quota(&quota(43140., 25.))?;
    service.store.ingest(
        &[],
        &[quota(-60., 20.)],
        &FileCursor {
            path_hash: vec![4; 32],
            device_id: 1,
            inode: 1,
            committed_offset: 30,
            previous_total: None,
            model: None,
        },
    )?;
    let local = service.local_usage(midnight + 43200.)?;
    assert_eq!(local.snapshot.today.quota_consumed_percent, Some(5.));
    assert_eq!(local.quota_history.len(), 2);
    let device = SyncDevice::new("Test", SyncPlatform::Macos)?;
    let token = device.id.clone();
    let mut engine = SyncEngine::open(
        dir.path(),
        SyncConfig::new("http://127.0.0.1", device)?,
        token,
    )?;
    assert_eq!(
        engine
            .presentation(&local)
            .snapshot
            .today
            .quota_consumed_percent,
        Some(5.)
    );
    Ok(())
}

#[test]
fn expanded_history_after_clock_rollback_recovers_available_files_and_limits_missing_coverage()
-> Result<()> {
    let day = 86400.;
    let start = Local
        .with_ymd_and_hms(2026, 10, 22, 0, 0, 0)
        .earliest()
        .unwrap()
        .timestamp() as f64;
    let now = start + 3600.;
    for available in [false, true] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("sessions"))?;
        let file = root.join("sessions/history.jsonl");
        let row = |at: f64, n: i64| {
            serde_json::json!({"type":"event_msg","timestamp":instant(at).unwrap().to_rfc3339(),
            "payload":{"type":"token_count","info":{"last_token_usage":{
                "input_tokens":n,"cached_input_tokens":0,"output_tokens":0}}}})
            .to_string()
                + "\n"
        };
        fs::write(&file, row(start - 54. * day, 600) + &row(start, 20))?;
        let open = || UsageService::open(&root.join("data.db"), root.into(), Some(root.into()));
        let mut service = open()?;
        for t in [start, start + 7. * day] {
            service.store.save_quota(&QuotaSnapshot {
                limit_id: "codex".into(),
                used_percent: 20.,
                starts_at: t,
                resets_at: t + 7. * day,
                window_duration_minutes: 10080,
                fetched_at: t + 300.,
            })?;
        }
        service.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
        assert_eq!(service.local_usage(now)?.events.len(), 2);
        service.refresh(RefreshReason::SessionsChanged, now + 7. * day, |_| {})?;
        assert_eq!(service.store.events(0., now)?.len(), 1);
        drop(service);
        if !available {
            fs::rename(&file, root.join("moved"))?;
        }
        let mut service = open()?;
        service.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
        let data = service.local_usage(now)?;
        if available {
            assert_eq!(
                data.events.iter().map(|e| e.usage.total()).sum::<i64>(),
                620
            );
        } else {
            assert!(
                data.verified_coverage()
                    .iter()
                    .all(|range| range.from_ms > ((start - 54. * day) * 1000.) as i64)
            );
        }
    }
    Ok(())
}

fn write_retention_fixture(root: &Path, now: Timestamp) -> Result<()> {
    fs::create_dir(root.join("sessions"))?;
    let file = root.join("sessions/old.jsonl");
    fs::write(
        &file,
        concat!(
            r#"{"type":"event_msg","timestamp":"2024-01-01T10:00:00Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":42,"cached_input_tokens":0,"output_tokens":0}}}}"#,
            "\n"
        ),
    )?;
    // 使用与模拟时钟一致的文件时间，让文件在一百天后确实离开扫描范围。
    fs::File::options()
        .write(true)
        .open(&file)?
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(now as u64))?;
    Ok(())
}

#[test]
fn old_events_and_unreferenced_checkpoints_expire_without_an_active_quota() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let now = 1_704_110_400.;
    write_retention_fixture(root, now)?;
    let mut service = UsageService::open(&root.join("db"), root.into(), Some(root.into()))?;
    service.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
    assert_eq!(service.store.events(0., now)?.len(), 1);
    service.refresh(RefreshReason::SessionsChanged, now + 100. * 86400., |_| {})?;
    let db = rusqlite::Connection::open(root.join("db"))?;
    for table in ["usage_events", "session_checkpoints", "file_cursors"] {
        assert_eq!(
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))?,
            0,
            "{table}"
        );
    }
    Ok(())
}

#[test]
fn active_files_keep_checkpoints_even_when_their_events_precede_origin_tracking() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let now = 1_704_110_400.;
    write_retention_fixture(root, now)?;
    let open = |name: &str| UsageService::open(&root.join(name), root.into(), Some(root.into()));
    let events = {
        let mut source = open("reference")?;
        source.refresh(RefreshReason::SessionsChanged, now, |_| {})?;
        source.store.events(0., now)?
    };
    open("legacy")?.store.insert(&events)?;
    let db = rusqlite::Connection::open(root.join("legacy"))?;
    for (elapsed, expected) in [(0., 1), (86400., 1), (100. * 86400., 0)] {
        let mut service = open("legacy")?;
        service.refresh(RefreshReason::SessionsChanged, now + elapsed, |_| {})?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM event_origins", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        for table in ["usage_events", "file_cursors", "session_checkpoints"] {
            assert_eq!(
                db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                expected,
                "{table}"
            );
        }
    }
    Ok(())
}
