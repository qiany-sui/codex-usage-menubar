use super::*;
use chrono::Utc;
use std::io::Write;

const SESSION: &[u8] = include_bytes!("../../tests/fixtures/session-repeated-token-count.jsonl");

#[test]
fn compatible_digest_and_fractional_timestamp() {
    let first = SESSION.split(|&byte| byte == b'\n').next().unwrap();
    let Entry::Token(record) = parse(first).unwrap() else {
        panic!("missing token event");
    };
    let known = "timestampMs=1792630800000|schema=last+total|last=100,40,20|total=1000,400,200";
    assert_eq!(record.signature(), Sha256::digest(known).to_vec());

    let serialized = std::str::from_utf8(first).unwrap();
    let extra_precision = serialized.replace("09:00:00+08:00", "09:00:00.123999+08:00");
    let millis = serialized.replace("09:00:00+08:00", "09:00:00.123+08:00");
    let (Some(Entry::Token(left)), Some(Entry::Token(right))) =
        (parse(extra_precision.as_bytes()), parse(millis.as_bytes()))
    else {
        panic!("missing token event");
    };
    assert_eq!(left.signature(), right.signature());
}

#[test]
fn cursor_can_resume_after_restart_and_replayed_archive_is_deduplicated() -> Result<()> {
    let root = tempfile::tempdir()?;
    let session_dir = root.path().join("sessions");
    let archived = root.path().join("archived_sessions");
    fs::create_dir(&session_dir)?;
    fs::create_dir(&archived)?;
    let path = session_dir.join("active.jsonl");
    let lines: Vec<_> = SESSION.split_inclusive(|&byte| byte == b'\n').collect();
    let mut file = File::create(&path)?;
    writeln!(
        file,
        r#"{{"type":"turn_context","payload":{{"model":"gpt-6.2-sol"}}}}"#
    )?;
    file.write_all(lines[0])?;
    file.write_all(&lines[1][..lines[1].len() - 1])?;
    drop(file);

    let database = root.path().join("usage.sqlite");
    let quitting = AtomicBool::new(false);
    {
        let mut store = Store::open(&database)?;
        assert_eq!(
            SessionIndexer::default()
                .index(root.path(), 0.0, &Utc, &mut store, &quitting)?
                .inserted,
            1
        );
    }
    let mut file = OpenOptions::new().append(true).open(&path)?;
    file.write_all(b"\n")?;
    file.write_all(lines[2])?;
    drop(file);
    fs::copy(&path, archived.join("replayed.jsonl"))?;
    let mut store = Store::open(&database)?;
    assert_eq!(
        SessionIndexer::default()
            .index(root.path(), 0.0, &Utc, &mut store, &quitting)?
            .inserted,
        1
    );
    let events = store.events(0.0, 2_000_000_000.0)?;
    assert_eq!(events.len(), 2);
    assert_eq!(
        events.iter().map(|event| event.usage.total()).sum::<i64>(),
        240
    );
    assert!(
        events
            .iter()
            .all(|event| event.model.as_deref() == Some("gpt-6.2-sol"))
    );
    Ok(())
}

#[test]
fn absent_roots_are_different_from_a_scanned_empty_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut db = Store::open(Path::new(":memory:"))?;
    let mut index = SessionIndexer::default();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        index.index(root.path(), 0.0, &Utc, &mut db, &cancel)?.state,
        ScanState::Unavailable
    );
    std::fs::create_dir(root.path().join("sessions"))?;
    assert_eq!(
        index.index(root.path(), 0.0, &Utc, &mut db, &cancel)?.state,
        ScanState::Complete
    );
    Ok(())
}

#[test]
fn growing_or_removed_source_is_retried_without_committing_a_cursor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("log.jsonl");
    let first = SESSION.split_inclusive(|&b| b == b'\n').next().unwrap();
    fs::write(&path, first)?;
    let mut db = Store::open(Path::new(":memory:"))?;
    let mut index = SessionIndexer::default();
    let cancel = AtomicBool::new(false);
    let opened = open_session(&path)?.unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(SESSION)?;
    assert_eq!(
        index
            .scan_opened(&path, opened, &Utc, &mut db, &cancel)?
            .state,
        ScanState::Retry
    );
    let hash = Sha256::digest(swift_path(&path).as_bytes());
    assert!(db.cursor(&hash)?.is_none());
    assert!(db.events(0., 2_000_000_000.)?.is_empty());
    assert_eq!(
        index.index_file(&path, &Utc, &mut db, &cancel)?.state,
        ScanState::Complete
    );
    assert_eq!(db.events(0., 2_000_000_000.)?.len(), 2);
    let missing = root.path().join("gone.jsonl");
    assert_eq!(
        index.index_file(&missing, &Utc, &mut db, &cancel)?.state,
        ScanState::Retry
    );
    Ok(())
}

#[test]
fn large_line_skip_requires_a_complete_boundary() -> Result<()> {
    let cancel = AtomicBool::new(false);
    let mut reader = BufReader::with_capacity(3, &b"abcdefg\ntail"[..]);
    let mut digest = Sha256::new();
    assert_eq!(
        skip_to_boundary(&mut reader, &cancel, &mut digest)?,
        Some(8)
    );
    assert_eq!(digest.clone().finalize(), Sha256::digest(b"abcdefg\n"));
    assert_eq!(skip_to_boundary(&mut reader, &cancel, &mut digest)?, None);
    Ok(())
}

#[test]
#[ignore = "Release 下测量完整前缀校验对大日志追加的成本"]
fn large_log_append_cost() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("large.jsonl");
    let mut file = File::create(&path)?;
    let mut store = Store::open(&root.path().join("usage.sqlite"))?;
    let mut index = SessionIndexer::default();
    let cancel = AtomicBool::new(false);
    let body = "x".repeat(64 * 1024);
    for _ in 0..512 {
        writeln!(
            file,
            r#"{{"type":"response_item","payload":{{"body":"{body}"}}}}"#
        )?;
    }
    let first = std::time::Instant::now();
    index.index_file(&path, &Utc, &mut store, &cancel)?;
    let first = first.elapsed();
    let mut samples = Vec::new();
    for i in 0..12 {
        writeln!(
            file,
            r#"{{"timestamp":"2026-10-22T00:00:{i:02}Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":1,"cached_input_tokens":0,"output_tokens":0}}}}}}}}"#
        )?;
        let start = std::time::Instant::now();
        let scan = index.index_file(&path, &Utc, &mut store, &cancel)?;
        assert_eq!((scan.state, scan.inserted), (ScanState::Complete, 1));
        if i >= 2 {
            samples.push(start.elapsed());
        }
    }
    samples.sort();
    eprintln!(
        "32 MiB, initial {first:?}, append median {:?}",
        (samples[4] + samples[5]) / 2
    );
    Ok(())
}
