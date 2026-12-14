use super::*;
use crate::model::{QuotaSnapshot, StoredUsageEvent, TokenBreakdown, local_day};
use crate::reconcile::{self, SnapshotInput};
use chrono::{FixedOffset, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DAY_START: i64 = 1_788_220_800_000;
const NOW: f64 = (DAY_START + 3_600_000) as f64 / 1000.0;
const MAC_ID: &str = "aaaaaaaa-0000-4000-8000-000000000000";
const WIN_ID: &str = "bbbbbbbb-0000-4000-8000-000000000000";

fn device(id: &str) -> SyncDevice {
    let (name, platform) = if id == MAC_ID {
        ("Mac", SyncPlatform::Macos)
    } else {
        ("Windows", SyncPlatform::Windows)
    };
    SyncDevice {
        id: id.into(),
        name: name.into(),
        platform,
    }
}

fn event(id: u8, offset: i64, total: i64, model: Option<&str>) -> StoredUsageEvent {
    let occurred_at = (DAY_START + offset) as f64 / 1000.0;
    StoredUsageEvent {
        signature: vec![id; 32],
        occurred_at,
        // 旧数据库可能保留另一时区的日期。
        local_day: local_day(occurred_at - 43_200.0, &Utc).unwrap(),
        usage: TokenBreakdown {
            input_tokens: total - 10,
            cached_input_tokens: 10,
            output_tokens: 10,
        },
        model: model.map(str::to_string),
    }
}

fn local(events: Vec<StoredUsageEvent>, quota: Option<QuotaSnapshot>) -> LocalUsageData {
    LocalUsageData {
        now: NOW,
        snapshot: reconcile::snapshot(
            SnapshotInput {
                now: NOW,
                quota: quota.as_ref(),
                events: &events,
                cycles: &[],
                last_updated_at: NOW,
                quota_history: &[],
                failed_sources: &Default::default(),
            },
            &Utc,
        ),
        events: Arc::new(events),
        quota_history: Arc::new(quota.into_iter().collect()),
        session_hints: Arc::default(),
        failed_sources: Default::default(),
        verified_ranges: Vec::new(),
        coverage: Some(Coverage {
            from_ms: DAY_START,
            to_ms: (NOW * 1000.0) as i64,
        }),
        history_start: DAY_START as f64 / 1000.0 - 3.0 * 86_400.0,
    }
}

fn doc(id: &str, events: Vec<StoredUsageEvent>, quotas: Vec<QuotaSnapshot>) -> DayDocument {
    let day = utc_day(DAY_START).unwrap();
    let upload = Upload {
        protocol_version: 1,
        device: device(id),
        day,
        coverage: Coverage {
            from_ms: DAY_START,
            to_ms: DAY_START + 1_000,
        },
        events: events.iter().map(SyncEvent::from).collect(),
        quota_snapshots: quotas,
    };
    DayDocument {
        upload,
        revision: "0".repeat(64),
        updated_at: NOW as i64,
    }
}

#[test]
fn aggregate_deduplicates_self_and_cross_device_events_and_preserves_device_models() {
    let local = local(vec![event(1, 100, 100, None)], None);
    let own = doc(MAC_ID, vec![event(1, 100, 100, Some("origin"))], vec![]);
    let foreign = doc(
        WIN_ID,
        vec![
            event(1, 100, 100, Some("shared")),
            event(2, 600, 50, Some("other")),
        ],
        vec![],
    );
    let presentation = presentation::build(
        &local,
        &device(MAC_ID),
        [&own, &foreign],
        [&own.entry(), &foreign.entry()],
        SyncState::default(),
        &Utc,
    );
    assert!(presentation.combined_available);
    assert_eq!(presentation.snapshot.today.displayed_tokens, 150);
    assert_eq!(presentation.snapshot.today.reading.duplicate_tokens, 100);
    assert_eq!(presentation.devices[0].snapshot.today.displayed_tokens, 100);
    assert_eq!(presentation.devices[1].snapshot.today.displayed_tokens, 150);
    assert_eq!(
        presentation.snapshot.today.model_usage.unwrap()[0]
            .model
            .as_deref(),
        Some("other")
    );
    assert_eq!(
        presentation.devices[0].coverage[0].to_ms,
        (NOW * 1000.0) as i64
    );
    assert_eq!(presentation.devices[1].coverage[0].to_ms, DAY_START + 1_000);
}

#[test]
fn different_counts_disable_aggregate_but_different_models_do_not() {
    let local = local(vec![event(1, 100, 100, Some("mac-model"))], None);
    let mut foreign = doc(
        WIN_ID,
        vec![event(1, 100, 100, Some("windows-model"))],
        vec![],
    );
    let build = |remote: &DayDocument| {
        presentation::build(
            &local,
            &device(MAC_ID),
            [remote],
            [&remote.entry()],
            SyncState::default(),
            &Utc,
        )
    };
    let mixed = build(&foreign);
    assert!(mixed.combined_available);
    assert_eq!(mixed.snapshot.today.model_usage.unwrap()[0].model, None);
    foreign.upload.events[0].input_tokens += 1;
    let conflict = build(&foreign);
    assert!(!conflict.combined_available);
    assert_eq!(conflict.devices[0].snapshot.today.displayed_tokens, 100);
    assert_eq!(conflict.devices[1].snapshot.today.displayed_tokens, 101);
}

#[test]
fn own_cache_only_events_cannot_inflate_today_history_or_shared_cycle() {
    let yesterday_offset = -protocol::DAY_MS + 200;
    let quota = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 10.0,
        window_duration_minutes: 10_080,
        starts_at: DAY_START as f64 / 1000.0 - 2.0 * 86_400.0,
        resets_at: NOW + 86_400.0,
        fetched_at: NOW - 60.0,
    };
    let local = local(
        vec![
            event(1, 100, 100, None),
            event(2, yesterday_offset, 100, None),
        ],
        Some(quota),
    );
    let today = utc_day(DAY_START).unwrap();
    let yesterday = today.pred_opt().unwrap();
    let previous_doc = |id, events| {
        let mut document = doc(id, events, vec![]);
        document.upload.day = yesterday;
        document.upload.coverage.from_ms -= protocol::DAY_MS;
        document.upload.coverage.to_ms -= protocol::DAY_MS;
        document
    };
    let mut own_today = doc(
        MAC_ID,
        vec![event(1, 100, 100, None), event(3, 200, 40, None)],
        vec![],
    );
    let own_yesterday = previous_doc(MAC_ID, vec![event(4, yesterday_offset + 1, 40, None)]);
    let other_today = doc(WIN_ID, vec![event(5, 300, 50, None)], vec![]);
    let other_yesterday = previous_doc(WIN_ID, vec![event(6, yesterday_offset + 2, 50, None)]);
    let build = |own_today: &DayDocument| {
        let documents = [own_today, &own_yesterday, &other_today, &other_yesterday];
        let entries = documents.map(DayDocument::entry);
        presentation::build(
            &local,
            &device(MAC_ID),
            documents,
            &entries,
            SyncState::default(),
            &Utc,
        )
    };
    let view = build(&own_today);
    assert_eq!(view.snapshot.today.displayed_tokens, 150);
    assert_eq!(view.snapshot.recent_days[5].displayed_tokens, 150);
    assert_eq!(
        view.snapshot
            .current_cycle
            .as_ref()
            .unwrap()
            .displayed_tokens,
        300
    );
    assert_eq!(
        view.devices
            .iter()
            .map(|row| row
                .snapshot
                .current_cycle
                .as_ref()
                .unwrap()
                .displayed_tokens)
            .collect::<Vec<_>>(),
        [200, 100]
    );
    assert_eq!(view.snapshot.today.reading.duplicate_tokens, 0);
    own_today.upload.events[0].input_tokens += 1;
    assert!(!build(&own_today).combined_available);
}

