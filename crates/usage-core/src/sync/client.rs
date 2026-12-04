use super::cache::{Cache, same_content};
use super::protocol::{
    DayDocument, DayKey, Entry, MAX_BYTES, Manifest, PutResponse, Upload, canonical_url,
    floor_millis, hex, upload_days, utc_day,
};
use super::{LocalUsageData, SyncConfig, SyncDevice, SyncState, UsagePresentation, presentation};
use anyhow::{Result, ensure};
use chrono::{Local, NaiveDate, Utc};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{StatusCode, Url};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

const MIN_INTERVAL: Duration = Duration::from_secs(60);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECTION_TEST_BYTES: usize = 1024 * 1024;
const DAY_TIMEOUT: Duration = Duration::from_secs(15);
// 一次清单、两个完整上传和一个完整下载仍有余量，常规链路继续受批量上限约束。
const PASS_TIMEOUT: Duration = Duration::from_secs(54);
const STAGE_MARGIN: Duration = Duration::from_secs(1);
const UPLOAD_BATCH: usize = 4;
const DOWNLOAD_BATCH: usize = 6;

struct Pass<'a> {
    deadline: Instant,
    interrupted: &'a dyn Fn() -> bool,
}

impl Pass<'_> {
    fn permits(&self, budget: Duration) -> bool {
        !(self.interrupted)() && self.deadline.saturating_duration_since(Instant::now()) >= budget
    }
}

/// Owns an independent cache and in-memory credentials. Run on a background thread.
pub struct SyncEngine {
    config: SyncConfig,
    base_url: Url,
    authorization: HeaderValue,
    client: Client,
    cache: Cache,
    status: SyncState,
    last_attempt: Option<Instant>,
}

impl SyncEngine {
    pub fn open(cache_root: &Path, config: SyncConfig, token: String) -> Result<Self> {
        let config = SyncConfig::new(&config.server_url, config.device)?;
        let base_url = canonical_url(&config.server_url)?;
        let authorization =
            authorization_header(&token).ok_or_else(|| anyhow::anyhow!("invalid sync token"))?;
        let client =
            http_client().map_err(|_| anyhow::anyhow!("cannot initialize sync connection"))?;
        std::fs::create_dir_all(cache_root)
            .map_err(|_| anyhow::anyhow!("cannot open sync cache"))?;
        let identity = hex(&Sha256::digest(config.server_url.as_bytes()));
        let cache = Cache::open(&cache_root.join(format!("{identity}.sqlite")))
            .map_err(|_| anyhow::anyhow!("cannot open sync cache"))?;
        let pending_days = cache.pending_count().map_err(|_| cache_error())?;
        let status = SyncState {
            configured: true,
            last_success_at: cache.last_success,
            awaiting_first_manifest: !cache.has_manifest,
            pending_days,
            ..SyncState::default()
        };
        Ok(Self {
            config,
            base_url,
            authorization,
            client,
            cache,
            status,
            last_attempt: None,
        })
    }

    pub fn state(&self) -> SyncState {
        self.status.clone()
    }

    pub fn presentation(&mut self, local: &LocalUsageData) -> UsagePresentation {
        if let Err(error) = self.prepare_cache(local) {
            self.status.error = Some(error.to_string());
        }
        let first = floor_millis(local.history_start).and_then(utc_day);
        let retained = self
            .cache
            .days
            .iter()
            .filter(|((_, day), _)| first.is_none_or(|first| *day >= first));
        presentation::build(
            local,
            &self.config.device,
            retained
                .clone()
                .filter_map(|(_, row)| row.document.as_ref()),
            retained.filter_map(|(_, row)| row.entry.as_ref()),
            self.state(),
            &Local,
        )
    }

    /// A bounded transfer pass. Successful day operations are durable even if other days fail.
    pub fn sync(&mut self, local: &LocalUsageData, now: f64, manual: bool) {
        self.sync_interruptible(local, now, manual, || false);
    }

    /// Finish the current HTTP request, then yield to a pending desktop command.
    pub fn sync_interruptible(
        &mut self,
        local: &LocalUsageData,
        now: f64,
        manual: bool,
        interrupted: impl Fn() -> bool,
    ) {
        if interrupted() {
            return;
        }
        if !manual
            && self
                .last_attempt
                .is_some_and(|time| time.elapsed() < MIN_INTERVAL)
        {
            return;
        }
        let started = Instant::now();
        self.last_attempt = Some(started);
        self.status.syncing = true;
        let pass = Pass {
            deadline: started + PASS_TIMEOUT,
            interrupted: &interrupted,
        };
        let result = self
            .prepare_cache(local)
            .and_then(|from| self.run(local, now, from, &pass));
        if !interrupted() {
            self.status.error = result.err().map(|error| error.to_string());
        }
        match self.cache.pending_count() {
            Ok(count) => self.status.pending_days = count,
            Err(_) if self.status.error.is_none() => {
                self.status.error = Some(cache_error().to_string())
            }
            Err(_) => {}
        }
        self.status.syncing = false;
        self.status.last_success_at = self.cache.last_success;
        self.status.awaiting_first_manifest = !self.cache.has_manifest;
    }

