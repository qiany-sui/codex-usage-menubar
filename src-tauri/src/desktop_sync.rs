use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};
mod worker;
use std::{fs, io::ErrorKind};
use usage_core::model::UsageSnapshot;
use usage_core::sync::{
    LocalUsageData, RemoteSnapshot, SyncConfig, SyncDevice, SyncPlatform, UsagePresentation,
    probe_sync_connection,
};
use uuid::Uuid;
pub(crate) use worker::SyncUpdate;
use worker::SyncWorker;

#[cfg(test)]
mod tests;

const READ_SETTINGS_ERROR: &str = "无法读取设备同步设置，请检查应用数据目录。";
const SAVE_SETTINGS_ERROR: &str = "无法保存设备同步设置，请检查应用数据目录。";
const READ_TOKEN_ERROR: &str = "无法读取同步令牌，请解锁系统凭据存储或重新输入令牌。";
const WRITE_TOKEN_ERROR: &str = "无法保存同步令牌，请检查系统凭据存储。";
const INVALID_TOKEN: &str = "同步令牌只能使用不含空格的可见 ASCII 字符。";
const TOKEN_REQUIRED: &str = "请为此服务器输入专用同步令牌。";
const SETTINGS_FILE: &str = "sync-settings.json";
const SYNC_INTERVAL: Duration = Duration::from_secs(60);

pub(super) struct DeviceSync {
    path: PathBuf,
    settings: Result<SyncSettings, &'static str>,
    worker: SyncWorker,
    remote: Option<RemoteSnapshot>,
    syncing: bool,
    open_error: Option<&'static str>,
    last_attempt: Option<Instant>,
}

impl DeviceSync {
    pub(super) fn load(
        root: &Path,
        quitting: Arc<AtomicBool>,
        publish: impl Fn(Box<SyncUpdate>) + Send + 'static,
    ) -> Self {
        let path = root.join(SETTINGS_FILE);
        Self {
            settings: SyncSettings::load(&path),
            path,
            worker: SyncWorker::spawn(
                root.join("device-sync"),
                quitting,
                NativeCredentials,
                publish,
            ),
            remote: None,
            syncing: false,
            open_error: None,
            last_attempt: None,
        }
    }