#[test]
fn calendar_and_raw_shared_cycle_ranges_are_identical_for_devices() {
    let local_quota = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 10.0,
        window_duration_minutes: 60,
        starts_at: DAY_START as f64 / 1000.0 - 200.0,
        resets_at: NOW - 200.0,
        fetched_at: NOW - 600.0,
    };
    let remote_quota = QuotaSnapshot {
        starts_at: NOW - 150.0,
        resets_at: NOW + 3450.0,
        fetched_at: NOW - 100.0,
        used_percent: 0.0,
        ..local_quota.clone()
    };
    let local = local(
        vec![event(1, 3_500_000, 100, None)],
        Some(local_quota.clone()),
    );
    let foreign = doc(
        WIN_ID,
        vec![event(2, 3_550_000, 50, None)],
        vec![remote_quota],
    );
    let build = |zone: &FixedOffset| {
        presentation::build(
            &local,
            &device(MAC_ID),
            [&foreign],
            [&foreign.entry()],
            SyncState::default(),
            zone,
        )
    };
    let view = build(&FixedOffset::west_opt(3_540).unwrap());
    assert_eq!(view.snapshot.today.displayed_tokens, 50);
    assert_eq!(view.snapshot.recent_days[5].displayed_tokens, 100);
    assert_eq!(view.snapshot.quota, Some(local_quota));
    let cycle = view.snapshot.current_cycle.unwrap();
    assert_eq!(cycle.displayed_tokens, 150);
    assert_eq!(cycle.starts_at, NOW - 150.0);
    for (row, total) in view.devices.iter().zip([100, 50]) {
        let device_cycle = row.snapshot.current_cycle.as_ref().unwrap();
        assert_eq!(
            (device_cycle.starts_at, device_cycle.ends_at),
            (cycle.starts_at, cycle.ends_at)
        );
        assert_eq!(device_cycle.displayed_tokens, total);
    }
}

#[test]
fn validates_urls_before_opening_a_cache() {
    for url in [
        "http://example.test/api/codex-usage",
        "https://user@example.test",
        "https://example.test?token=x",
        "https://example.test#other",
        "file:///test",
        "http://127.0.0.2/api/codex-usage",
        "http://localhost.example.test/api/codex-usage",
    ] {
        assert!(SyncConfig::new(url, device(MAC_ID)).is_err(), "{url}");
    }
    let config = SyncConfig::new(
        " https://EXAMPLE.test:443/api/codex-usage/ ",
        device(MAC_ID),
    )
    .unwrap();
    assert_eq!(config.server_url, "https://example.test/api/codex-usage");
    assert!(SyncConfig::new("http://[::1]:8070/api/codex-usage", device(MAC_ID)).is_ok());
}

#[test]
fn rejects_wrong_digest_invalid_model_and_noncanonical_day() {
    let mut document = doc(WIN_ID, vec![event(1, 100, 100, None)], vec![]);
    let wrong_digest = serde_json::to_vec(&document).unwrap();
    assert!(
        DayDocument::decode(&wrong_digest).is_err(),
        "wrong content digest"
    );
    document.revision = document.upload.fingerprint().unwrap();
    let valid = serde_json::to_vec(&document).unwrap();
    assert!(DayDocument::decode(&valid).is_ok());
    let mut invalid: Value = serde_json::from_slice(&valid).unwrap();
    invalid["events"][0]["cachedInputTokens"] = json!(101);
    assert!(DayDocument::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    invalid["events"][0]["cachedInputTokens"] = json!(10);
    invalid["events"][0]
        .as_object_mut()
        .unwrap()
        .remove("model");
    assert!(DayDocument::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    assert!(
        serde_json::from_value::<protocol::Entry>(json!({
            "device": device(MAC_ID), "day": "2026-9-1", "revision": "0".repeat(64),
            "updatedAt": NOW as i64, "eventCount": 0, "quotaCount": 0,
            "coverage": { "fromMs": DAY_START, "toMs": DAY_START + 1 },
        }))
        .is_err()
    );
}

#[test]
fn verifies_fastify_revision_after_json_reformatting_and_js_number_edge_cases() {
    // Digest generated by the v1 Fastify module's parseUpload/contentRevision.
    let formatted = br#"{
      "day": "2026-09-01",
      "quotaSnapshots": [
        {"usedPercent":-0.0,"fetchedAt":1788220800.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60},
        {"usedPercent":5e-324,"fetchedAt":1788220801.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60},
        {"usedPercent":1e-6,"fetchedAt":1788220802.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60},
        {"usedPercent":0.0000001,"fetchedAt":1788220803.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60},
        {"usedPercent":1e21,"fetchedAt":1788220804.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60},
        {"usedPercent":1.0000000000000001e18,"fetchedAt":1788220805.001,"limitId":"codex","resetsAt":1788222599.999,"startsAt":1788218999.999,"windowDurationMinutes":60}
      ],
      "coverage":{"toMs":1788220806000,"fromMs":1788220800000},
      "device":{"platform":"windows","name":"Win\/\u6d4b\u8bd5","id":"bbbbbbbb-0000-4000-8000-000000000000"},
      "events":[{
        "model":"\ud83d\udc3b\/x\n\u2028\u0000",
        "outputTokens":20,"cachedInputTokens":10,"inputTokens":80,
        "occurredAtMs":1788220800001,
        "id":"0101010101010101010101010101010101010101010101010101010101010101"
      }],
      "revision":"e4f66ff43e4ef0063123f22abeef550975b44525b465e1c69f0f52907e25b4bf",
      "updatedAt":1788220807,
      "protocolVersion":1
    }"#;
    assert!(DayDocument::decode(formatted).is_ok());
    let mut changed: Value = serde_json::from_slice(formatted).unwrap();
    changed["events"][0]["outputTokens"] = json!(21);
    assert!(DayDocument::decode(&serde_json::to_vec(&changed).unwrap()).is_err());
}

const TOKEN: &str = "purely-synthetic-credential";
const ROOT: &str = "/api/codex-usage";

#[derive(Default)]
struct ServerState {
    days: BTreeMap<(String, chrono::NaiveDate), DayDocument>,
    requests: Vec<(String, String, usize)>,
    denied_upload: Option<chrono::NaiveDate>,
    malformed_download: Option<chrono::NaiveDate>,
    redirect: bool,
    delay_day: Option<chrono::NaiveDate>,
    manifest_reply: Option<(i32, Vec<u8>)>,
    slow_manifest_body: bool,
}

struct Fixture {
    url: String,
    address: std::net::SocketAddr,
    state: Arc<Mutex<ServerState>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let state = Arc::new(Mutex::new(ServerState::default()));
        let server = state.clone();
        let thread = std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                match serve_fixture(&mut connection, &server) {
                    Ok(false) => break,
                    Ok(true) => (),
                    Err(error)
                        if error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                            matches!(
                                e.kind(),
                                std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::ConnectionReset
                            )
                        }) => {}
                    Err(error) => panic!("fixture failed: {error}"),
                }
            }
        });
        Ok(Self {
            url: format!("http://{address}{ROOT}"),
            address,
            state,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            drop(TcpStream::connect(self.address).unwrap());
            thread.join().unwrap();
        }
    }

    fn open(&self, root: &std::path::Path, device: SyncDevice) -> anyhow::Result<SyncEngine> {
        SyncEngine::open(root, SyncConfig::new(&self.url, device)?, TOKEN.to_string())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_fixture(connection: &mut TcpStream, state: &Mutex<ServerState>) -> anyhow::Result<bool> {
    connection.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut request = BufReader::new(connection.try_clone()?);
    let mut line = String::new();
    if request.read_line(&mut line)? == 0 {
        return Ok(false);
    }
    let mut fields = line.split_whitespace();
    let method = fields.next().unwrap().to_string();
    let path = fields.next().unwrap().to_string();
    let mut contents = 0;
    let mut authorized = false;
    loop {
        line.clear();
        request.read_line(&mut line)?;
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                contents = value.trim().parse()?;
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorized = value.trim() == format!("Bearer {TOKEN}");
            }
        }
    }
    let mut body = vec![0; contents];
    request.read_exact(&mut body)?;
    let mut state = state.lock().unwrap();
    let (code, extra, body) = if !authorized {
        (401, "", json!({"private": "fixture raw error"}))
    } else if state.redirect {
        state.requests.push((method, path, 0));
        (
            307,
            "Location: /trap\r\n",
            json!({"private": "fixture raw error"}),
        )
    } else if path.starts_with(&format!("{ROOT}/v1/manifest?from=")) {
        state.requests.push((method, path.clone(), 0));
        if let Some((code, body)) = &state.manifest_reply {
            return respond(connection, *code, "", body, state.slow_manifest_body);
        }
        let from = path
            .split("from=")
            .last()
            .unwrap()
            .parse::<chrono::NaiveDate>()?;
        let entries: Vec<_> = state
            .days
            .values()
            .filter(|day| day.upload.day >= from)
            .map(DayDocument::entry)
            .collect();
        (200, "", json!({"protocolVersion": 1, "entries": entries}))
    } else {
        let parts: Vec<_> = path
            .strip_prefix(&format!("{ROOT}/v1/devices/"))
            .unwrap()
            .split('/')
            .collect();
        let key = (parts[0].to_string(), parts[2].parse()?);
        if method == "PUT" && state.delay_day == Some(key.1) {
            std::thread::sleep(Duration::from_millis(4400));
        }
        if method == "PUT" {
            let mut upload: Upload = serde_json::from_slice(&body)?;
            state
                .requests
                .push((method, path.clone(), upload.events.len()));
            if state.denied_upload == Some(key.1) {
                (413, "", json!({"private": "fixture raw error"}))
            } else if state.days.get(&key).is_some_and(|old| {
                upload.coverage.from_ms > old.upload.coverage.to_ms
                    || upload.coverage.to_ms < old.upload.coverage.from_ms
                    || upload.quota_snapshots.iter().any(|q| {
                        old.upload.quota_snapshots.iter().any(|prior| {
                            prior.limit_id == q.limit_id
                                && prior.fetched_at == q.fetched_at
                                && prior != q
                        })
                    })
            }) {
                (409, "", json!({}))
            } else {
                if let Some(previous) = state.days.remove(&key) {
                    upload
                        .quota_snapshots
                        .extend(previous.upload.quota_snapshots);
                    upload
                        .quota_snapshots
                        .sort_unstable_by(protocol::quota_order);
                    upload.quota_snapshots.dedup();
                    upload.events.extend(previous.upload.events);
                    upload.events.sort_unstable_by(|a, b| a.id.cmp(&b.id));
                    upload.events.dedup_by(|a, b| a.id == b.id);
                    upload.coverage.from_ms = upload
                        .coverage
                        .from_ms
                        .min(previous.upload.coverage.from_ms);
                    upload.coverage.to_ms =
                        upload.coverage.to_ms.max(previous.upload.coverage.to_ms);
                }
                let revision = upload.fingerprint()?;
                let document = DayDocument {
                    upload,
                    revision,
                    updated_at: NOW as i64,
                };
                let entry = document.entry();
                state.days.insert(key, document);
                (200, "", json!({"protocolVersion": 1, "entry": entry}))
            }
        } else {
            state.requests.push((method, path.clone(), 0));
            if state.malformed_download == Some(key.1) {
                (200, "", json!({"private": "fixture raw error"}))
            } else {
                // 写出结构体的原始字段顺序，与服务端的 JSON.stringify 一致。
                return respond(
                    connection,
                    200,
                    "",
                    &serde_json::to_vec(&state.days[&key])?,
                    state.delay_day == Some(key.1),
                );
            }
        }
    };
    respond(connection, code, extra, &serde_json::to_vec(&body)?, false)
}

