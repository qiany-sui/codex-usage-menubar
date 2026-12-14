use crate::model::{
    CycleUsageDay, ModelTokenUsage, QuotaCycle, Timestamp, TokenBreakdown, TokenReading, UsageDay,
    UsageSnapshot,
};
use chrono::NaiveDate;
use serde::{Serialize, Serializer};

// 账号额度在合计中只发一次，设备下钻只需要 Token、模型和对应时段。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Day<'a> {
    day: NaiveDate,
    local_usage: TokenBreakdown,
    displayed_tokens: i64,
    reading: TokenReading,
    model_usage: Option<&'a [ModelTokenUsage]>,
}

impl<'a> From<&'a UsageDay> for Day<'a> {
    fn from(day: &'a UsageDay) -> Self {
        Self {
            day: day.day,
            local_usage: day.local_usage,
            displayed_tokens: day.displayed_tokens,
            reading: day.reading,
            model_usage: day.model_usage.as_deref(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    day: NaiveDate,
    starts_at: Timestamp,
    ends_at: Timestamp,
    displayed_tokens: i64,
    reading: TokenReading,
}

impl From<&CycleUsageDay> for Segment {
    fn from(day: &CycleUsageDay) -> Self {
        Self {
            day: day.day,
            starts_at: day.starts_at,
            ends_at: day.ends_at,
            displayed_tokens: day.displayed_tokens,
            reading: day.reading,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cycle {
    starts_at: Timestamp,
    ends_at: Timestamp,
    boundary_is_estimated: bool,
    usage: TokenBreakdown,
    displayed_tokens: i64,
    reading: TokenReading,
    daily_usage: Vec<Segment>,
}

impl From<&QuotaCycle> for Cycle {
    fn from(cycle: &QuotaCycle) -> Self {
        Self {
            starts_at: cycle.starts_at,
            ends_at: cycle.ends_at,
            usage: cycle.usage,
            boundary_is_estimated: cycle.boundary_is_estimated,
            displayed_tokens: cycle.displayed_tokens,
            reading: cycle.reading,
            daily_usage: cycle
                .daily_usage
                .iter()
                .flatten()
                .map(Segment::from)
                .collect(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceSnapshot<'a> {
    today: Day<'a>,
    recent_days: Vec<Day<'a>>,
    current_cycle: Option<Cycle>,
    cycle_history: Vec<Cycle>,
}

pub(super) fn serialize<S: Serializer>(
    snapshot: &UsageSnapshot,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    DeviceSnapshot {
        today: (&snapshot.today).into(),
        recent_days: snapshot
            .recent_days
            .iter()
            .filter(|day| day.day != snapshot.today.day)
            .map(Day::from)
            .collect(),
        current_cycle: snapshot.current_cycle.as_ref().map(Cycle::from),
        cycle_history: snapshot.cycle_history.iter().map(Cycle::from).collect(),
    }
    .serialize(serializer)
}
