use std::fs;
use std::path::Path;
use usage_core::service::{RefreshReason, UsageService};

const NOW: f64 = 1_704_110_400.0;

fn record(minute: u32, count: i64) -> String {
    serde_json::json!({
        "timestamp": format!("2024-01-01T11:{minute:02}:00Z"),
        "type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{
            "input_tokens":count,"cached_input_tokens":0,"output_tokens":0
        }}}
    })
    .to_string()
        + "\n"
}

fn open(root: &Path) -> anyhow::Result<UsageService> {
    UsageService::open(
        &root.join("usage.sqlite"),
        root.to_owned(),
        Some(root.to_owned()),
    )
}

fn refresh(service: &mut UsageService) -> anyhow::Result<i64> {
    service.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
    assert!(!service.has_server());
    Ok(service
        .local_usage(NOW)?
        .events
        .iter()
        .map(|v| v.usage.total())
        .sum())
}

#[test]
fn replay_with_missing_prefix_is_independent_of_file_order() -> anyhow::Result<()> {
    let tail = record(2, 150);
    let full = record(1, 100) + &tail;
    for (first, second) in [(&full, &tail), (&tail, &full)] {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        fs::write(dir.join("1.jsonl"), first)?;
        fs::write(dir.join("2.jsonl"), second)?;
        assert_eq!(refresh(&mut open(root.path())?)?, 150);
        assert_eq!(refresh(&mut open(root.path())?)?, 150);
    }
    Ok(())
}

#[test]
fn same_size_rewrite_replaces_only_the_rewritten_files_contribution() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let path = dir.join("changed.jsonl");
    fs::write(&path, record(1, 120))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 120);
    fs::write(&path, record(2, 180))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 180);
    fs::write(dir.join("backup.jsonl"), record(2, 180))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 180);
    fs::write(&path, record(3, 200))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 380);
    Ok(())
}

#[test]
fn invalid_count_and_partial_tail_cannot_advance_scan_coverage() -> anyhow::Result<()> {
    for contents in [record(1, -100), record(1, 100).trim_end().to_owned()] {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        let path = dir.join("active.jsonl");
        fs::write(&path, contents)?;
        let mut service = open(root.path())?;
        for _ in 0..2 {
            assert_eq!(refresh(&mut service)?, 0);
            assert!(service.local_usage(NOW)?.coverage.is_none());
        }
        fs::write(&path, record(1, 100))?;
        assert_eq!(refresh(&mut service)?, 100);
        assert!(service.local_usage(NOW)?.coverage.is_some());
    }
    Ok(())
}

#[test]
fn switching_home_keeps_device_history_and_resets_coverage_only() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    for (home, count) in [(root.path(), 120), (other.path(), 230)] {
        fs::create_dir(home.join("sessions"))?;
        fs::write(home.join("sessions/active.jsonl"), record(1, count))?;
    }
    let mut service = open(root.path())?;
    assert_eq!(refresh(&mut service)?, 120);
    service.select_home(other.path().to_owned())?;
    assert_eq!(service.local_usage(NOW)?.coverage, None);
    assert_eq!(refresh(&mut service)?, 350);
    service.select_home(root.path().to_owned())?;
    assert_eq!(refresh(&mut service)?, 350);
    Ok(())
}

#[test]
fn changed_files_do_not_claim_a_full_scan_and_unknown_files_force_one() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let first = dir.join("one.jsonl");
    let second = dir.join("two.jsonl");
    fs::write(&first, record(1, 120))?;
    let mut service = open(root.path())?;
    assert_eq!(refresh(&mut service)?, 120);
    let before = service.local_usage(NOW)?.coverage;
    fs::write(&first, record(1, 120) + &record(2, 150))?;
    fs::write(&second, record(3, 40))?;
    service.refresh_files(std::slice::from_ref(&first), NOW + 1.)?;
    let data = service.local_usage(NOW + 1.)?;
    assert_eq!(data.coverage, before);
    assert_eq!(data.events.len(), 2);
    service.refresh_files(&[second], NOW + 2.)?;
    let data = service.local_usage(NOW + 2.)?;
    assert!(data.coverage.unwrap().to_ms > before.unwrap().to_ms);
    assert_eq!(data.events.len(), 3);
    fs::write(&first, record(1, 120) + &record(2, 150) + &record(4, -1))?;
    service.refresh_files(&[first], NOW + 3.)?;
    let partial = service.local_usage(NOW + 3.)?;
    assert_eq!(partial.coverage, data.coverage);
    assert!(
        partial
            .failed_sources
            .contains(&usage_core::model::FailureSource::SessionIndexing)
    );
    Ok(())
}

