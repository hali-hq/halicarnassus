//! Times in the transcript, in local time: short beside a message or a
//! turn's end, in full on hover.

use hal_sdk::host;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// A moment in local time.
struct Local {
    /// Days since 1970-01-01.
    days: i64,
    year: i64,
    month: u32,
    day: u32,
    hour: i64,
    minute: i64,
}

impl Local {
    fn of(secs: u64, offset: i64) -> Self {
        let local = i64::try_from(secs)
            .unwrap_or(i64::MAX)
            .saturating_add(offset);
        let days = local.div_euclid(86_400);
        let rem = local.rem_euclid(86_400);
        let (year, month, day) = civil(days);
        Local {
            days,
            year,
            month,
            day,
            hour: rem / 3600,
            minute: rem % 3600 / 60,
        }
    }

    fn clock(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    fn month(&self) -> &'static str {
        MONTHS[(self.month - 1) as usize]
    }

    fn weekday(&self) -> &'static str {
        // 1970-01-01 was a Thursday. rem_euclid keeps it in 0..7.
        WEEKDAYS[(self.days + 4).rem_euclid(7) as usize]
    }
}

/// "14:32" today, "Yesterday 14:32", "Mon 14:32" this past week, "Nov 21,
/// 14:32" this year, else "Nov 21 2025, 14:32".
pub fn when(secs: u64, now: u64) -> String {
    when_at(secs, now, i64::from(host::utc_offset()))
}

/// "Sun, Nov 23 2026, 14:32".
pub fn full(secs: u64) -> String {
    let t = Local::of(secs, i64::from(host::utc_offset()));
    format!(
        "{}, {} {} {}, {}",
        t.weekday(),
        t.month(),
        t.day,
        t.year,
        t.clock()
    )
}

fn when_at(secs: u64, now: u64, offset: i64) -> String {
    let t = Local::of(secs, offset);
    let today = Local::of(now, offset);
    match today.days - t.days {
        0 => t.clock(),
        1 => format!("Yesterday {}", t.clock()),
        2..=6 => format!("{} {}", t.weekday(), t.clock()),
        _ if t.year == today.year => format!("{} {}, {}", t.month(), t.day, t.clock()),
        _ => format!("{} {} {}, {}", t.month(), t.day, t.year, t.clock()),
    }
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's algorithm;
/// the day (1..=31) and month (1..=12) fit a u32.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::when_at;

    // 2026-11-23 14:32:00 UTC, a Monday.
    const NOW: u64 = 1_795_444_320;

    #[test]
    fn short_forms() {
        assert_eq!(when_at(NOW - 60, NOW, 0), "14:31");
        assert_eq!(when_at(NOW - 86_400, NOW, 0), "Yesterday 14:32");
        assert_eq!(when_at(NOW - 3 * 86_400, NOW, 0), "Fri 14:32");
        assert_eq!(when_at(NOW - 30 * 86_400, NOW, 0), "Oct 24, 14:32");
        assert_eq!(when_at(NOW - 365 * 86_400, NOW, 0), "Nov 23 2025, 14:32");
    }

    #[test]
    fn local_midnight_decides_the_day() {
        // 14:32 UTC is 01:32 the next day at UTC+11; 23:00 UTC the day
        // before is 10:00 there, so it's yesterday.
        assert_eq!(
            when_at(NOW - 15 * 3600 - 32 * 60, NOW, 11 * 3600),
            "Yesterday 10:00"
        );
        assert_eq!(when_at(NOW, NOW, 11 * 3600), "01:32");
    }
}