fn respond(
    connection: &mut TcpStream,
    code: i32,
    extra: &str,
    body: &[u8],
    slow_body: bool,
) -> anyhow::Result<bool> {
    write!(
        connection,
        "HTTP/1.1 {code} Fixture\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )?;
    let (first, rest) = body.split_at(if slow_body { body.len() / 2 } else { 0 });
    if slow_body {
        connection.write_all(first)?;
        std::thread::sleep(Duration::from_millis(4400));
    }
    connection.write_all(rest)?;
    Ok(true)
}

#[test]
fn cache_keeps_coverage_only_updates_and_last_good_documents_on_failures() -> anyhow::Result<()> {
    let mut server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let day = utc_day(DAY_START).unwrap();
    let mut remote = doc(WIN_ID, vec![event(2, 600, 50, None)], vec![]);
    remote.revision = remote.upload.fingerprint()?;
    server
        .state
        .lock()
        .unwrap()
        .days
        .insert((WIN_ID.into(), day), remote);
    let mut local = local(vec![event(1, 100, 100, None)], None);
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync(&local, NOW);
    assert_eq!(engine.state().error, None);
    let get_count = |state: &ServerState| {
        state
            .requests
            .iter()
            .filter(|(method, path, _)| method == "GET" && path.contains("/devices/"))
            .count()
    };
    assert_eq!(get_count(&server.state.lock().unwrap()), 2);
    {
        let mut state = server.state.lock().unwrap();
        let document = state.days.get_mut(&(WIN_ID.into(), day)).unwrap();
        document.updated_at += 1;
        document.upload.coverage.to_ms += 1000;
    }
    local.coverage.as_mut().unwrap().to_ms += 1000;
    engine.sync(&local, NOW + 1.0);
    assert_eq!(engine.state().error, None);
    assert_eq!(get_count(&server.state.lock().unwrap()), 2);
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(method, path, count)| {
                method == "PUT" && path.contains(MAC_ID) && *count == 0
            })
    );
    let view = engine.presentation(&local);
    assert_eq!(view.devices[1].coverage[0].to_ms, DAY_START + 2000);
    assert_eq!(view.devices[1].updated_at, Some(NOW + 1.0));
    let local_date = local_day(NOW, &chrono::Local).unwrap();
    let current_total = |view: &UsagePresentation| {
        view.snapshot
            .recent_days
            .iter()
            .filter(|date| date.day <= local_date)
            .map(|date| date.displayed_tokens)
            .sum::<i64>()
    };
    assert_eq!(current_total(&view), 150);
    drop(engine);
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    assert_eq!(
        engine.presentation(&local).devices[1].coverage[0].to_ms,
        DAY_START + 2000
    );

    {
        let mut state = server.state.lock().unwrap();
        state.malformed_download = Some(day);
        let document = state.days.get_mut(&(WIN_ID.into(), day)).unwrap();
        document
            .upload
            .events
            .push(SyncEvent::from(&event(3, 900, 33, None)));
        document.revision = document.upload.fingerprint()?;
        document.upload.coverage.to_ms += 1000;
    }
    engine.sync(&local, NOW + 2.0);
    assert_eq!(
        engine.state().error.as_deref(),
        Some("invalid sync server response")
    );
    assert_eq!(engine.state().pending_days, 1);
    assert_eq!(current_total(&engine.presentation(&local)), 150);
    assert!(engine.presentation(&local).devices[1].coverage.is_empty());
    drop(engine);
    server.stop();
    let mut restarted = server.open(root.path(), device(MAC_ID))?;
    restarted.sync(&local, NOW + 3.0);
    assert!(restarted.state().error.is_some());
    assert!(restarted.presentation(&local).combined_available);
    assert_eq!(current_total(&restarted.presentation(&local)), 150);
    assert!(
        restarted.presentation(&local).devices[1]
            .coverage
            .is_empty()
    );
    let mut isolated = SyncEngine::open(
        root.path(),
        SyncConfig::new(&format!("{}/other", server.url), device(MAC_ID))?,
        TOKEN.into(),
    )?;
    assert_eq!(isolated.presentation(&local).devices.len(), 1);
    for entry in std::fs::read_dir(root.path())? {
        let bytes = std::fs::read(entry?.path())?;
        assert!(
            !bytes
                .windows(TOKEN.len())
                .any(|bytes| bytes == TOKEN.as_bytes())
        );
    }
    Ok(())
}

#[test]
fn bounded_backfill_keeps_going_when_today_changes_and_another_day_fails() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let mut local = local(vec![event(1, 100, 100, None)], None);
    local.coverage.as_mut().unwrap().from_ms = DAY_START - 10 * protocol::DAY_MS;
    local.history_start = local.coverage.unwrap().from_ms as f64 / 1000.0;
    let today = utc_day(DAY_START).unwrap();
    let blocked_day = today.pred_opt().unwrap();
    server.state.lock().unwrap().denied_upload = Some(blocked_day);
    for pass in 0..4 {
        Arc::make_mut(&mut local.events).push(event(10 + pass, 1000 + i64::from(pass), 21, None));
        let mut engine = server.open(root.path(), device(MAC_ID))?;
        engine.sync(&local, NOW);
    }
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(state.days.len(), 10);
        assert!(!state.days.contains_key(&(MAC_ID.into(), blocked_day)));
        assert_eq!(state.days[&(MAC_ID.into(), today)].upload.events.len(), 5);
        let oldest = utc_day(local.coverage.unwrap().from_ms).unwrap();
        assert!(
            state.days[&(MAC_ID.into(), oldest)]
                .upload
                .events
                .is_empty()
        );
        state.days.remove(&(MAC_ID.into(), oldest));
        state.denied_upload = None;
    }
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync(&local, NOW + 1.0);
    assert_eq!(engine.state().error, None);
    assert_eq!(engine.state().pending_days, 0);
    assert_eq!(server.state.lock().unwrap().days.len(), 11);
    Ok(())
}

