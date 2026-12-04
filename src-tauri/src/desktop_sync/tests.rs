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