    pub(super) fn settings(&mut self) -> Result<SyncSettingsView, &'static str> {
        if self.settings.is_err() {
            self.settings = SyncSettings::load(&self.path);
        }
        self.settings
            .as_ref()
            .map(SyncSettings::view)
            .map_err(|error| *error)
    }

    pub(super) fn apply_saved(&mut self, settings: SyncSettings) -> SyncSettingsView {
        let view = settings.view();
        self.settings = Ok(settings);
        self.invalidate();
        view
    }

    pub(super) fn invalidate(&mut self) {
        self.worker.invalidate();
        self.syncing = false;
        self.remote = None;
        self.open_error = None;
        self.last_attempt = None;
    }

    pub(super) fn enabled(&self) -> bool {
        matches!(&self.settings, Ok(settings) if settings.enabled)
    }

    pub(super) fn syncing(&self) -> bool {
        self.syncing
    }

    fn due(&self, manual: bool) -> bool {
        self.enabled()
            && !self.syncing
            && (manual
                || self
                    .last_attempt
                    .is_none_or(|time| time.elapsed() >= SYNC_INTERVAL))
    }

    pub(super) fn start(&mut self, local: &LocalUsageData, manual: bool) {
        if !self.due(manual) {
            return;
        }
        if let Ok(settings) = &self.settings {
            self.last_attempt = Some(Instant::now());
            self.syncing = self.worker.submit(settings.clone(), local.clone());
            if !self.syncing {
                self.open_error = Some("设备同步服务已退出，请重新启动应用。");
            }
        }
    }

    pub(super) fn accept(&mut self, update: SyncUpdate) -> bool {
        if !self.worker.current(update.generation) {
            return false;
        }
        self.syncing = !update.finished;
        match update.remote {
            Ok(remote) => {
                self.remote = Some(remote);
                self.open_error = None;
            }
            Err(error) => self.open_error = Some(error),
        }
        true
    }

    pub(super) fn presentation(&mut self, local: &LocalUsageData) -> UsagePresentation {
        let mut view = match self.remote.as_mut() {
            Some(remote) => remote.presentation(local),
            None => self.local(local.snapshot.clone(), Some(local)),
        };
        view.sync.syncing = self.syncing;
        if let Some(error) = self.open_error {
            view.sync.error = Some(error.to_owned());
        }
        view
    }

    pub(super) fn local(
        &self,
        snapshot: UsageSnapshot,
        local: Option<&LocalUsageData>,
    ) -> UsagePresentation {
        if let Ok(settings) = &self.settings
            && settings.enabled
        {
            let mut view = UsagePresentation::awaiting(snapshot, settings.device.clone(), local);
            view.sync.error = self.open_error.map(str::to_string);
            view.sync.syncing = self.syncing;
            return view;
        }
        let mut view = UsagePresentation::local_scan(snapshot, local);
        if let Err(error) = self.settings {
            view.sync.error = Some(error.to_owned());
        }
        view
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SyncSettings {
    enabled: bool,
    server_url: String,
    device: SyncDevice,
    credential_id: Option<Uuid>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SyncSettingsView {
    enabled: bool,
    server_url: String,
    device_name: String,
    token_configured: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SyncSettingsInput {
    enabled: bool,
    server_url: String,
    device_name: String,
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SyncConnectionInput {
    server_url: String,
    device_name: String,
    token: String,
}

pub(super) trait CredentialStore {
    fn read(&self, id: Uuid) -> Result<String, &'static str>;
    fn write(&mut self, id: Uuid, token: &str) -> Result<(), &'static str>;
    fn remove(&mut self, id: Uuid);
}

impl SyncSettings {
    pub(super) fn load(path: &Path) -> Result<Self, &'static str> {
        if let Some(settings) = Self::read(path)? {
            return Ok(settings);
        }
        let settings = Self {
            enabled: false,
            server_url: String::new(),
            device: local_device()?,
            credential_id: None,
        };
        settings.persist(path)?;
        Ok(settings)
    }

    fn read(path: &Path) -> Result<Option<Self>, &'static str> {
        let settings: Self = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| READ_SETTINGS_ERROR)?,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(READ_SETTINGS_ERROR),
        };
        if settings.enabled || !settings.server_url.is_empty() {
            settings.config()?;
        }
        Ok(Some(settings))
    }

    pub(super) fn view(&self) -> SyncSettingsView {
        SyncSettingsView {
            enabled: self.enabled,
            server_url: self.server_url.clone(),
            device_name: self.device.name.clone(),
            token_configured: self.credential_id.is_some(),
        }
    }

    pub(super) fn config(&self) -> Result<SyncConfig, &'static str> {
        SyncConfig::new(&self.server_url, self.device.clone()).map_err(|_| READ_SETTINGS_ERROR)
    }

    pub(super) fn read_token(
        &self,
        credentials: &impl CredentialStore,
    ) -> Result<String, &'static str> {
        let id = self.credential_id.ok_or(READ_TOKEN_ERROR)?;
        let token = credentials.read(id)?;
        valid_token(&token).then_some(token).ok_or(READ_TOKEN_ERROR)
    }

    pub(super) fn save(
        &mut self,
        path: &Path,
        credentials: &mut impl CredentialStore,
        input: SyncSettingsInput,
    ) -> Result<(), &'static str> {
        let mut next = self.clone();
        next.enabled = input.enabled;
        let mut new_entry = None;
        if input.enabled {
            let config = requested_config(&input.server_url, next.device, &input.device_name)?;
            if input.token.is_empty() {
                if config.server_url != self.server_url {
                    return Err(TOKEN_REQUIRED);
                }
                // 仅同一规范化地址可沿用凭据。读取失败时可重新输入令牌。
                self.read_token(credentials)?;
            } else {
                if !valid_token(&input.token) {
                    return Err(INVALID_TOKEN);
                }
                let id = Uuid::new_v4();
                if let Err(error) = credentials.write(id, &input.token) {
                    credentials.remove(id);
                    return Err(error);
                }
                new_entry = Some(id);
                next.credential_id = Some(id);
            }
            next.server_url = config.server_url;
            next.device = config.device;
        }

        if let Err(error) = next.persist(path) {
            if let Some(id) = new_entry {
                credentials.remove(id);
            }
            return Err(error);
        }
        if let (Some(_), Some(old)) = (new_entry, self.credential_id) {
            credentials.remove(old);
        }
        *self = next;
        Ok(())
    }

    fn persist(&self, path: &Path) -> Result<(), &'static str> {
        let directory = path.parent().ok_or(SAVE_SETTINGS_ERROR)?;
        fs::create_dir_all(directory).map_err(|_| SAVE_SETTINGS_ERROR)?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(directory).map_err(|_| SAVE_SETTINGS_ERROR)?;
        serde_json::to_writer(temporary.as_file_mut(), self).map_err(|_| SAVE_SETTINGS_ERROR)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| SAVE_SETTINGS_ERROR)?;
        temporary.persist(path).map_err(|_| SAVE_SETTINGS_ERROR)?;
        Ok(())
    }
}

