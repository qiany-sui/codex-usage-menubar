use super::{
    CredentialStore, SyncConnectionInput, SyncSettings, SyncSettingsInput, connection_parameters,
};
use std::collections::BTreeMap;
use std::fs;
use uuid::Uuid;

// Unit tests never read or change the user's OS credentials.
#[derive(Default)]
struct TestCredentials(BTreeMap<Uuid, String>);

impl CredentialStore for TestCredentials {
    fn read(&self, id: Uuid) -> Result<String, &'static str> {
        self.0.get(&id).cloned().ok_or("credential unavailable")
    }

    fn write(&mut self, id: Uuid, token: &str) -> Result<(), &'static str> {
        self.0.insert(id, token.to_string());
        Ok(())
    }

    fn remove(&mut self, id: Uuid) {
        self.0.remove(&id);
    }
}

fn input(server_url: &str, token: &str) -> SyncSettingsInput {
    SyncSettingsInput {
        enabled: true,
        device_name: "桌面测试机".into(),
        server_url: server_url.into(),
        token: token.into(),
    }
}

const SERVER: &str = "https://first.example.test/api/codex-usage";
const FIRST_TOKEN: &str = "test-credential-original";

fn connection_input(server_url: &str, token: &str) -> SyncConnectionInput {
    SyncConnectionInput {
        device_name: " 桌面测试机 ".into(),
        server_url: server_url.into(),
        token: token.into(),
    }
}

struct DenyCredentialAccess;

impl CredentialStore for DenyCredentialAccess {
    fn read(&self, _id: Uuid) -> Result<String, &'static str> {
        panic!("the connection test must not read the saved credential")
    }

    fn write(&mut self, _id: Uuid, _token: &str) -> Result<(), &'static str> {
        panic!("the connection test must not write a credential")
    }

    fn remove(&mut self, _id: Uuid) {
        panic!("the connection test must not remove a credential")
    }
}