#[test]
fn constantly_changing_today_downloads_leave_a_slot_for_history_after_restart() -> anyhow::Result<()>
{
    let server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let today = utc_day(DAY_START).unwrap();
    let yesterday = today.pred_opt().unwrap();
    let mut local = local(vec![], None);
    local.coverage = None;
    {
        let mut state = server.state.lock().unwrap();
        for id in 0..6 {
            let device_id = format!("{id:08x}-0000-4000-8000-000000000000");
            let mut document = doc(&device_id, vec![event(1, 100, 50, None)], vec![]);
            document.revision = document.upload.fingerprint()?;
            state.days.insert((device_id, today), document);
        }
        let mut previous = doc(
            WIN_ID,
            vec![event(7, -protocol::DAY_MS + 100, 50, None)],
            vec![],
        );
        previous.upload.day = yesterday;
        previous.upload.coverage.from_ms -= protocol::DAY_MS;
        previous.upload.coverage.to_ms -= protocol::DAY_MS;
        previous.revision = previous.upload.fingerprint()?;
        state.days.insert((WIN_ID.into(), yesterday), previous);
    }
    let mut initial = server.open(root.path(), device(MAC_ID))?;
    initial.sync(&local, NOW);
    assert_eq!(initial.state().error, None);
    assert_eq!(initial.state().pending_days, 1);
    drop(initial);
    {
        let mut state = server.state.lock().unwrap();
        state.requests.clear();
        for document in state
            .days
            .values_mut()
            .filter(|row| row.upload.day == today)
        {
            document
                .upload
                .events
                .push(SyncEvent::from(&event(2, 200, 25, None)));
            document.revision = document.upload.fingerprint()?;
        }
    }
    let mut reopened = server.open(root.path(), device(MAC_ID))?;
    reopened.sync(&local, NOW);
    assert_eq!(reopened.state().error, None);
    let state = server.state.lock().unwrap();
    assert!(state.requests.iter().any(|(method, path, _)| {
        method == "GET" && path.ends_with(&format!("/{WIN_ID}/days/{yesterday}"))
    }));
    Ok(())
}

#[test]
fn offline_restart_preserves_unattempted_upload_count() -> anyhow::Result<()> {
    let mut server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let mut local = local(vec![event(1, 100, 100, None)], None);
    local.coverage.as_mut().unwrap().from_ms = DAY_START - 10 * protocol::DAY_MS;
    local.history_start = local.coverage.unwrap().from_ms as f64 / 1000.0;
    let mut initial = server.open(root.path(), device(MAC_ID))?;
    initial.sync(&local, NOW);
    assert_eq!(server.state.lock().unwrap().days.len(), 4);
    assert_eq!(initial.state().pending_days, 7);
    assert_eq!(initial.state().last_success_at, Some(NOW));
    drop(initial);
    server.stop();
    let mut reopened = server.open(root.path(), device(MAC_ID))?;
    assert_eq!(reopened.state().pending_days, 7);
    reopened.sync(&local, NOW + 1.0);
    assert!(reopened.state().error.is_some());
    assert_eq!(reopened.state().pending_days, 7);
    Ok(())
}

#[test]
fn opening_database_defers_retained_document_decoding() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("cache.sqlite");
    let mut cache = cache::Cache::open(&path)?;
    let today = utc_day(DAY_START).unwrap();
    let old = utc_day(DAY_START - 70 * protocol::DAY_MS).unwrap();
    let mut older = doc(
        WIN_ID,
        vec![event(2, -70 * protocol::DAY_MS + 100, 50, None)],
        vec![],
    );
    older.upload.day = old;
    older.upload.coverage.from_ms -= 70 * protocol::DAY_MS;
    older.upload.coverage.to_ms -= 70 * protocol::DAY_MS;
    older.revision = older.upload.fingerprint()?;
    let mut newer = doc(WIN_ID, vec![event(1, 100, 50, None)], vec![]);
    newer.revision = newer.upload.fingerprint()?;
    for document in [older, newer] {
        let entry = document.entry();
        let raw = serde_json::to_vec(&document)?;
        cache.save_entries(old, [entry.clone()])?;
        cache.save_document(document, &entry, &raw)?;
    }
    drop(cache);
    let mut reopened = cache::Cache::open(&path)?;
    assert!(
        reopened.days.is_empty(),
        "opening should not decode cached documents"
    );
    reopened.load_window(today)?;
    assert_eq!(reopened.days.len(), 1);
    assert_eq!(
        reopened.days[&(WIN_ID.into(), today)]
            .document
            .as_ref()
            .unwrap()
            .upload
            .events[0]
            .id,
        "01".repeat(32),
    );
    assert!(!reopened.days.contains_key(&(WIN_ID.into(), old)));
    reopened.load_window(today.succ_opt().unwrap())?;
    assert!(reopened.days.is_empty());
    reopened.load_window(old)?;
    assert!(reopened.days[&(WIN_ID.into(), old)].document.is_some());
    Ok(())
}

#[test]
fn redirect_and_error_bodies_do_not_forward_or_disclose_the_credential() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    server.state.lock().unwrap().redirect = true;
    let root = tempfile::tempdir()?;
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync(&local(vec![], None), NOW);
    assert_eq!(
        engine.state().error.as_deref(),
        Some("sync server redirected the request")
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.len(), 1);
    assert!(
        state.requests[0]
            .1
            .starts_with(&format!("{ROOT}/v1/manifest?"))
    );
    Ok(())
}

#[test]
fn connection_probe_performs_one_authenticated_get_for_the_current_utc_day() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    let config = SyncConfig::new(&server.url, device(MAC_ID))?;
    let before = Utc::now().date_naive();
    assert_eq!(probe_sync_connection(&config, TOKEN), Ok(()));
    let after = Utc::now().date_naive();

    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.len(), 1);
    let (method, path, _) = &state.requests[0];
    assert_eq!(method, "GET");
    assert!(
        [before, after]
            .map(|day| format!("{ROOT}/v1/manifest?from={day}"))
            .contains(path)
    );
    assert!(state.days.is_empty());
    Ok(())
}

