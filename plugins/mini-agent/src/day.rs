//! Local calendar days: the mini-agent keeps one conversation per day,
//! split at local midnight.

const DAY_SECS: i64 = 86_400;
const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// Days since 1970-01-01 in local time, for `now` (unix seconds) and the
/// local zone's offset from UTC (seconds).
pub fn local_day(now: u64, utc_offset: i32) -> i64 {
    (i64::try_from(now).unwrap_or(i64::MAX) + i64::from(utc_offset)).div_euclid(DAY_SECS)
}

/// (year, month 1–12, day 1–31) of a day number (Howard Hinnant's
/// `civil_from_days`).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    // 1–31 and 1–12 by construction.
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The day's key, as stored: "2026-11-24".
pub fn key(days: i64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A key back to its day number, if it is one.
pub fn parse(key: &str) -> Option<i64> {
    let mut parts = key.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Hinnant's `days_from_civil`.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// "Tue 24 Nov".
pub fn short(days: i64) -> String {
    let (_, m, d) = civil(days);
    // 1970-01-01 was a Thursday.
    let weekday = WEEKDAYS.get(usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0));
    let month = MONTHS.get(usize::try_from(m).unwrap_or(1).saturating_sub(1));
    format!("{} {d} {}", weekday.unwrap_or(&""), month.unwrap_or(&""))
}

/// How the sidebar names a day: "Today", "Yesterday", else [`short`].
pub fn label(days: i64, today: i64) -> String {
    match today - days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => short(days),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_round_trip_through_keys() {
        for days in [-1, 0, 59, 60, 365, 11_016, 20_416, 20_781] {
            assert_eq!(parse(&key(days)), Some(days), "{}", key(days));
        }
        assert_eq!(key(0), "1970-01-01");
        assert_eq!(key(20_781), "2026-11-24");
        assert_eq!(parse("2026-13-01"), None);
        assert_eq!(parse("today"), None);
    }

    #[test]
    fn the_day_turns_at_local_midnight() {
        // 2026-11-24 23:30 UTC: still the 24th in London, the 25th in Tokyo,
        // and the 24th in New York (18:30).
        let now = 1_795_563_000;
        assert_eq!(key(local_day(now, 0)), "2026-11-24");
        assert_eq!(key(local_day(now, 9 * 3600)), "2026-11-25");
        assert_eq!(key(local_day(now, -5 * 3600)), "2026-11-24");
    }

    #[test]
    fn labels_name_recent_days() {
        let today = parse("2026-11-24").unwrap();
        assert_eq!(label(today, today), "Today");
        assert_eq!(label(today - 1, today), "Yesterday");
        assert_eq!(label(today - 2, today), "Sun 22 Nov");
    }
}