fn single(minute: u32, count: i64) -> String {
    record(minute, count).replace("total_token_usage", "last_token_usage")
}

#[test]
fn rewrite_recalculates_dependent_deltas_and_model_even_when_signatures_match() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let file = dir.join("one.jsonl");
    let context = |name: &str| {
        format!("{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"{name}\"}}}}\n")
    };
    let mut service = open(root.path())?;
    fs::write(&file, context("alpha") + &record(1, 100) + &record(2, 150))?;
    assert_eq!(refresh(&mut service)?, 150);
    let corrected = context("bravo") + &record(1, 120) + &record(2, 150);
    fs::write(&file, &corrected)?;
    assert_eq!(refresh(&mut service)?, 150);
    let data = service.local_usage(NOW)?;
    assert!(data.failed_sources.is_empty());
    assert_eq!(data.events[1].usage.input_tokens, 30);
    assert!(
        data.events
            .iter()
            .all(|e| e.model.as_deref() == Some("bravo"))
    );
    drop(service);
    fs::write(&file, corrected + &record(3, 180))?;
    let mut reopened = open(root.path())?;
    assert_eq!(refresh(&mut reopened)?, 180);
    assert!(reopened.local_usage(NOW)?.failed_sources.is_empty());
    Ok(())
}

#[test]
fn changed_middle_and_append_are_not_treated_as_a_pure_append() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let file = dir.join("log.jsonl");
    let pad = serde_json::json!({"type":"response_item","payload":{"body":"x".repeat(5500)}})
        .to_string()
        + "\n";
    let mut service = open(root.path())?;
    fs::write(&file, pad.clone() + &single(1, 100) + &pad)?;
    assert_eq!(refresh(&mut service)?, 100);
    fs::write(&file, pad.clone() + &single(1, 220) + &pad + &single(2, 30))?;
    service.refresh_files(std::slice::from_ref(&file), NOW + 1.)?;
    assert_eq!(refresh(&mut service)?, 250);
    drop(service);
    assert_eq!(refresh(&mut open(root.path())?)?, 250);
    Ok(())
}

#[test]
fn single_counts_between_cumulative_observations_survive_restart() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let file = dir.join("log.jsonl");
    let partial = record(1, 100) + &single(2, 30);
    fs::write(&file, &partial)?;
    assert_eq!(refresh(&mut open(root.path())?)?, 130);
    fs::write(&file, partial + &record(3, 150))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 150);
    Ok(())
}

#[test]
fn linked_sessions_are_not_a_valid_selection_or_proof_of_empty_usage() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("other");
    fs::create_dir(&dir)?;
    fs::write(dir.join("log.jsonl"), record(1, 345))?;
    let sessions = root.path().join("sessions");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dir, &sessions)?;
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&sessions)
            .arg(&dir)
            .status()?
            .success()
    );
    assert_eq!(
        usage_core::service::session_roots(root.path()),
        Err("sessions")
    );
    assert!(!UsageService::valid_selected_home(root.path()));
    fs::create_dir(root.path().join("archived_sessions"))?;
    assert!(!UsageService::valid_selected_home(root.path()));
    assert_eq!(
        usage_core::service::session_roots(root.path()),
        Err("sessions")
    );
    fs::rename(&sessions, root.path().join("linked"))?;
    fs::rename(&dir, &sessions)?;
    assert!(UsageService::valid_selected_home(root.path()));
    assert_eq!(refresh(&mut open(root.path())?)?, 345);
    Ok(())
}