#[test]
fn connection_probe_classifies_failures_without_exposing_request_details() -> anyhow::Result<()> {
    let mut server = Fixture::start()?;
    let config = SyncConfig::new(&server.url, device(MAC_ID))?;
    for (token, word) in [("bad\nheader", "令牌"), ("incorrect", "认证失败")] {
        let error = probe_sync_connection(&config, token).unwrap_err();
        assert!(error.contains(word), "{error}");
        assert!(!error.contains(token));
    }

    for (code, body, word) in [
        (404, b"fixture raw error".as_slice(), "路径"),
        (200, b"<html>fixture raw error</html>", "协议"),
        (200, br#"{"protocolVersion":99,"entries":[]}"#, "协议"),
    ] {
        server.state.lock().unwrap().manifest_reply = Some((code, body.to_vec()));
        let error = probe_sync_connection(&config, TOKEN).unwrap_err();
        assert!(error.contains(word), "{error}");
        assert!(
            !error.contains(TOKEN)
                && !error.contains(&server.url)
                && !error.contains("fixture raw error")
        );
    }

    server.stop();
    assert!(
        probe_sync_connection(&config, TOKEN)
            .unwrap_err()
            .contains("无法连接")
    );
    Ok(())
}

#[test]
fn connection_probe_applies_size_and_time_limits_to_the_manifest() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    let config = SyncConfig::new(&server.url, device(MAC_ID))?;
    server.state.lock().unwrap().manifest_reply = Some((200, vec![b'x'; 1024 * 1024 + 1]));
    assert!(
        probe_sync_connection(&config, TOKEN)
            .unwrap_err()
            .contains("大小")
    );
    {
        let mut state = server.state.lock().unwrap();
        state.manifest_reply = Some((200, br#"{"protocolVersion":1,"entries":[]}"#.to_vec()));
        state.slow_manifest_body = true;
    }
    assert!(
        probe_sync_connection(&config, TOKEN)
            .unwrap_err()
            .contains("超时")
    );
    Ok(())
}

#[test]
fn connection_probe_does_not_follow_redirects() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    server.state.lock().unwrap().redirect = true;
    let config = SyncConfig::new(&server.url, device(MAC_ID))?;
    assert!(
        probe_sync_connection(&config, TOKEN)
            .unwrap_err()
            .contains("重定向")
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.requests.len(), 1);
    assert!(
        state.requests[0]
            .1
            .starts_with(&format!("{ROOT}/v1/manifest?"))
    );
    Ok(())
}

#[test]
fn first_manifest_even_if_empty_controls_offline_combined_availability() -> anyhow::Result<()> {
    let mut server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let mut data = local(vec![event(1, 100, 100, Some("local-model"))], None);
    let mut denied = SyncEngine::open(
        root.path(),
        SyncConfig::new(&server.url, device(MAC_ID))?,
        "wrong".into(),
    )?;
    denied.sync(&data, NOW);
    assert_eq!(
        denied.state().error.as_deref(),
        Some("sync authentication failed")
    );
    let dto = serde_json::to_value(denied.presentation(&data))?;
    assert_eq!(dto["combinedAvailable"], false);
    assert_eq!(dto["sync"]["awaitingFirstManifest"], true);
    assert_eq!(
        dto["devices"][0]["snapshot"]["today"]["modelUsage"][0]["model"],
        "local-model"
    );
    assert_eq!(denied.state().pending_days, 1);
    data.coverage.as_mut().unwrap().to_ms += protocol::DAY_MS;
    data.now += 86_400.0;
    denied.sync(&data, NOW + 86_400.0);
    assert_eq!(denied.state().pending_days, 2);
    let scanned = data.coverage.take();
    denied.sync(&data, NOW + 86_401.0);
    assert_eq!(
        denied.state().pending_days,
        2,
        "a failed local scan and manifest retain estimates"
    );
    data.coverage = scanned;
    drop(denied);

    let mut engine = server.open(root.path(), device(MAC_ID))?;
    assert!(!engine.presentation(&data).combined_available);
    server.state.lock().unwrap().denied_upload = utc_day(DAY_START);
    data.coverage.as_mut().unwrap().to_ms -= protocol::DAY_MS;
    data.now = NOW;
    engine.sync(&data, NOW);
    assert!(engine.state().error.is_some());
    assert_eq!(engine.state().last_success_at, None);
    assert!(
        engine.presentation(&data).combined_available,
        "empty manifest committed before day failure"
    );
    drop(engine);
    server.stop();
    let mut restarted = server.open(root.path(), device(MAC_ID))?;
    restarted.sync(&data, NOW);
    assert!(restarted.state().error.is_some());
    assert!(restarted.presentation(&data).combined_available);
    Ok(())
}

#[test]
fn slow_day_transfers_finish_and_history_progresses_in_the_same_pass() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let mut events = Vec::new();
    for n in 0_u64..6079 {
        let mut item = event(0, n as i64, 25, Some("fixture-model"));
        item.signature[..8].copy_from_slice(&n.to_le_bytes());
        events.push(item);
    }
    let mut data = local(events, None);
    data.coverage.as_mut().unwrap().from_ms -= protocol::DAY_MS;
    let today = utc_day(DAY_START).unwrap();
    let yesterday = today.pred_opt().unwrap();
    server.state.lock().unwrap().delay_day = Some(today);
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync(&data, NOW);
    assert_eq!(engine.state().error, None);
    assert_eq!(engine.state().pending_days, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.days[&(MAC_ID.into(), today)].upload.events.len(),
        6079
    );
    assert!(state.days.contains_key(&(MAC_ID.into(), yesterday)));
    drop(state);

    // 今天的下一版本失败时，旧日上传和其他设备的下载仍可在本轮取得进度。
    let mut remote = doc(WIN_ID, vec![event(2, 600, 50, None)], vec![]);
    remote.revision = remote.upload.fingerprint()?;
    {
        let mut state = server.state.lock().unwrap();
        state.delay_day = None;
        state.denied_upload = Some(today);
        state.days.insert((WIN_ID.into(), today), remote);
    }
    data.coverage.as_mut().unwrap().from_ms -= protocol::DAY_MS;
    Arc::make_mut(&mut data.events).push(event(255, 9000, 25, None));
    engine.sync(&data, NOW);
    assert_eq!(
        engine.state().error.as_deref(),
        Some("sync day exceeds server limit")
    );
    assert_eq!(engine.state().pending_days, 1);
    let view = engine.presentation(&data);
    assert!(view.combined_available);
    assert_eq!(view.devices[1].snapshot.today.displayed_tokens, 50);
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .days
            .contains_key(&(MAC_ID.into(), yesterday.pred_opt().unwrap()))
    );
    Ok(())
}

#[test]
fn shared_cycles_isolate_out_of_range_observations_and_keep_device_tokens() {
    let weekly = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 12.0,
        window_duration_minutes: 10_080,
        starts_at: NOW - 2.0 * 86_400.0,
        resets_at: NOW + 5.0 * 86_400.0,
        fetched_at: NOW - 60.0,
    };
    let local = local(vec![event(1, 100, 100, None)], Some(weekly.clone()));
    let long = QuotaSnapshot {
        starts_at: NOW - 90.0 * 86_400.0,
        fetched_at: NOW - 120.0,
        ..weekly.clone()
    };
    let outside_calendar = QuotaSnapshot {
        resets_at: 1e15,
        fetched_at: NOW - 30.0,
        ..weekly.clone()
    };
    let remote = doc(
        WIN_ID,
        vec![event(2, 600, 50, None)],
        vec![long, outside_calendar],
    );
    let view = presentation::build(
        &local,
        &device(MAC_ID),
        [&remote],
        [&remote.entry()],
        SyncState::default(),
        &Utc,
    );
    assert_eq!(view.snapshot.quota, Some(weekly.clone()));
    assert_eq!(view.snapshot.today.displayed_tokens, 150);
    let current = view.snapshot.current_cycle.as_ref().unwrap();
    assert_eq!(current.ends_at, weekly.resets_at);
    for snapshot in
        std::iter::once(&view.snapshot).chain(view.devices.iter().map(|device| &device.snapshot))
    {
        for cycle in snapshot
            .cycle_history
            .iter()
            .chain(snapshot.current_cycle.iter())
        {
            assert!(cycle.daily_usage.as_ref().unwrap().len() <= 8);
        }
    }
}

#[test]
fn interrupt_after_first_upload_keeps_pending_work_for_resume() -> anyhow::Result<()> {
    let server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let mut data = local(vec![event(1, 100, 100, None)], None);
    data.coverage.as_mut().unwrap().from_ms -= protocol::DAY_MS;
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync_interruptible(&data, NOW, || {
        server.state.lock().unwrap().requests.len() >= 2
    });
    assert_eq!(server.state.lock().unwrap().requests.len(), 2);
    assert_eq!(engine.state().pending_days, 2);
    assert_eq!(engine.state().last_success_at, None);
    drop(engine);
    let mut reopened = server.open(root.path(), device(MAC_ID))?;
    reopened.sync(&data, NOW);
    assert_eq!(reopened.state().pending_days, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state
            .requests
            .iter()
            .filter(|(method, _, _)| method == "PUT")
            .count(),
        2
    );
    Ok(())
}

#[test]
fn successful_manifest_excludes_removed_days_from_totals_even_after_restart() -> anyhow::Result<()>
{
    let server = Fixture::start()?;
    let root = tempfile::tempdir()?;
    let day = utc_day(DAY_START).unwrap();
    let mut remote = doc(WIN_ID, vec![event(2, 600, 50, None)], vec![]);
    remote.revision = remote.upload.fingerprint()?;
    server
        .state
        .lock()
        .unwrap()
        .days
        .insert((WIN_ID.into(), day), remote);
    let local = local(vec![event(1, 100, 100, None)], None);
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    engine.sync(&local, NOW);
    assert_eq!(engine.presentation(&local).devices.len(), 2);
    server
        .state
        .lock()
        .unwrap()
        .days
        .remove(&(WIN_ID.into(), day));
    engine.sync(&local, NOW + 1.0);
    assert_eq!(engine.state().error, None);
    assert_eq!(engine.presentation(&local).devices.len(), 1);
    drop(engine);
    let mut engine = server.open(root.path(), device(MAC_ID))?;
    assert_eq!(engine.presentation(&local).devices.len(), 1);
    Ok(())
}