pub(super) fn save_in_background(
    root: PathBuf,
    input: SyncSettingsInput,
    mut credentials: impl CredentialStore + Send + 'static,
) -> tauri::async_runtime::JoinHandle<Result<SyncSettings, &'static str>> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = root.join(SETTINGS_FILE);
        let mut settings = SyncSettings::load(&path)?;
        settings.save(&path, &mut credentials, input)?;
        Ok(settings)
    })
}

pub(super) fn test_connection(
    root: &Path,
    input: SyncConnectionInput,
) -> Result<&'static str, &'static str> {
    // 读取已保存的配置，连接测试不经过正在传输用量的工作线程。
    let settings = SyncSettings::read(&root.join(SETTINGS_FILE)).ok().flatten();
    let (config, token) = connection_parameters(settings.as_ref(), &NativeCredentials, input)?;
    probe_sync_connection(&config, &token).map(|()| "连接成功。")
}

fn requested_config(
    server_url: &str,
    mut device: SyncDevice,
    device_name: &str,
) -> Result<SyncConfig, &'static str> {
    let name = device_name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("设备名称须为 1–64 个字符，且不能包含控制字符。");
    }
    device.name = name.into();
    SyncConfig::new(server_url, device)
        .map_err(|_| "请输入有效的 HTTPS 同步地址。本机测试可使用回环 HTTP 地址。")
}

fn connection_parameters(
    settings: Option<&SyncSettings>,
    credentials: &impl CredentialStore,
    input: SyncConnectionInput,
) -> Result<(SyncConfig, String), &'static str> {
    let device = match settings {
        Some(settings) => settings.device.clone(),
        None => local_device()?,
    };
    let config = requested_config(&input.server_url, device, &input.device_name)?;
    let token = if input.token.is_empty() {
        let saved = settings
            .filter(|settings| {
                settings.credential_id.is_some()
                    && settings
                        .config()
                        .is_ok_and(|saved| saved.server_url == config.server_url)
            })
            .ok_or(TOKEN_REQUIRED)?;
        saved.read_token(credentials)?
    } else if valid_token(&input.token) {
        input.token
    } else {
        return Err(INVALID_TOKEN);
    };
    Ok((config, token))
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn local_device() -> Result<SyncDevice, &'static str> {
    #[cfg(target_os = "macos")]
    let device = SyncDevice::new("这台 Mac", SyncPlatform::Macos);
    #[cfg(target_os = "windows")]
    let device = SyncDevice::new("这台 Windows 电脑", SyncPlatform::Windows);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    return Err("此系统暂不支持设备同步。");
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    device.map_err(|_| READ_SETTINGS_ERROR)
}

pub(super) struct NativeCredentials;

impl CredentialStore for NativeCredentials {
    fn read(&self, id: Uuid) -> Result<String, &'static str> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        return credential_entry(id)
            .and_then(|entry| entry.get_password())
            .map_err(|_| READ_TOKEN_ERROR);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        Err(READ_TOKEN_ERROR)
    }

    fn write(&mut self, id: Uuid, token: &str) -> Result<(), &'static str> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        return credential_entry(id)
            .and_then(|entry| entry.set_password(token))
            .map_err(|_| WRITE_TOKEN_ERROR);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        Err(WRITE_TOKEN_ERROR)
    }

    fn remove(&mut self, id: Uuid) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _ = credential_entry(id).and_then(|entry| entry.delete_credential());
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn credential_entry(id: Uuid) -> keyring_core::Result<keyring_core::Entry> {
    if keyring_core::get_default_store().is_none() {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()?;
        #[cfg(target_os = "windows")]
        let store = windows_native_keyring_store::Store::new()?;
        keyring_core::set_default_store(store);
    }
    keyring_core::Entry::new("com.local.CodexUsage.device-sync", &id.to_string())
}