    fn prepare_cache(&mut self, local: &LocalUsageData) -> Result<NaiveDate> {
        let from = floor_millis(local.history_start)
            .and_then(utc_day)
            .ok_or_else(|| anyhow::anyhow!("invalid sync history start"))?;
        self.cache.load_window(from).map_err(|_| cache_error())?;
        self.status.pending_days = self.cache.pending_count().map_err(|_| cache_error())?;
        Ok(from)
    }

    fn run(
        &mut self,
        local: &LocalUsageData,
        now: f64,
        from: NaiveDate,
        pass: &Pass,
    ) -> Result<()> {
        let today = floor_millis(now)
            .and_then(utc_day)
            .ok_or_else(|| anyhow::anyhow!("invalid sync clock"))?;
        let mut uploads = upload_days(local, &self.config.device);
        if !pass.permits(MANIFEST_TIMEOUT) {
            return Ok(());
        }
        let mut manifest = match self.manifest(from, pass) {
            Ok(manifest) => manifest,
            Err(error) => {
                if !self.cache.has_manifest {
                    let keys = uploads
                        .keys()
                        .map(|&day| (self.config.device.id.clone(), day))
                        .collect::<Vec<_>>();
                    self.cache
                        .update_upload_queue(&self.config.device.id, None, &keys)
                        .map_err(|_| cache_error())?;
                }
                return Err(error);
            }
        };
        self.cache
            .save_entries(from, manifest.values().cloned())
            .map_err(|_| cache_error())?;
        let mut jobs = Vec::new();
        for (&day, upload) in &uploads {
            let key = (self.config.device.id.clone(), day);
            let (attempts, sent) = self
                .cache
                .days
                .get(&key)
                .map_or((0, None), |row| (row.upload_attempts, row.sent.as_ref()));
            let expected = manifest.get(&key);
            // Acknowledgement belongs to the local contents and the specific server revision.
            let fingerprint = upload
                .fingerprint()
                .map_err(|_| anyhow::anyhow!("invalid local sync records"))?;
            let unchanged = expected
                .zip(sent)
                .is_some_and(|(entry, (previous, revision))| {
                    &fingerprint == previous && &entry.revision == revision
                });
            if unchanged && expected.is_some_and(|entry| entry.coverage.contains(upload.coverage)) {
                continue;
            }
            jobs.push((
                day != today,
                attempts,
                Reverse(day),
                key,
                unchanged,
                fingerprint,
            ));
        }
        let scanned_days = uploads
            .keys()
            .next()
            .copied()
            .zip(uploads.keys().next_back().copied());
        self.cache
            .update_upload_queue(
                &self.config.device.id,
                scanned_days,
                jobs.iter().map(|job| &job.3),
            )
            .map_err(|_| cache_error())?;
        jobs.sort_unstable();
        // 只剩一个上传机会时，按已持久化的尝试次数轮换，避免今天一直挤占历史日期。
        if !pass.permits(3 * DAY_TIMEOUT + STAGE_MARGIN) {
            jobs.sort_by_key(|job| (job.1, job.0, job.2));
        }
        let mut failure = None;
        for (_, _, Reverse(day), key, unchanged, fingerprint) in jobs.into_iter().take(UPLOAD_BATCH)
        {
            if !pass.permits(2 * DAY_TIMEOUT + STAGE_MARGIN) {
                break;
            }
            let Some(mut upload) = uploads.remove(&day) else {
                continue;
            };
            let prior = manifest.get(&key);
            let result = self
                .cache
                .attempt(&key, true)
                .map_err(|_| cache_error())
                .and_then(|()| {
                    upload.validate()?;
                    if unchanged {
                        upload.events.clear();
                        upload.quota_snapshots.clear();
                    }
                    self.put(&upload, prior, pass)
                })
                .and_then(|entry| {
                    self.cache
                        .save_sent(entry.clone(), fingerprint)
                        .map_err(|_| cache_error())?;
                    Ok(entry)
                });
            match result {
                Ok(entry) => {
                    manifest.insert(key, entry);
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }

        let mut downloads = Vec::new();
        for (key, entry) in &manifest {
            let row = self.cache.days.get(key);
            if row
                .and_then(|row| row.document.as_ref())
                .is_some_and(|doc| same_content(doc, entry))
            {
                continue;
            }
            downloads.push((
                row.map_or(0, |row| row.download_attempts),
                entry.day != today,
                Reverse(entry.day),
                key,
            ));
        }
        downloads.sort_unstable();
        for (_, _, _, key) in downloads.into_iter().take(DOWNLOAD_BATCH) {
            if !pass.permits(DAY_TIMEOUT) {
                break;
            }
            let entry = &manifest[key];
            let result = self
                .cache
                .attempt(key, false)
                .map_err(|_| cache_error())
                .and_then(|()| self.document(entry, pass))
                .and_then(|(document, bytes)| {
                    self.cache
                        .save_document(document, entry, &bytes)
                        .map_err(|_| {
                            anyhow::anyhow!(
                                "sync document differs from manifest or could not be cached"
                            )
                        })
                });
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        if !(pass.interrupted)() {
            self.cache.mark_success(now).map_err(|_| cache_error())?;
        }
        Ok(())
    }

    fn manifest(&self, from: NaiveDate, pass: &Pass) -> Result<BTreeMap<DayKey, Entry>> {
        let bytes = self.request(
            manifest_request(&self.client, &self.base_url, from),
            MANIFEST_TIMEOUT,
            pass,
        )?;
        manifest_entries(&bytes, from, &self.config.device)
    }

    fn put(&self, upload: &Upload, prior: Option<&Entry>, pass: &Pass) -> Result<Entry> {
        let url = self.day_endpoint(&upload.device.id, upload.day);
        let bytes = serde_json::to_vec(upload)
            .map_err(|_| anyhow::anyhow!("invalid local sync records"))?;
        ensure!(bytes.len() <= MAX_BYTES, "sync day exceeds size limit");
        let response = self.request(
            self.client
                .put(url)
                .header(CONTENT_TYPE, "application/json")
                .body(bytes),
            DAY_TIMEOUT,
            pass,
        )?;
        let response: PutResponse =
            serde_json::from_slice(&response).map_err(|_| invalid_response())?;
        let entry = response.entry;
        entry.validate().map_err(|_| invalid_response())?;
        ensure!(
            response.protocol_version == 1
                && entry.device == upload.device
                && entry.day == upload.day
                && entry.coverage.contains(upload.coverage)
                && entry.event_count >= upload.events.len()
                && entry.quota_count >= upload.quota_snapshots.len()
                && prior.is_none_or(|prior| {
                    entry.coverage.contains(prior.coverage)
                        && entry.event_count >= prior.event_count
                        && entry.quota_count >= prior.quota_count
                }),
            "invalid sync upload acknowledgement"
        );
        Ok(entry)
    }

    fn document(&self, entry: &Entry, pass: &Pass) -> Result<(DayDocument, Vec<u8>)> {
        let url = self.day_endpoint(&entry.device.id, entry.day);
        let bytes = self.request(self.client.get(url), DAY_TIMEOUT, pass)?;
        let document = DayDocument::decode(&bytes).map_err(|_| invalid_response())?;
        ensure!(
            same_content(&document, entry),
            "sync document changed during download"
        );
        Ok((document, bytes))
    }

    fn request(&self, request: RequestBuilder, timeout: Duration, pass: &Pass) -> Result<Vec<u8>> {
        // 序列化大日文件或系统休眠可能吃掉入队时的余量，发送前再次确认。
        ensure!(pass.permits(timeout), "sync transfer budget elapsed");
        read_response(request, &self.authorization, timeout, MAX_BYTES).map_err(|error| {
            let message = match error {
                RequestFailure::Timeout => "sync request timed out",
                RequestFailure::BodyTimeout | RequestFailure::BodyRead => {
                    "could not read sync response"
                }
                RequestFailure::Network => "sync server unavailable",
                RequestFailure::Size => "sync response exceeds size limit",
                RequestFailure::Status(status) => match status {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        "sync authentication failed"
                    }
                    StatusCode::CONFLICT => "sync records or scan ranges conflict",
                    StatusCode::PAYLOAD_TOO_LARGE => "sync day exceeds server limit",
                    status if status.is_redirection() => "sync server redirected the request",
                    status if status.is_server_error() => "sync server unavailable",
                    _ => "sync server rejected the request",
                },
            };
            anyhow::anyhow!(message)
        })
    }

    fn day_endpoint(&self, id: &str, day: NaiveDate) -> Url {
        endpoint(
            &self.base_url,
            &["v1", "devices", id, "days", &day.to_string()],
        )
    }
}

/// Read the manifest without opening an engine or a sync cache.
pub fn probe_sync_connection(config: &SyncConfig, token: &str) -> Result<(), &'static str> {
    let base_url = canonical_url(&config.server_url).map_err(|_| "同步服务器地址无效。")?;
    let authorization = authorization_header(token).ok_or("同步令牌无效。")?;
    let client = http_client().map_err(|_| "无法初始化同步连接。")?;
    let day = Utc::now().date_naive();
    let response = read_response(
        manifest_request(&client, &base_url, day),
        &authorization,
        MANIFEST_TIMEOUT,
        CONNECTION_TEST_BYTES,
    )
    .map_err(|error| match error {
        RequestFailure::Timeout | RequestFailure::BodyTimeout => "连接同步服务器超时。",
        RequestFailure::Network => "无法连接同步服务器，请检查地址和网络。",
        RequestFailure::BodyRead => "无法读取同步服务器响应。",
        RequestFailure::Size => "同步服务器响应超过大小限制。",
        RequestFailure::Status(status) => match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "认证失败，请检查同步令牌。",
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
                "未找到同步接口，请检查服务器地址和路径。"
            }
            status if status.is_redirection() => "同步服务器返回了重定向，请填写实际同步地址。",
            status if status.is_server_error() => "同步服务器暂不可用。",
            _ => "同步服务器拒绝了连接测试，请检查地址和路径。",
        },
    })?;
    manifest_entries(&response, day, &config.device)
        .map(|_| ())
        .map_err(|_| "响应不符合设备同步协议，请检查服务器地址和路径。")
}