#[test]
fn local_coverage_uses_the_scan_time_without_extending_remote_or_failed_scans() {
    use crate::model::{FailureSource, Recording};
    let mut source = local(vec![], None);
    let mut other = doc(WIN_ID, vec![], vec![]);
    other.upload.coverage.to_ms = source.coverage.unwrap().to_ms;
    source.now += 0.375; // CLI 和发布晚于目录扫描
    let view = |data: &LocalUsageData| {
        presentation::build(
            data,
            &device(MAC_ID),
            [&other],
            [&other.entry()],
            SyncState::default(),
            &Utc,
        )
    };
    let result = view(&source);
    assert_eq!(
        result.devices[0].snapshot.today.reading.coverage,
        Recording::Complete
    );
    assert!(result.devices[0].snapshot.today.reading.visible);
    assert_eq!(
        result.devices[1].snapshot.today.reading.coverage,
        Recording::Partial
    );
    assert!(!result.snapshot.today.reading.visible);
    assert_eq!(result.devices[0].coverage[0].to_ms, (NOW * 1000.) as i64);
    source.failed_sources.insert(FailureSource::SessionIndexing);
    assert!(!view(&source).devices[0].snapshot.today.reading.visible);
    source.failed_sources.clear();
    source.now += 301.;
    assert!(!view(&source).devices[0].snapshot.today.reading.visible);
}

#[test]
fn zero_requires_complete_coverage_and_device_ipc_omits_account_quota() -> anyhow::Result<()> {
    use crate::model::Recording;
    let local = local(vec![], None);
    let mut remote = doc(WIN_ID, vec![], vec![]);
    let build = |remote: &DayDocument| {
        presentation::build(
            &local,
            &device(MAC_ID),
            [remote],
            [&remote.entry()],
            SyncState::default(),
            &Utc,
        )
    };
    let partial = build(&remote);
    assert_eq!(
        partial.devices[1].snapshot.today.reading.coverage,
        Recording::Partial
    );
    assert!(!partial.snapshot.today.reading.visible);
    assert!(!partial.snapshot.recent_days[5].reading.visible);
    remote.upload.coverage.to_ms = (NOW * 1000.) as i64;
    let complete = build(&remote);
    assert!(complete.snapshot.today.reading.visible);
    let json = serde_json::to_value(&complete)?;
    assert_eq!(json["snapshot"]["today"]["reading"]["coverage"], "complete");
    let device = &json["devices"][1]["snapshot"];
    assert!(device.get("quota").is_none());
    assert!(device["today"].get("quotaSegments").is_none());
    assert_eq!(device["today"]["reading"]["visible"], true);
    Ok(())
}

#[test]
fn only_changed_utc_days_are_rehashed_and_coverage_only_keeps_quota() -> anyhow::Result<()> {
    let quota = QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 25.,
        window_duration_minutes: 10_080,
        starts_at: NOW - 30.,
        resets_at: NOW + 604770.,
        fetched_at: NOW - 10.,
    };
    let mut data = local(
        vec![event(2, -1234, 123, None), event(1, 123, 456, None)],
        Some(quota.clone()),
    );
    data.coverage.as_mut().unwrap().from_ms -= protocol::DAY_MS;
    let device = device(MAC_ID);
    let mut uploads = outbox::Outbox::default();
    uploads.prepare(&data, &device)?;
    assert_eq!(uploads.hashed, 2);
    let today = utc_day(DAY_START).unwrap();
    assert_eq!(
        uploads.days[&today].fingerprint,
        doc(MAC_ID, vec![event(1, 123, 456, None)], vec![quota.clone()])
            .upload
            .fingerprint()?
    );
    let root = tempfile::tempdir()?;
    let server = Fixture::start()?;
    let mut engine = server.open(root.path(), device.clone())?;
    engine.sync(&data, NOW);
    assert_eq!(engine.state().error, None);
    data.coverage.as_mut().unwrap().to_ms += 1000;
    uploads.prepare(&data, &device)?;
    assert_eq!(uploads.hashed, 0);
    engine.sync(&data, NOW + 1.);
    assert_eq!(engine.state().error, None);
    {
        let state = server.state.lock().unwrap();
        let body = &state.days[&(MAC_ID.to_owned(), today)].upload;
        assert_eq!(body.quota_snapshots, vec![quota]);
        assert_eq!(body.events.len(), 1);
        assert_eq!(
            state
                .requests
                .iter()
                .rfind(|(method, _, _)| method == "PUT")
                .unwrap()
                .2,
            0
        );
    }
    Arc::make_mut(&mut data.events).push(event(3, 456, 100, None));
    uploads.prepare(&data, &device)?;
    assert_eq!(uploads.hashed, 1);
    let bounds = data.coverage.as_mut().unwrap();
    bounds.from_ms = bounds.to_ms + 1000;
    bounds.to_ms += 2000;
    engine.sync(&data, NOW + 3.);
    assert!(
        engine
            .state()
            .error
            .as_deref()
            .is_some_and(|e| e.contains("conflict"))
    );
    Ok(())
}

fn indexed_record(ms: i64, n: i64) -> String {
    json!({"timestamp":chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339(),
        "type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{
        "input_tokens":n,"cached_input_tokens":0,"output_tokens":0}}}})
    .to_string()
        + "\n"
}

#[test]
fn invalid_historical_day_does_not_block_clean_days_or_report_full_success() -> anyhow::Result<()> {
    use crate::service::{RefreshReason, UsageService};
    use std::fs;
    let root = tempfile::tempdir()?;
    let sessions = root.path().join("sessions");
    fs::create_dir(&sessions)?;
    let record = indexed_record;
    let bad_time = DAY_START - 11 * protocol::DAY_MS;
    let day = utc_day(DAY_START).unwrap();
    let bad = utc_day(bad_time).unwrap();
    let open = || {
        UsageService::open(
            &root.path().join("local.db"),
            root.path().into(),
            Some(root.path().into()),
        )
    };
    fs::write(sessions.join("old.jsonl"), record(bad_time, -1))?;
    let good = sessions.join("today.jsonl");
    fs::write(&good, record(DAY_START + 1000, 230))?;
    let service_data = || -> anyhow::Result<_> {
        let mut service = open()?;
        service.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
        service.local_usage(NOW)
    };
    let device = device(MAC_ID);
    let mut out = outbox::Outbox::default();
    let initial = service_data()?;
    out.prepare(&initial, &device)?;
    assert!(initial.coverage.is_none());
    assert!(out.days.contains_key(&day));
    assert!(!out.days.contains_key(&bad));
    fs::write(
        &good,
        record(DAY_START + 1000, 230) + &record(DAY_START + 2000, 400),
    )?;
    let next = service_data()?;
    out.prepare(&next, &device)?;
    let batch = out.document(&device, day, &out.days[&day], false);
    assert_eq!(
        batch.events.iter().map(|e| e.input_tokens).sum::<i64>(),
        400
    );
    assert!(!out.days.contains_key(&bad));
    let server = Fixture::start()?;
    let mut engine = server.open(root.path(), device.clone())?;
    engine.sync(&next, NOW);
    let status = engine.state();
    assert_eq!(status.error, None);
    assert!(status.upload_blocked);
    assert_eq!(status.last_manifest_at, Some(NOW));
    assert_eq!(status.last_success_at, None);
    {
        let server = server.state.lock().unwrap();
        assert_eq!(
            server.days[&(MAC_ID.into(), day)]
                .upload
                .events
                .iter()
                .map(|e| e.input_tokens)
                .sum::<i64>(),
            400
        );
        assert!(!server.days.contains_key(&(MAC_ID.into(), bad)));
    }
    fs::write(sessions.join("old.jsonl"), record(bad_time, 10))?;
    let repaired = service_data()?;
    out.prepare(&repaired, &device)?;
    assert!(out.days.contains_key(&bad));
    engine.sync(&repaired, NOW + 1.);
    assert_eq!(engine.state().last_success_at, Some(NOW + 1.));
    assert!(!engine.state().upload_blocked);
    Ok(())
}