#[test]
fn connection_test_validates_before_using_any_credential() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let check = |input| connection_parameters(Some(&settings), &DenyCredentialAccess, input);
    assert!(
        check(connection_input(
            "https://user:password@example.test/",
            FIRST_TOKEN
        ))
        .is_err()
    );
    assert!(check(connection_input(SERVER, "bad\nheader")).is_err());
    let mut malformed = connection_input(SERVER, "");
    malformed.device_name = " bad\nname ".into();
    assert!(check(malformed).unwrap_err().contains("设备名称"));
    let (config, token) = check(connection_input(&format!(" {SERVER}/ "), FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    assert_eq!(config.device.name, "桌面测试机");
    assert_eq!(config.server_url, SERVER);
    assert_eq!(token, FIRST_TOKEN);
    Ok(())
}

#[test]
fn connection_test_only_reuses_a_credential_for_the_same_canonical_server() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let mut credentials = TestCredentials::default();
    settings
        .save(&path, &mut credentials, input(SERVER, FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    let original = fs::read(&path)?;

    let (config, token) = connection_parameters(
        Some(&settings),
        &credentials,
        connection_input(&format!(" {SERVER}/ "), ""),
    )
    .map_err(anyhow::Error::msg)?;
    assert_eq!(config.server_url, SERVER);
    assert_eq!(token, FIRST_TOKEN);

    let changed = "https://second.example.test/api/codex-usage";
    assert!(
        connection_parameters(
            Some(&settings),
            &DenyCredentialAccess,
            connection_input(changed, "")
        )
        .is_err()
    );
    let (_, explicit) = connection_parameters(
        Some(&settings),
        &DenyCredentialAccess,
        connection_input(SERVER, "replacement"),
    )
    .map_err(anyhow::Error::msg)?;
    assert_eq!(explicit, "replacement");
    assert_eq!(credentials.0.len(), 1);
    assert_eq!(
        credentials.read(settings.credential_id.unwrap()),
        Ok(FIRST_TOKEN.into())
    );
    assert_eq!(fs::read(&path)?, original);
    assert!(!temporary.path().join("device-sync").exists());
    Ok(())
}

#[test]
fn invalid_address_name_or_bearer_leaves_settings_untouched() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let before = fs::read(&path)?;
    let mut credentials = TestCredentials::default();

    for address in [
        "first.example.test",
        "http://first.example.test/api/codex-usage",
        "https://user:password@first.example.test/api/codex-usage",
        "https://first.example.test/api/codex-usage?token=secret",
        "https://first.example.test/api/codex-usage#secret",
    ] {
        assert!(
            settings
                .save(&path, &mut credentials, input(address, FIRST_TOKEN))
                .is_err()
        );
    }
    for bearer in ["", " ", " one", "two words", "token\r\n", "中文"] {
        assert!(
            settings
                .save(&path, &mut credentials, input(SERVER, bearer))
                .is_err()
        );
    }
    for name in [String::new(), "控制\n字符".into(), "字".repeat(65)] {
        let mut request = input(SERVER, FIRST_TOKEN);
        request.device_name = name;
        assert!(settings.save(&path, &mut credentials, request).is_err());
    }
    assert_eq!(fs::read(&path)?, before);
    assert!(credentials.0.is_empty());
    Ok(())
}

#[test]
fn canonical_server_reuses_credential_and_changed_server_requires_replacement() -> anyhow::Result<()>
{
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let mut credentials = TestCredentials::default();
    settings
        .save(&path, &mut credentials, input(SERVER, FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    let original = settings.credential_id.unwrap();

    settings
        .save(&path, &mut credentials, input(&format!("{SERVER}/"), ""))
        .map_err(anyhow::Error::msg)?;
    assert_eq!(settings.credential_id, Some(original));
    let before = fs::read(&path)?;
    let changed = "https://second.example.test/api/codex-usage";
    assert!(
        settings
            .save(&path, &mut credentials, input(changed, ""))
            .is_err()
    );
    assert_eq!(fs::read(&path)?, before);
    assert!(credentials.read(original).is_ok());

    const NEXT_TOKEN: &str = "test-credential-replacement";
    settings
        .save(&path, &mut credentials, input(changed, NEXT_TOKEN))
        .map_err(anyhow::Error::msg)?;
    let persisted = fs::read_to_string(&path)?;
    let dto = serde_json::to_value(settings.view())?;
    assert_eq!(dto["serverUrl"], changed);
    assert_eq!(dto["tokenConfigured"], true);
    assert!(dto.get("token").is_none() && dto.get("credentialId").is_none());
    assert!(!persisted.contains(FIRST_TOKEN) && !persisted.contains(NEXT_TOKEN));
    assert_ne!(settings.credential_id, Some(original));
    assert!(credentials.read(original).is_err());
    assert_eq!(
        settings
            .read_token(&credentials)
            .map_err(anyhow::Error::msg)?,
        NEXT_TOKEN
    );
    Ok(())
}

#[test]
fn failed_atomic_replace_keeps_previous_settings_and_retires_only_new_entry() -> anyhow::Result<()>
{
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let mut credentials = TestCredentials::default();
    settings
        .save(&path, &mut credentials, input(SERVER, FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    let old_entry = settings.credential_id.unwrap();
    let before = fs::read(&path)?;
    let blocked_path = temporary.path().join("directory-cannot-be-replaced");
    fs::create_dir(&blocked_path)?;

    let result = settings.save(
        &blocked_path,
        &mut credentials,
        input(SERVER, "test-credential-unused"),
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(settings.credential_id, Some(old_entry));
    assert_eq!(
        settings
            .read_token(&credentials)
            .map_err(anyhow::Error::msg)?,
        FIRST_TOKEN
    );
    assert_eq!(credentials.0.len(), 1);
    Ok(())
}

#[test]
fn disable_rename_and_restart_keep_identity_and_saved_endpoint() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let identity = settings.device.id.clone();
    let mut credentials = TestCredentials::default();
    assert!(!settings.view().enabled);
    let mut request = input(SERVER, FIRST_TOKEN);
    request.device_name = "  新设备名  ".into();
    settings
        .save(&path, &mut credentials, request)
        .map_err(anyhow::Error::msg)?;
    let mut request = input("https://ignore.example.test", "");
    request.enabled = false;
    settings
        .save(&path, &mut credentials, request)
        .map_err(anyhow::Error::msg)?;

    let reopened = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    assert!(!reopened.view().enabled);
    assert_eq!(reopened.device.id, identity);
    assert_eq!(reopened.device.name, "新设备名");
    assert_eq!(reopened.view().server_url, SERVER);
    assert_eq!(
        reopened
            .read_token(&credentials)
            .map_err(anyhow::Error::msg)?,
        FIRST_TOKEN
    );
    Ok(())
}

#[test]
fn missing_saved_credential_can_be_replaced_but_not_reused() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("sync-settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let mut credentials = TestCredentials::default();
    settings
        .save(&path, &mut credentials, input(SERVER, FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    credentials.remove(settings.credential_id.unwrap());
    let before = fs::read(&path)?;

    assert!(settings.read_token(&credentials).is_err());
    assert!(
        settings
            .save(&path, &mut credentials, input(SERVER, ""))
            .is_err()
    );
    assert_eq!(fs::read(&path)?, before);
    settings
        .save(
            &path,
            &mut credentials,
            input(SERVER, "test-credential-recovered"),
        )
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        settings
            .read_token(&credentials)
            .map_err(anyhow::Error::msg)?,
        "test-credential-recovered"
    );
    Ok(())
}

#[test]
fn slow_sync_preserves_new_local_events_and_rejects_invalidated_results() -> anyhow::Result<()> {
    use super::{DeviceSync, SyncWorker};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use usage_core::service::{RefreshReason, UsageService};

    const TIMEOUT: Duration = Duration::from_secs(5);
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join("settings.json");
    let mut settings = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let mut credentials = TestCredentials::default();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let server = format!("http://{}", listener.local_addr()?);
    settings
        .save(&path, &mut credentials, input(&server, FIRST_TOKEN))
        .map_err(anyhow::Error::msg)?;
    let (entered, request) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let server = std::thread::spawn(move || -> anyhow::Result<()> {
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        for line in BufReader::new(&stream).lines() {
            if line?.is_empty() {
                break;
            }
        }
        entered.send(())?;
        resume.recv_timeout(TIMEOUT)?;
        let body = r#"{"protocolVersion":1,"entries":[]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    });
    let (send, receive) = mpsc::channel();
    let mut sync = DeviceSync {
        path,
        settings: Ok(settings),
        worker: SyncWorker::spawn(root.join("cache"), Arc::default(), credentials, move |v| {
            let _ = send.send(v);
        }),
        syncing: false,
        last_attempt: None,
        open_error: None,
        remote: None,
    };
    let clock = 1_704_110_400.;
    fs::create_dir(root.join("sessions"))?;
    let mut core = UsageService::open(
        &root.join("stats.sqlite"),
        root.to_owned(),
        Some(root.to_owned()),
    )?;
    let prior = core.local_usage(clock)?;
    sync.start(&prior, false);
    assert!(!sync.due(true), "only one simultaneous transfer");
    let preview = receive.recv_timeout(TIMEOUT)?;
    assert!(sync.accept(*preview));
    assert!(sync.syncing());
    request.recv_timeout(TIMEOUT)?;
    // 模拟服务仍等着许可才返回，此时本机设置和采集都必须可以继续执行。
    assert!(sync.settings().map_err(anyhow::Error::msg)?.enabled);
    let line = serde_json::json!({
        "timestamp": "2024-01-01T11:59:59Z","type":"event_msg",
        "payload":{"type":"token_count","info":{"last_token_usage":{
            "input_tokens":125,"cached_input_tokens":2,"output_tokens":5
        }}}
    });
    fs::write(root.join("sessions/new.jsonl"), format!("{line}\n"))?;
    core.refresh(RefreshReason::SessionsChanged, clock, |_| {})?;
    let latest = core.local_usage(clock)?;
    assert_eq!(latest.events.len(), 1);
    release.send(())?;
    server.join().unwrap()?;
    let response = receive.recv_timeout(TIMEOUT)?;
    assert!(sync.accept(*response));
    assert!(!sync.syncing());
    assert!(sync.due(true));
    assert!(!sync.due(false), "scheduled requests are throttled");
    let view = sync.presentation(&latest);
    assert_eq!(view.sync.error, None);
    assert!(view.combined_available);
    assert_eq!(view.snapshot.today.displayed_tokens, 130);

    // 旧配置的结果即使已在消息队列里，切换后也必须丢弃。
    let stale = super::SyncUpdate {
        generation: 0,
        remote: Err("old settings"),
        finished: true,
    };
    sync.invalidate();
    assert!(!sync.accept(stale));
    assert!(sync.due(false));
    assert!(sync.presentation(&latest).sync.error.is_none());
    drop(sync);
    assert!(matches!(
        receive.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    Ok(())
}

#[test]
fn a_blocked_credential_write_leaves_the_usage_thread_available() -> anyhow::Result<()> {
    use std::sync::mpsc;
    use std::time::Duration;
    use usage_core::service::{RefreshReason, UsageService};
    struct Slow(mpsc::Sender<std::thread::ThreadId>, mpsc::Receiver<()>);
    impl CredentialStore for Slow {
        fn read(&self, _: Uuid) -> Result<String, &'static str> {
            unreachable!()
        }
        fn write(&mut self, _: Uuid, _: &str) -> Result<(), &'static str> {
            self.0.send(std::thread::current().id()).unwrap();
            self.1
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "timeout")
        }
        fn remove(&mut self, _: Uuid) {
            unreachable!()
        }
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join(super::SETTINGS_FILE);
    let original = SyncSettings::load(&path).map_err(anyhow::Error::msg)?;
    let (entered, waiting) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let task = super::save_in_background(
        root.to_owned(),
        input(SERVER, FIRST_TOKEN),
        Slow(entered, resume),
    );
    let other = waiting.recv_timeout(Duration::from_secs(5))?;
    assert_ne!(other, std::thread::current().id());
    assert!(
        !SyncSettings::load(&path)
            .map_err(anyhow::Error::msg)?
            .enabled
    );
    fs::create_dir(root.join("sessions"))?;
    let mut core = UsageService::open(&root.join("stats.sqlite"), root.into(), Some(root.into()))?;
    core.refresh(RefreshReason::SessionsChanged, 1_704_110_400., |_| {})?;
    core.close()?;
    release.send(())?;
    let next = tauri::async_runtime::block_on(task)?.map_err(anyhow::Error::msg)?;
    assert!(next.enabled);
    assert_eq!(next.device.id, original.device.id);
    Ok(())
}