fn authorization_header(token: &str) -> Option<HeaderValue> {
    if token.is_empty() || !token.bytes().all(|byte| (0x21..=0x7E).contains(&byte)) {
        return None;
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    header.set_sensitive(true);
    Some(header)
}

fn http_client() -> reqwest::Result<Client> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(MANIFEST_TIMEOUT)
        .timeout(DAY_TIMEOUT)
        .no_proxy()
        .resolve_to_addrs(
            "localhost",
            &[
                ([127, 0, 0, 1], 0).into(),
                (std::net::Ipv6Addr::LOCALHOST, 0).into(),
            ],
        )
        .build()
}

enum RequestFailure {
    Timeout,
    Network,
    Status(StatusCode),
    BodyTimeout,
    BodyRead,
    Size,
}

fn read_response(
    request: RequestBuilder,
    authorization: &HeaderValue,
    timeout: Duration,
    byte_limit: usize,
) -> Result<Vec<u8>, RequestFailure> {
    let response = request
        .header(AUTHORIZATION, authorization.clone())
        .timeout(timeout)
        .send()
        .map_err(|error| {
            if error.is_timeout() {
                RequestFailure::Timeout
            } else {
                RequestFailure::Network
            }
        })?;
    if response.status() != StatusCode::OK {
        return Err(RequestFailure::Status(response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > byte_limit as u64)
    {
        return Err(RequestFailure::Size);
    }
    let mut bytes = Vec::new();
    response
        .take((byte_limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut
                || error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<reqwest::Error>())
                    .is_some_and(reqwest::Error::is_timeout)
            {
                RequestFailure::BodyTimeout
            } else {
                RequestFailure::BodyRead
            }
        })?;
    if bytes.len() > byte_limit {
        return Err(RequestFailure::Size);
    }
    Ok(bytes)
}

fn endpoint(base_url: &Url, path: &[&str]) -> Url {
    let mut url = base_url.clone();
    url.path_segments_mut()
        .expect("validated server URL has path segments")
        .pop_if_empty()
        .extend(path.iter().copied());
    url
}

fn manifest_request(client: &Client, base_url: &Url, from: NaiveDate) -> RequestBuilder {
    client
        .get(endpoint(base_url, &["v1", "manifest"]))
        .query(&[("from", from.to_string())])
}

fn manifest_entries(
    bytes: &[u8],
    from: NaiveDate,
    device: &SyncDevice,
) -> Result<BTreeMap<DayKey, Entry>> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| invalid_response())?;
    ensure!(manifest.protocol_version == 1, "unsupported sync protocol");
    let mut entries = BTreeMap::new();
    let mut identities = HashMap::new();
    identities.insert(device.id.clone(), device.platform);
    for entry in manifest.entries {
        entry.validate().map_err(|_| invalid_response())?;
        let platform = identities
            .entry(entry.device.id.clone())
            .or_insert(entry.device.platform);
        ensure!(
            entry.day >= from && *platform == entry.device.platform,
            "invalid sync manifest identity"
        );
        ensure!(
            entries.insert(entry.key(), entry).is_none(),
            "duplicate sync manifest day"
        );
    }
    Ok(entries)
}

fn invalid_response() -> anyhow::Error {
    anyhow::anyhow!("invalid sync server response")
}

fn cache_error() -> anyhow::Error {
    anyhow::anyhow!("could not update sync cache")
}