#[test]
fn failed_local_scan_never_presents_a_copyable_zero() -> anyhow::Result<()> {
    use usage_core::sync::UsagePresentation;
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    fs::write(dir.join("bad.jsonl"), record(1, -1))?;
    let mut service = open(root.path())?;
    refresh(&mut service)?;
    let preview = UsagePresentation::local(service.current(NOW)?);
    assert!(!preview.snapshot.today.reading.visible);
    Ok(())
}

#[test]
fn mixed_counts_handle_first_single_and_do_not_invent_resets() -> anyhow::Result<()> {
    for (first, next, tokens, failed) in [
        (single(1, 30), record(2, 100), 100, false),
        (record(1, 100) + &single(2, 30), record(3, 120), 130, true),
        (record(1, 100), record(2, 20), 120, false),
        (
            record(1, 100) + &single(2, 30),
            record(3, 130) + &record(4, 20),
            150,
            false,
        ),
    ] {
        for restart in [true, false] {
            let root = tempfile::tempdir()?;
            let dir = root.path().join("sessions");
            fs::create_dir(&dir)?;
            let file = dir.join("mixed.jsonl");
            if restart {
                fs::write(&file, &first)?;
                refresh(&mut open(root.path())?)?;
            }
            fs::write(&file, first.clone() + &next)?;
            let mut service = open(root.path())?;
            assert_eq!(refresh(&mut service)?, tokens);
            assert_eq!(
                service
                    .local_usage(NOW)?
                    .failed_sources
                    .contains(&usage_core::model::FailureSource::SessionIndexing),
                failed
            );
        }
    }
    Ok(())
}

#[test]
fn rewritten_twins_recover_when_their_deltas_and_models_agree_again() -> anyhow::Result<()> {
    let contents = |name: &str, count| {
        format!("{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"{name}\"}}}}\n")
            + &record(1, count)
            + &record(2, 150)
    };
    for (count, restart) in [(120, false), (120, true), (100, true)] {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        let a = dir.join("a.jsonl");
        let b = dir.join("b.jsonl");
        for path in [&a, &b] {
            fs::write(path, contents("alpha", 100))?;
        }
        let mut service = open(root.path())?;
        assert_eq!(refresh(&mut service)?, 150);
        fs::write(&a, contents("bravo", count))?;
        service.refresh_files(&[a], NOW + 1.)?;
        assert_eq!(
            service
                .local_usage(NOW + 1.)?
                .failed_sources
                .contains(&usage_core::model::FailureSource::SessionIndexing),
            count != 100
        );
        if restart {
            drop(service);
            service = open(root.path())?;
            refresh(&mut service)?;
            assert_eq!(
                !service.local_usage(NOW)?.failed_sources.is_empty(),
                count != 100
            );
        }
        fs::write(&b, contents("bravo", count))?;
        for reopen in [false, true] {
            if reopen {
                drop(service);
                service = open(root.path())?;
            }
            assert_eq!(refresh(&mut service)?, 150);
            let data = service.local_usage(NOW)?;
            assert!(data.failed_sources.is_empty());
            assert!(
                data.events
                    .iter()
                    .all(|e| e.model.as_deref() == Some("bravo"))
            );
        }
    }
    Ok(())
}

#[test]
fn truncated_copy_recovers_its_own_count_after_full_source_is_rewritten() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let full = dir.join("a.jsonl");
    let context = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"alpha\"}}\n";
    fs::write(
        &full,
        context.to_string() + &record(1, 100) + &record(2, 150),
    )?;
    fs::write(dir.join("b.jsonl"), record(2, 150))?;
    assert_eq!(refresh(&mut open(root.path())?)?, 150);
    fs::write(&full, record(3, 180))?;
    let mut service = open(root.path())?;
    assert_eq!(refresh(&mut service)?, 330);
    let data = service.local_usage(NOW)?;
    assert_eq!(data.events[0].usage.input_tokens, 150);
    assert_eq!(data.events[0].model, None);
    assert!(data.failed_sources.is_empty());
    Ok(())
}
