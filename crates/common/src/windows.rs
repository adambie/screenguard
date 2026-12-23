//! Allowed hours of one day as absolute spans: the weekly windows turned into
//! today's times, plus any extension a parent granted. Shared by the server and
//! the agent (offline), so both read them the same way.

use chrono::{Local, NaiveDate, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};

/// `[start, end)` in unix seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSpan {
    pub start: i64,
    pub end: i64,
}

/// Spans sorted, with overlapping and touching ones joined.
pub fn merge(spans: &[TimeSpan]) -> Vec<TimeSpan> {
    let mut sorted: Vec<TimeSpan> = spans.iter().copied().filter(|s| s.end > s.start).collect();
    sorted.sort_by_key(|s| s.start);
    let mut out: Vec<TimeSpan> = Vec::new();
    for s in sorted {
        match out.last_mut() {
            Some(last) if s.start <= last.end => last.end = last.end.max(s.end),
            _ => out.push(s),
        }
    }
    out
}

/// When the allowed stretch containing `now` ends; `None` if `now` is outside.
pub fn open_until(spans: &[TimeSpan], now: i64) -> Option<i64> {
    merge(spans).into_iter().find(|s| s.start <= now && now < s.end).map(|s| s.end)
}

/// The next stretch that starts after `now`.
pub fn upcoming(spans: &[TimeSpan], now: i64) -> Option<TimeSpan> {
    merge(spans).into_iter().find(|s| s.start > now)
}

/// A local wall-clock time of this computer as unix seconds. A time skipped by
/// a clock change counts as an hour later.
pub fn local_timestamp(date: NaiveDate, time: NaiveTime) -> i64 {
    let naive = date.and_time(time);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&(naive + chrono::Duration::hours(1))).earliest())
        .map_or_else(|| naive.and_utc().timestamp(), |t| t.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(start: i64, end: i64) -> TimeSpan {
        TimeSpan { start, end }
    }

    #[test]
    fn touching_and_overlapping_spans_are_one_stretch() {
        let spans = [s(300, 400), s(100, 200), s(200, 250), s(240, 260), s(500, 500)];
        assert_eq!(merge(&spans), vec![s(100, 260), s(300, 400)]);
        assert_eq!(open_until(&spans, 150), Some(260));
        assert_eq!(open_until(&spans, 100), Some(260));
        assert_eq!(open_until(&spans, 260), None);
        assert_eq!(upcoming(&spans, 260), Some(s(300, 400)));
        assert_eq!(upcoming(&spans, 300), None);
        assert_eq!(open_until(&[], 1), None);
    }
}
