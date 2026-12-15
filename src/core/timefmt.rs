//! Human-readable relative times, shared by the dashboard and the command
//! line so they never drift apart.

use chrono::{DateTime, Local, Utc};

/// Compact "time left" for a table cell: `2h 05m`, `47m`, `38s`, `expired`.
pub fn time_left(target: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(target) = target else {
        return "—".to_string();
    };
    let seconds = (target - now).num_seconds();
    if (target - now).num_milliseconds() <= 0 {
        return "expired".to_string();
    }
    let (hours, minutes, seconds) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

/// Prose form for a sentence: `9m 42s`, `1h 3m`.
pub fn countdown(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (target - now).num_seconds().max(0);
    let (hours, minutes, seconds) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// Local wall-clock time, for showing when a session actually ends.
pub fn clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%d %b %H:%M").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn time_left_is_compact_and_spells_out_hours() {
        let left = |seconds: i64| time_left(Some(now() + Duration::seconds(seconds)), now());
        assert_eq!(left(3600), "1h 00m");
        assert_eq!(left(2 * 3600 + 5 * 60), "2h 05m");
        assert_eq!(left(47 * 60 + 59), "47m");
        assert_eq!(left(38), "38s");
        assert_eq!(left(0), "expired");
        assert_eq!(left(-5), "expired");
        assert_eq!(time_left(None, now()), "—");
    }

    #[test]
    fn countdown_reads_as_prose() {
        let left = |seconds: i64| countdown(now() + Duration::seconds(seconds), now());
        assert_eq!(left(3600 + 3 * 60), "1h 3m");
        assert_eq!(left(9 * 60 + 2), "9m 02s");
        assert_eq!(left(7), "7s");
        assert_eq!(left(-1), "0s");
    }
}
