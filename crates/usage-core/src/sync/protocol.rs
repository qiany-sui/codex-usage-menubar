use crate::model::{QuotaSnapshot, StoredUsageEvent, Timestamp, TokenBreakdown, local_day};
use anyhow::{Result, ensure};
use chrono::{DateTime, Datelike, NaiveDate, TimeZone};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::ser::{Formatter, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Write};
use uuid::Uuid;

pub(super) const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_RECORDS: usize = 50_000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
pub(super) const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncPlatform {
    Macos,
    Windows,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    pub platform: SyncPlatform,
}

impl SyncDevice {
    pub fn new(name: &str, platform: SyncPlatform) -> Result<Self> {
        let device = Self {
            id: Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            platform,
        };
        device.validate()?;
        Ok(device)
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            Uuid::parse_str(&self.id).is_ok_and(|id| id.to_string() == self.id)
                && self.name.trim() == self.name
                && text_length(&self.name, 64),
            "invalid sync device"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SyncConfig {
    pub server_url: String,
    pub device: SyncDevice,
}

impl SyncConfig {
    pub fn new(server_url: &str, mut device: SyncDevice) -> Result<Self> {
        device.name = device.name.trim().to_string();
        device.validate()?;
        let url = canonical_url(server_url)?;
        Ok(Self {
            server_url: url.to_string(),
            device,
        })
    }
}

pub(super) fn canonical_url(value: &str) -> Result<Url> {
    let value = value.trim();
    let url = Url::parse(value).map_err(|_| anyhow::anyhow!("invalid sync server URL"))?;
    // Url normalizes an empty username out of the authority.
    let authority = value
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .filter(|authority| !authority.is_empty() && !authority.contains('@'));
    let loopback = authority.is_some_and(|authority| {
        let host = if authority.starts_with('[') {
            authority
                .split_once(']')
                .map(|(host, _)| &authority[..=host.len()])
        } else {
            authority.split(':').next()
        };
        host.is_some_and(|host| {
            matches!(
                host.to_ascii_lowercase().as_str(),
                "127.0.0.1" | "localhost" | "[::1]"
            )
        })
    });
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.host_str().is_some()
            && authority.is_some()
            && !value.contains('\\')
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid sync server URL"
    );
    let canonical = url.as_str().trim_end_matches('/');
    Url::parse(canonical).map_err(|_| anyhow::anyhow!("invalid sync server URL"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Coverage {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl Coverage {
    fn validate(self, start: i64) -> Result<()> {
        ensure!(
            start <= self.from_ms && self.from_ms < self.to_ms && self.to_ms <= start + DAY_MS,
            "invalid sync day coverage"
        );
        Ok(())
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.from_ms <= other.from_ms && other.to_ms <= self.to_ms
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SyncEvent {
    pub id: String,
    pub occurred_at_ms: i64,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    #[serde(deserialize_with = "required_model")]
    pub model: Option<String>,
}

impl From<&StoredUsageEvent> for SyncEvent {
    fn from(event: &StoredUsageEvent) -> Self {
        Self {
            id: hex(&event.signature),
            occurred_at_ms: (event.occurred_at * 1000.0).round() as i64,
            input_tokens: event.usage.input_tokens,
            cached_input_tokens: event.usage.cached_input_tokens,
            output_tokens: event.usage.output_tokens,
            model: event.model.clone(),
        }
    }
}

impl SyncEvent {
    pub(super) fn stored(&self, timezone: &impl TimeZone) -> Option<StoredUsageEvent> {
        let occurred_at = self.occurred_at_ms as f64 / 1000.0;
        let signature = self
            .id
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let nibble = |byte| match byte {
                    b'0'..=b'9' => byte - b'0',
                    _ => byte - b'a' + 10,
                };
                nibble(pair[0]) * 16 + nibble(pair[1])
            })
            .collect();
        Some(StoredUsageEvent {
            signature,
            occurred_at,
            local_day: local_day(occurred_at, timezone)?,
            usage: self.tokens(),
            model: self.model.clone(),
        })
    }

    fn tokens(&self) -> TokenBreakdown {
        TokenBreakdown {
            input_tokens: self.input_tokens,
            cached_input_tokens: self.cached_input_tokens,
            output_tokens: self.output_tokens,
        }
    }

    fn validate(&self, start: i64) -> Result<()> {
        ensure!(
            valid_hash(&self.id)
                && (start..start + DAY_MS).contains(&self.occurred_at_ms)
                && self.tokens().is_valid()
                && self.input_tokens <= MAX_SAFE_INTEGER
                && self.output_tokens <= MAX_SAFE_INTEGER
                && self
                    .model
                    .as_ref()
                    .is_none_or(|model| text_length(model, 160)),
            "invalid sync usage event"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub protocol_version: i64,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PutResponse {
    pub protocol_version: i64,
    pub entry: Entry,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Entry {
    pub device: SyncDevice,
    #[serde(deserialize_with = "parse_day")]
    pub day: NaiveDate,
    pub revision: String,
    pub updated_at: i64,
    pub event_count: usize,
    pub quota_count: usize,
    pub coverage: Coverage,
}

pub(super) type DayKey = (String, NaiveDate);

impl Entry {
    pub fn key(&self) -> DayKey {
        (self.device.id.clone(), self.day)
    }

    pub fn validate(&self) -> Result<()> {
        self.device.validate()?;
        self.coverage.validate(day_start(self.day)?)?;
        ensure!(
            valid_hash(&self.revision)
                && (0..=MAX_SAFE_INTEGER).contains(&self.updated_at)
                && self.event_count <= MAX_RECORDS
                && self.quota_count <= MAX_RECORDS,
            "invalid sync manifest entry"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Upload {
    pub protocol_version: i64,
    pub device: SyncDevice,
    #[serde(deserialize_with = "parse_day")]
    pub day: NaiveDate,
    pub events: Vec<SyncEvent>,
    #[serde(deserialize_with = "strict_quotas")]
    pub quota_snapshots: Vec<QuotaSnapshot>,
    pub coverage: Coverage,
}

impl Upload {
    pub fn validate(&self) -> Result<()> {
        self.device.validate()?;
        let start = day_start(self.day)?;
        self.coverage.validate(start)?;
        ensure!(self.protocol_version == 1, "unsupported sync protocol");
        ensure!(
            self.events.len() <= MAX_RECORDS && self.quota_snapshots.len() <= MAX_RECORDS,
            "sync day exceeds record limit"
        );
        for event in &self.events {
            event.validate(start)?;
        }
        for quota in &self.quota_snapshots {
            ensure!(
                text_length(&quota.limit_id, 160)
                    && quota.used_percent.is_finite()
                    && quota.used_percent >= 0.0
                    && (1..=MAX_SAFE_INTEGER).contains(&quota.window_duration_minutes)
                    && quota.starts_at.is_finite()
                    && quota.resets_at.is_finite()
                    && quota.starts_at < quota.resets_at
                    && (start as f64 / 1000.0..(start + DAY_MS) as f64 / 1000.0)
                        .contains(&quota.fetched_at),
                "invalid sync quota observation"
            );
        }
        Ok(())
    }

    pub fn fingerprint(&self) -> Result<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Contents<'a> {
            device: &'a SyncDevice,
            events: &'a [SyncEvent],
            quota_snapshots: &'a [QuotaSnapshot],
        }
        let mut digest = Sha256::new();
        Contents {
            device: &self.device,
            events: &self.events,
            quota_snapshots: &self.quota_snapshots,
        }
        .serialize(&mut Serializer::with_formatter(&mut digest, EcmaNumbers))?;
        Ok(hex(&digest.finalize()))
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DayDocument {
    #[serde(flatten)]
    pub upload: Upload,
    pub revision: String,
    pub updated_at: i64,
}

impl DayDocument {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            revision: String,
            updated_at: i64,
            #[serde(flatten)]
            upload: Upload,
        }
        ensure!(bytes.len() <= MAX_BYTES, "sync document too large");
        let Wire {
            revision,
            updated_at,
            upload,
        } = serde_json::from_slice(bytes)?;
        let doc = Self {
            revision,
            updated_at,
            upload,
        };
        doc.upload.validate()?;
        doc.entry().validate()?;
        ensure!(
            doc.upload
                .events
                .windows(2)
                .all(|pair| pair[0].id < pair[1].id)
                && doc
                    .upload
                    .quota_snapshots
                    .windows(2)
                    .all(|pair| quota_order(&pair[0], &pair[1]).is_lt()),
            "invalid sync document order"
        );
        ensure!(
            doc.upload.fingerprint()? == doc.revision,
            "invalid sync document revision"
        );
        Ok(doc)
    }

    pub fn entry(&self) -> Entry {
        Entry {
            device: self.upload.device.clone(),
            day: self.upload.day,
            revision: self.revision.clone(),
            updated_at: self.updated_at,
            event_count: self.upload.events.len(),
            quota_count: self.upload.quota_snapshots.len(),
            coverage: self.upload.coverage,
        }
    }
}

struct EcmaNumbers;

impl Formatter for EcmaNumbers {
    // v1 uses JSON.stringify over schema-ordered fields; decimal spellings must match JavaScript.
    fn write_f64<W: Write + ?Sized>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(ryu_js::Buffer::new().format_finite(value).as_bytes())
    }
}

fn required_model<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(data)
}

fn strict_quotas<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> std::result::Result<Vec<QuotaSnapshot>, D::Error> {
    #[derive(Deserialize)]
    #[serde(
        remote = "QuotaSnapshot",
        rename_all = "camelCase",
        deny_unknown_fields
    )]
    struct WireQuota {
        limit_id: String,
        used_percent: f64,
        window_duration_minutes: i64,
        starts_at: Timestamp,
        resets_at: Timestamp,
        fetched_at: Timestamp,
    }
    #[derive(Deserialize)]
    struct Item(#[serde(with = "WireQuota")] QuotaSnapshot);
    Ok(Vec::<Item>::deserialize(data)?
        .into_iter()
        .map(|item| item.0)
        .collect())
}

pub(super) fn upload_days(
    local: &super::LocalUsageData,
    device: &SyncDevice,
) -> BTreeMap<NaiveDate, Upload> {
    let mut days = BTreeMap::new();
    if let Some(coverage) = local.coverage
        && let (Some(first), Some(last)) = (
            utc_day(coverage.from_ms),
            utc_day(coverage.to_ms.saturating_sub(1)),
        )
    {
        for day in first.iter_days().take_while(|day| *day <= last) {
            let Ok(start) = day_start(day) else { break };
            days.insert(
                day,
                Upload {
                    protocol_version: 1,
                    device: device.clone(),
                    day,
                    coverage: Coverage {
                        from_ms: start.max(coverage.from_ms),
                        to_ms: (start + DAY_MS).min(coverage.to_ms),
                    },
                    events: Vec::new(),
                    quota_snapshots: Vec::new(),
                },
            );
        }
        for event in &local.events {
            if event.occurred_at < coverage.from_ms as f64 / 1000.0 {
                continue;
            }
            let event = SyncEvent::from(event);
            if let Some(day) = utc_day(event.occurred_at_ms).and_then(|day| days.get_mut(&day)) {
                day.events.push(event);
            }
        }
        for quota in &local.quota_history {
            if quota.fetched_at < coverage.from_ms as f64 / 1000.0 {
                continue;
            }
            if let Some(day) = floor_millis(quota.fetched_at)
                .and_then(utc_day)
                .and_then(|day| days.get_mut(&day))
            {
                day.quota_snapshots.push(quota.clone());
            }
        }
        for upload in days.values_mut() {
            upload.events.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            upload.quota_snapshots.sort_unstable_by(quota_order);
        }
    }
    days
}

fn quota_order(a: &QuotaSnapshot, b: &QuotaSnapshot) -> std::cmp::Ordering {
    a.limit_id
        .encode_utf16()
        .cmp(b.limit_id.encode_utf16())
        .then_with(|| {
            a.fetched_at
                .partial_cmp(&b.fetched_at)
                .unwrap_or_else(|| a.fetched_at.total_cmp(&b.fetched_at))
        })
}

pub(super) fn utc_day(ms: i64) -> Option<NaiveDate> {
    Some(DateTime::from_timestamp_millis(ms)?.date_naive())
}

fn day_start(day: NaiveDate) -> Result<i64> {
    ensure!((0..=9999).contains(&day.year()), "invalid UTC day");
    Ok(day
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis())
}

fn parse_day<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> std::result::Result<NaiveDate, D::Error> {
    let raw = String::deserialize(data)?;
    let day = raw.parse::<NaiveDate>().map_err(serde::de::Error::custom)?;
    if raw.len() != 10 || day.to_string() != raw {
        return Err(serde::de::Error::custom("invalid UTC day"));
    }
    Ok(day)
}

pub(crate) fn ceil_millis(time: Timestamp) -> Option<i64> {
    safe_millis((time * 1000.0).ceil())
}

pub(crate) fn floor_millis(time: Timestamp) -> Option<i64> {
    safe_millis((time * 1000.0).floor())
}

fn safe_millis(value: f64) -> Option<i64> {
    (-MAX_SAFE_INTEGER as f64..=MAX_SAFE_INTEGER as f64)
        .contains(&value)
        .then_some(value as i64)
}

fn text_length(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.chars().count())
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        result.push(CHARS[(byte >> 4) as usize] as char);
        result.push(CHARS[(byte & 15) as usize] as char);
    }
    result
}
