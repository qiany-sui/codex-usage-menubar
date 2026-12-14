use crate::model::{QuotaSnapshot, Timestamp, TokenBreakdown};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

pub(super) enum Delta {
    Usage(TokenBreakdown),
    Skip,
    Invalid,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<&'a RawValue>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct PayloadType {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct TokenPayload<'a> {
    info: Option<TokenInfo>,
    #[serde(borrow)]
    rate_limits: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct TokenInfo {
    last_token_usage: Option<TokenCount>,
    total_token_usage: Option<TokenCount>,
}

#[derive(Deserialize)]
struct TokenCount {
    input_tokens: i64,
    cached_input_tokens: i64,
    output_tokens: i64,
    reasoning_output_tokens: Option<i64>,
}

impl TokenCount {
    fn validated(&self) -> Option<TokenBreakdown> {
        let usage = TokenBreakdown {
            input_tokens: self.input_tokens,
            cached_input_tokens: self.cached_input_tokens,
            output_tokens: self.output_tokens,
        };
        (usage.is_valid() && self.reasoning_output_tokens.unwrap_or(0) >= 0).then_some(usage)
    }
}

#[derive(Deserialize)]
struct LogQuota {
    limit_id: Option<String>,
    primary: Option<LogWindow>,
    secondary: Option<LogWindow>,
}

#[derive(Deserialize)]
struct LogWindow {
    used_percent: f64,
    window_minutes: i64,
    resets_at: i64,
}

impl LogQuota {
    fn snapshot(self, time: Timestamp) -> Option<QuotaSnapshot> {
        let window = [self.primary, self.secondary]
            .into_iter()
            .flatten()
            .filter(|window| {
                window.used_percent >= 0.0 && crate::model::is_weekly(window.window_minutes)
            })
            .min_by_key(|window| {
                (
                    (window.window_minutes - crate::model::WEEK_MINUTES).abs(),
                    window.resets_at,
                )
            })?;
        let resets_at = window.resets_at as Timestamp;
        let starts_at = resets_at - (window.window_minutes * 60) as Timestamp;
        if starts_at - time > crate::model::RESET_TOLERANCE_SECONDS || time > resets_at {
            return None;
        }
        Some(QuotaSnapshot {
            limit_id: self.limit_id.unwrap_or_else(|| "codex".to_string()),
            used_percent: window.used_percent,
            window_duration_minutes: window.window_minutes,
            starts_at,
            resets_at,
            fetched_at: time,
        })
    }
}

pub(super) enum Entry {
    Model(Option<String>),
    Token(TokenRecord),
    InvalidToken(Option<Timestamp>),
}

pub(super) fn parse(line: &[u8]) -> Option<Entry> {
    let envelope: Envelope<'_> = match serde_json::from_slice(line) {
        Ok(envelope) => envelope,
        Err(_) => {
            return line
                .windows(13)
                .any(|w| w == b"\"token_count\"")
                .then_some(Entry::InvalidToken(None));
        }
    };
    if !matches!(envelope.kind.as_deref(), Some("event_msg" | "turn_context")) {
        return None;
    }
    let payload = envelope.payload.map_or("null", RawValue::get);
    let routing: Option<PayloadType> = serde_json::from_str(payload).ok()?;
    match (
        envelope.kind.as_deref()?,
        routing.as_ref().and_then(|route| route.kind.as_deref()),
    ) {
        ("turn_context", _) => {
            #[derive(Deserialize)]
            struct Context {
                model: Option<String>,
            }
            let model = serde_json::from_str::<Context>(payload)
                .ok()
                .and_then(|value| value.model)
                .filter(|model| {
                    (1..=128).contains(&model.len())
                        && model
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
                });
            Some(Entry::Model(model))
        }
        (
            "event_msg",
            Some(
                "task_started" | "task_complete" | "turn_started" | "turn_completed"
                | "turn_aborted",
            ),
        ) => Some(Entry::Model(None)),
        ("event_msg", Some("token_count")) => {
            let time = envelope.timestamp.and_then(record_time);
            Some(
                time.and_then(|at| parse_token(at, payload))
                    .map_or(Entry::InvalidToken(time), Entry::Token),
            )
        }
        _ => None,
    }
}

fn record_time(timestamp: &RawValue) -> Option<Timestamp> {
    let timestamp: &str = serde_json::from_str(timestamp.get()).ok()?;
    let datetime = DateTime::parse_from_rfc3339(timestamp).ok()?;
    // ISO8601DateFormatter 保留到毫秒，去重签名必须沿用同一精度。
    Some(datetime.timestamp_millis() as Timestamp / 1000.0)
}

fn parse_token(occurred_at: Timestamp, payload: &str) -> Option<TokenRecord> {
    let payload: TokenPayload<'_> = serde_json::from_str(payload).ok()?;
    let (last, total) = match payload.info {
        Some(info) => (
            match info.last_token_usage {
                Some(value) => Some(value.validated()?),
                None => None,
            },
            match info.total_token_usage {
                Some(value) => Some(value.validated()?),
                None => None,
            },
        ),
        None => (None, None),
    };
    let quota = payload
        .rate_limits
        .and_then(|value| serde_json::from_str::<LogQuota>(value.get()).ok())
        .and_then(|value| value.snapshot(occurred_at));
    Some(TokenRecord {
        occurred_at,
        last,
        total,
        quota,
    })
}

pub(super) struct TokenRecord {
    pub(super) occurred_at: Timestamp,
    pub(super) last: Option<TokenBreakdown>,
    pub(super) total: Option<TokenBreakdown>,
    pub(super) quota: Option<QuotaSnapshot>,
}

impl TokenRecord {
    pub(super) fn ingest(
        &self,
        previous: &mut Option<TokenBreakdown>,
        inferred: &mut bool,
    ) -> Delta {
        let Some(total) = self.total else {
            let Some(last) = self.last else {
                return Delta::Skip;
            };
            // 单次值已经计入。下一次只有累计值时，须扣除这部分，跨游标也一样。
            *previous = Some(previous.unwrap_or_default().saturating_add(last));
            *inferred = true;
            return Delta::Usage(last);
        };
        let was_inferred = std::mem::take(inferred);
        let prior = previous.replace(total);
        if prior == Some(total) {
            return Delta::Skip;
        }
        if let Some(last) = self.last {
            return Delta::Usage(last);
        }
        let Some(prior) = prior else {
            return Delta::Usage(total);
        };
        if total.input_tokens < prior.input_tokens
            || total.cached_input_tokens < prior.cached_input_tokens
            || total.output_tokens < prior.output_tokens
        {
            // 两个真实累计值可以识别重置，推算值回退时无法确定哪些单次值已经包含在内。
            return if was_inferred {
                Delta::Invalid
            } else {
                Delta::Usage(total)
            };
        }
        let delta = TokenBreakdown {
            input_tokens: total.input_tokens - prior.input_tokens,
            cached_input_tokens: total.cached_input_tokens - prior.cached_input_tokens,
            output_tokens: total.output_tokens - prior.output_tokens,
        };
        if delta.is_valid() {
            Delta::Usage(delta)
        } else {
            Delta::Invalid
        }
    }

    pub(super) fn signature(&self) -> Vec<u8> {
        fn stable(usage: Option<TokenBreakdown>) -> String {
            match usage {
                None => "none".to_string(),
                Some(value) => format!(
                    "{},{},{}",
                    value.input_tokens, value.cached_input_tokens, value.output_tokens
                ),
            }
        }
        let variant = match (self.last, self.total) {
            (Some(_), Some(_)) => "last+total",
            (Some(_), None) => "last",
            (None, Some(_)) => "total",
            (None, None) => "none",
        };
        let milliseconds = (self.occurred_at * 1000.0).round() as i64;
        Sha256::digest(format!(
            "timestampMs={milliseconds}|schema={variant}|last={}|total={}",
            stable(self.last),
            stable(self.total),
        ))
        .to_vec()
    }
}
