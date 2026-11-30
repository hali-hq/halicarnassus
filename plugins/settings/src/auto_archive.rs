//! Auto-archive's delays, as Settings → Sessions and Settings → Projects
//! offer and show them.

/// The delays offered as chips, in hours.
pub(crate) const PRESETS: &[u32] = &[12, 24, 3 * 24, 7 * 24, 14 * 24, 30 * 24];

/// The longest delay the host takes: a year, as `MAX_AUTO_ARCHIVE_HOURS`
/// in `src/settings.rs` (`set-auto-archive` refuses more).
const MAX_HOURS: u32 = 24 * 365;

/// `hours` as a person says it: "12 hours", "1 day", "3 days", "2 weeks".
pub(crate) fn label(hours: u32) -> String {
    let unit = |n: u32, one: &str, many: &str| {
        if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
    };
    if hours.is_multiple_of(7 * 24) {
        unit(hours / (7 * 24), "week", "weeks")
    } else if hours.is_multiple_of(24) {
        unit(hours / 24, "day", "days")
    } else {
        unit(hours, "hour", "hours")
    }
}

/// `hours` for the custom field, in its unit (days) when it's whole days,
/// else with an `h`.
pub(crate) fn field_text(hours: u32) -> String {
    if hours.is_multiple_of(24) { (hours / 24).to_string() } else { format!("{hours}h") }
}

/// What's typed in the custom field, in hours: a number of days, or a
/// number with `h`, `d` or `w` after it. `None` if it isn't one of those,
/// or is out of range.
pub(crate) fn parse(typed: &str) -> Option<u32> {
    let typed = typed.trim().to_ascii_lowercase();
    let (number, per) = if let Some(n) = typed.strip_suffix('h') {
        (n, 1)
    } else if let Some(n) = typed.strip_suffix('d') {
        (n, 24)
    } else if let Some(n) = typed.strip_suffix('w') {
        (n, 7 * 24)
    } else {
        (typed.as_str(), 24)
    };
    let hours = number.trim().parse::<u32>().ok()?.checked_mul(per)?;
    (1..=MAX_HOURS).contains(&hours).then_some(hours)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_read_naturally() {
        assert_eq!(label(1), "1 hour");
        assert_eq!(label(12), "12 hours");
        assert_eq!(label(24), "1 day");
        assert_eq!(label(36), "36 hours");
        assert_eq!(label(72), "3 days");
        assert_eq!(label(168), "1 week");
        assert_eq!(label(336), "2 weeks");
        assert_eq!(label(28 * 24), "4 weeks");
        assert_eq!(label(30 * 24), "30 days");
    }

    #[test]
    fn typed_delays_take_a_unit_or_mean_days() {
        assert_eq!(parse("3"), Some(72));
        assert_eq!(parse(" 12h "), Some(12));
        assert_eq!(parse("2D"), Some(48));
        assert_eq!(parse("2 w"), Some(336));
        assert_eq!(parse("0"), None);
        assert_eq!(parse("1.5"), None);
        assert_eq!(parse("400"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("h"), None);
        assert_eq!(parse("99999999w"), None);
    }

    #[test]
    fn the_field_shows_what_parses_back() {
        for hours in [1, 12, 24, 36, 168, 720] {
            assert_eq!(parse(&field_text(hours)), Some(hours));
        }
    }
}