#[test]
fn disk_cache_expires_only_after_success_and_preserves_unacknowledged_uploads() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let path = root.path().join("cache.sqlite");
    let mut cache = cache::Cache::open(&path)?;
    let day = utc_day(DAY_START).unwrap();
    for id in [WIN_ID, MAC_ID] {
        let mut document = doc(id, vec![event(1, 100, 45, None)], vec![]);
        document.revision = document.upload.fingerprint()?;
        let entry = document.entry();
        let raw = serde_json::to_vec(&document)?;
        cache.save_document(document, &entry, &raw)?;
    }
    let pending = (MAC_ID.to_owned(), day);
    cache.update_upload_queue(MAC_ID, std::iter::empty(), [&pending])?;
    let db = rusqlite::Connection::open(&path)?;
    let count = || {
        db.query_row(
            "SELECT COUNT(*) FROM days WHERE document IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    // 光是改变查询范围不能回收离线缓存。
    cache.load_window(day.succ_opt().unwrap())?;
    assert_eq!(count()?, 2);
    cache.finish_transfer(None)?;
    assert!(cache.last_success.is_none());
    assert_eq!(count()?, 1);
    assert_eq!(
        db.query_row("SELECT device FROM days", [], |r| r.get::<_, String>(0))?,
        MAC_ID
    );
    cache.load_window(day)?;
    let mut returned = doc(WIN_ID, vec![event(1, 100, 45, None)], vec![]);
    returned.revision = returned.upload.fingerprint()?;
    let entry = returned.entry();
    let raw = serde_json::to_vec(&returned)?;
    cache.save_entries(day, [entry.clone()])?;
    cache.save_document(returned, &entry, &raw)?;
    cache.save_entries(day, [])?;
    cache.finish_transfer(Some(NOW + 1.))?;
    assert_eq!(cache.last_success, Some(NOW + 1.));
    assert_eq!(count()?, 1);
    // 清单中被移除的分片若以原版本重新出现，必须重新取得正文并持久化。
    cache.save_entries(day, [entry.clone()])?;
    assert!(cache.days[&entry.key()].document.is_none());
    Ok(())
}

#[test]
#[ignore = "run with cargo test --release -p usage-core --lib paired_refresh_cost -- --ignored --nocapture"]
fn paired_refresh_cost() -> anyhow::Result<()> {
    use crate::service::{RefreshReason, UsageService};
    use crate::store::Store;
    use std::{fs, hint::black_box, time::Instant};
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("sessions"))?;
    let db = root.join("usage.sqlite");
    let events: Vec<_> = (0u64..50000)
        .map(|i| {
            let mut row = event(1, 3_599_000 - i as i64 * 80_000, 30, Some("synthetic"));
            row.signature = i.to_be_bytes().repeat(4);
            row
        })
        .collect();
    let mut store = Store::open(&db)?;
    store.insert(&events)?;
    store.save_quota(&QuotaSnapshot {
        limit_id: "codex".into(),
        used_percent: 10.,
        window_duration_minutes: 10080,
        starts_at: NOW - 86400.,
        resets_at: NOW + 518400.,
        fetched_at: NOW - 30.,
    })?;
    drop(store);
    let file = root.join("sessions/live.jsonl");
    let mut writer = fs::File::create(&file)?;
    let mut service = UsageService::open(&db, root.into(), Some(root.into()))?;
    service.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
    let mut data = service.local_usage(NOW)?;
    let url = "http://127.0.0.1";
    let cfg = SyncConfig::new(url, device(MAC_ID))?;
    let cache_root = root.join("cache");
    drop(SyncEngine::open(&cache_root, cfg.clone(), MAC_ID.into())?);
    let path = fs::read_dir(cache_root)?.next().unwrap()?.path();
    let mut cache = cache::Cache::open(&path)?;
    let mut docs = vec![];
    for id in [MAC_ID, WIN_ID] {
        if id == WIN_ID {
            for event in Arc::make_mut(&mut data.events) {
                event.signature[0] ^= 0xff;
            }
        }
        let mut out = outbox::Outbox::default();
        out.prepare(&data, &device(id))?;
        for (&day, batch) in &out.days {
            let upload = out.document(&device(id), day, batch, false);
            docs.push(DayDocument {
                revision: upload.fingerprint()?,
                upload,
                updated_at: NOW as i64,
            });
        }
    }
    cache.save_entries(docs[0].upload.day, docs.iter().map(DayDocument::entry))?;
    for doc in docs {
        let raw = serde_json::to_vec(&doc)?;
        cache.save_document(doc.clone(), &doc.entry(), &raw)?;
    }
    drop(cache);
    drop(data);
    let mut engine = SyncEngine::open(&root.join("cache"), cfg, MAC_ID.into())?;
    let mut remote = engine.remote_snapshot(&service.local_usage(NOW)?);
    let first = remote.presentation(&service.local_usage(NOW)?);
    assert_eq!(first.devices.len(), 2);
    assert!(first.combined_available);
    assert_eq!(
        first.snapshot.today.displayed_tokens,
        first.devices[0].snapshot.today.displayed_tokens * 2
    );
    for phase in ["warm", "new snapshot", "append"] {
        let mut totals = vec![];
        let mut merges = vec![];
        for i in 0..12 {
            let timer = Instant::now();
            if phase == "append" {
                let stamp = chrono::DateTime::from_timestamp_millis(
                    (NOW * 1000.) as i64 - 60000 + i * 1000,
                )
                .unwrap();
                writeln!(
                    writer,
                    "{}",
                    json!({"type":"event_msg","timestamp":stamp.to_rfc3339(),"payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":23,"cached_input_tokens":8,"output_tokens":5}}}})
                )?;
                service.refresh_files(std::slice::from_ref(&file), NOW)?;
            }
            let local = service.local_usage(NOW)?;
            let split = Instant::now();
            if phase == "new snapshot" {
                remote = engine.remote_snapshot(&local);
            }
            let view = black_box(remote.presentation(&local));
            let end = Instant::now();
            assert_eq!(
                view.snapshot.today.displayed_tokens,
                first.snapshot.today.displayed_tokens
                    + if phase == "append" { (i + 1) * 28 } else { 0 }
            );
            if i >= 2 {
                totals.push(end - timer);
                merges.push(end - split);
            }
        }
        let median = |mut s: Vec<Duration>| {
            s.sort_unstable();
            (s[4] + s[5]).as_secs_f64() * 500.
        };
        println!(
            "paired 50k x 2 {phase} median total {:.3} ms merge {:.3} ms",
            median(totals),
            median(merges)
        );
    }
    Ok(())
}

#[test]
fn incremental_aggregates_match_cold_views_after_late_changes_removal_and_conflicts()
-> anyhow::Result<()> {
    let memo = Arc::default();
    let key = |id, events: Vec<StoredUsageEvent>, offset: i64| -> anyhow::Result<_> {
        let mut day = doc(id, events, vec![]);
        day.upload.day = utc_day(DAY_START + offset).unwrap();
        day.upload.coverage.from_ms += offset;
        day.upload.coverage.to_ms += offset;
        day.revision = day.upload.fingerprint()?;
        Ok(day)
    };
    let prior = key(
        WIN_ID,
        vec![event(1, -protocol::DAY_MS + 5, 50, None)],
        -protocol::DAY_MS,
    )?;
    let today = key(WIN_ID, vec![event(2, 45, 100, None)], 0)?;
    let mut data = local(
        vec![
            event(3, -protocol::DAY_MS + 77, 65, None),
            event(4, 50, 120, None),
        ],
        None,
    );
    let check = |data: &LocalUsageData, docs: Vec<&DayDocument>| -> anyhow::Result<_> {
        let rows = || {
            docs.iter()
                .map(|d| (d.entry(), Some(Arc::new((*d).clone()))))
        };
        let render = |cache| {
            RemoteSnapshot::new(device(MAC_ID), SyncState::default(), rows(), cache)
                .presentation(data)
        };
        let incremental = render(Arc::clone(&memo));
        let cold = render(Default::default());
        assert_eq!(
            serde_json::to_value(&incremental)?,
            serde_json::to_value(cold)?
        );
        Ok(incremental)
    };
    assert!(check(&data, vec![&prior, &today])?.combined_available);
    Arc::make_mut(&mut data.events).push(event(5, 75, 90, None));
    check(&data, vec![&prior, &today])?;
    let mut metadata = today.clone();
    metadata.upload.coverage.to_ms += 500;
    metadata.updated_at += 1;
    check(&data, vec![&prior, &metadata])?;
    let late = key(
        WIN_ID,
        vec![event(1, -protocol::DAY_MS + 5, 80, None)],
        -protocol::DAY_MS,
    )?;
    check(&data, vec![&late, &today])?;
    check(&data, vec![&today])?;
    check(&data, vec![&prior, &today])?;
    let conflict = key(WIN_ID, vec![event(3, 45, 100, None)], 0)?;
    assert!(!check(&data, vec![&prior, &conflict])?.combined_available);
    assert!(check(&data, vec![&prior, &today])?.combined_available);
    Arc::make_mut(&mut data.events)[0] = event(3, -protocol::DAY_MS + 77, 180, Some("corrected"));
    check(&data, vec![&prior, &today])?;
    check(&data, vec![])?;
    check(&data, vec![&today])?;
    Ok(())
}

#[test]
fn invalid_rewrite_excludes_old_and_uncommitted_days_and_unknown_times_block_every_day()
-> anyhow::Result<()> {
    use crate::service::{RefreshReason, UsageService};
    use std::fs;
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let file = dir.join("changed.jsonl");
    let yesterday = DAY_START - protocol::DAY_MS;
    let earlier = yesterday - protocol::DAY_MS;
    let mut core = UsageService::open(
        &root.path().join("local.db"),
        root.path().into(),
        Some(root.path().into()),
    )?;
    fs::write(&file, indexed_record(earlier, 30))?;
    core.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
    let mut out = outbox::Outbox::default();
    let device = device(MAC_ID);
    fs::write(
        &file,
        indexed_record(yesterday, -1) + &indexed_record(DAY_START, 90),
    )?;
    core.refresh_files(std::slice::from_ref(&file), NOW + 1.)?;
    let data = core.local_usage(NOW + 1.)?;
    assert_eq!(data.events[0].usage.total(), 30);
    out.prepare(&data, &device)?;
    assert!(!out.days.is_empty());
    for ms in [earlier, yesterday, DAY_START] {
        assert!(
            !out.days.contains_key(&utc_day(ms).unwrap()),
            "unverified date {ms}"
        );
    }
    fs::write(&file, "{\"type\":\"token_count\"\n")?;
    core.refresh(RefreshReason::SessionsChanged, NOW + 2., |_| {})?;
    out.prepare(&core.local_usage(NOW + 2.)?, &device)?;
    assert!(out.days.is_empty());
    fs::write(&file, indexed_record(DAY_START, 90))?;
    core.refresh(RefreshReason::SessionsChanged, NOW + 3., |_| {})?;
    let restored = core.local_usage(NOW + 3.)?;
    out.prepare(&restored, &device)?;
    assert!(out.days.contains_key(&utc_day(DAY_START).unwrap()));
    assert_eq!(restored.events[0].usage.total(), 90);
    Ok(())
}

#[test]
fn corrected_logs_match_cold_rebuild_restart_and_the_uploaded_body() -> anyhow::Result<()> {
    use crate::service::{RefreshReason, UsageService};
    use std::fs;
    let pad =
        json!({"type":"response_item","payload":{"body":"x".repeat(5500)}}).to_string() + "\n";
    let count = |second: i64, n| indexed_record(DAY_START + second * 1000, n);
    let single = |second, n| count(second, n).replace("total_token_usage", "last_token_usage");
    for (before, after, total) in [
        (
            count(1, 100) + &count(2, 150),
            count(1, 120) + &count(2, 150),
            150,
        ),
        (
            pad.clone() + &single(1, 100) + &pad,
            pad.clone() + &single(1, 220) + &pad + &single(2, 30),
            250,
        ),
    ] {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("sessions");
        fs::create_dir(&dir)?;
        let file = dir.join("rewrite.jsonl");
        let open = |name: &str| {
            UsageService::open(
                &root.path().join(name),
                root.path().into(),
                Some(root.path().into()),
            )
        };
        let scan = |core: &mut UsageService| -> anyhow::Result<_> {
            core.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
            core.local_usage(NOW)
        };
        fs::write(&file, before)?;
        let mut core = open("warm")?;
        scan(&mut core)?;
        fs::write(&file, after)?;
        let corrected = scan(&mut core)?;
        drop(core);
        let cold = scan(&mut open("cold")?)?;
        let restarted = scan(&mut open("warm")?)?;
        assert_eq!(corrected.events, cold.events);
        assert_eq!(restarted.events, cold.events);
        assert_eq!(
            cold.events.iter().map(|e| e.usage.total()).sum::<i64>(),
            total
        );
        assert!(!corrected.scan_failed() && !restarted.scan_failed());
        let server = Fixture::start()?;
        let mut engine = server.open(root.path(), device(MAC_ID))?;
        engine.sync(&corrected, NOW);
        assert_eq!(engine.state().error, None);
        let sent = server.state.lock().unwrap();
        let body = &sent.days[&(MAC_ID.into(), utc_day(DAY_START).unwrap())].upload;
        let mut expected: Vec<_> = cold.events.iter().map(SyncEvent::from).collect();
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(json!(body.events), json!(expected));
    }
    Ok(())
}

#[test]
fn session_hint_is_local_only_and_must_agree_with_remote_official_observations()
-> anyhow::Result<()> {
    let midnight = DAY_START as f64 / 1000.;
    let quota = |offset, percent| QuotaSnapshot {
        limit_id: "codex".into(),
        window_duration_minutes: 10080,
        starts_at: midnight - 86400.,
        resets_at: midnight + 6. * 86400.,
        fetched_at: midnight + offset,
        used_percent: percent,
    };
    let mut data = local(vec![], Some(quota(3540., 25.)));
    data.quota_history = Arc::new(vec![quota(-10800., 10.), quota(3540., 25.)]);
    data.session_hints = Arc::new(vec![quota(-60., 20.)]);
    let mac = device(MAC_ID);
    let view = |docs: Vec<&DayDocument>| {
        presentation::build(&data, &mac, docs, [], SyncState::default(), &Utc)
    };
    assert_eq!(view(vec![]).snapshot.today.quota_consumed_percent, Some(5.));
    let lower = doc(WIN_ID, vec![], vec![quota(1200., 15.)]);
    assert_eq!(
        view(vec![&lower]).snapshot.today.quota_consumed_percent,
        None
    );
    let mut out = outbox::Outbox::default();
    data.coverage.as_mut().unwrap().from_ms -= protocol::DAY_MS;
    out.prepare(&data, &mac)?;
    assert_eq!(
        out.days
            .iter()
            .map(|(date, batch)| out
                .document(&mac, *date, batch, false)
                .quota_snapshots
                .len())
            .sum::<usize>(),
        2
    );
    Ok(())
}

#[test]
fn conflicting_copies_do_not_publish_either_side_of_a_cross_day_delta() -> anyhow::Result<()> {
    use crate::service::{RefreshReason, UsageService};
    use std::fs;
    let root = tempfile::tempdir()?;
    let dir = root.path().join("sessions");
    fs::create_dir(&dir)?;
    let a = dir.join("a.jsonl");
    let b = dir.join("b.jsonl");
    let records =
        |prefix| indexed_record(DAY_START - 1000, prefix) + &indexed_record(DAY_START + 1000, 150);
    for file in [&a, &b] {
        fs::write(file, records(100))?;
    }
    let mut core = UsageService::open(
        &root.path().join("db"),
        root.path().into(),
        Some(root.path().into()),
    )?;
    core.refresh(RefreshReason::SessionsChanged, NOW, |_| {})?;
    fs::write(&a, records(120))?;
    core.refresh_files(&[a], NOW + 1.)?;
    let local = core.local_usage(NOW + 1.)?;
    assert!(local.scan_failed());
    let day = utc_day(DAY_START).unwrap();
    let previous = day.pred_opt().unwrap();
    let device = device(MAC_ID);
    let mut out = outbox::Outbox::default();
    out.prepare(&local, &device)?;
    assert!(!out.days.contains_key(&previous));
    assert!(!out.days.contains_key(&day));
    assert!(out.days.contains_key(&previous.pred_opt().unwrap()));

    fs::write(b, records(120))?;
    core.refresh(RefreshReason::SessionsChanged, NOW + 2., |_| {})?;
    let local = core.local_usage(NOW + 2.)?;
    assert!(!local.scan_failed());
    let fixture = Fixture::start()?;
    let mut engine = fixture.open(root.path(), device)?;
    engine.sync(&local, NOW + 2.);
    assert_eq!(engine.state().error, None);
    let state = fixture.state.lock().unwrap();
    for (date, expected) in [(previous, 120), (day, 30)] {
        let body = &state.days[&(MAC_ID.into(), date)].upload;
        assert_eq!(body.events.len(), 1);
        assert_eq!(body.events[0].input_tokens, expected);
    }
    Ok(())
}
