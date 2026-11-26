//! When a schedule runs: 5-field cron expressions and the short forms people
//! type for the common ones ("every 15m", "weekdays 9:00"), and the next time
//! one comes up in local time.
//!
//! Times are unix seconds; `offset` is the local timezone's offset from UTC
//! in seconds (`host::utc_offset`). The host only tells the offset in force
//! now, so a daily 9:00 asked for across a daylight-saving change is an hour
//! off until the change has happened. The scheduler asks again each time it
//! wakes (at most every few minutes), which puts it right. Around a change
//! a time can still come up twice or not at all, unlike Vixie cron: a job in
//! the hour that repeats when clocks go back (`30 1 * * *`) runs twice that
//! night, and one in the hour skipped when they go forward is logged missed
//! and runs late.

/// A parsed cron expression: which minutes, hours, days of the month,
/// months and weekdays match, as bit sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    /// Bits 1–31.
    days: u32,
    /// Bits 1–12.
    months: u16,
    /// Bits 0–6, Sunday first.
    weekdays: u8,
    /// The day-of-month field was `*…`: only the weekday decides.
    any_day: bool,
    /// The weekday field was `*…`: only the day of the month decides.
    any_weekday: bool,
}

const MONTHS: [&str; 12] =
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
/// How far ahead to look for a match (a 29 February on a Monday can take
/// decades; nothing useful is further than this).
const SEARCH_DAYS: i64 = 366 * 30;

impl Cron {
    /// A 5-field expression: minute, hour, day of month, month, weekday. Each
    /// field takes `*`, numbers, `a-b` ranges, `/n` steps and comma lists;
    /// months and weekdays take names too (`jan`, `mon`), and 7 is Sunday.
    pub fn parse(expr: &str) -> Result<Cron, String> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return Err(format!(
                "A cron expression has 5 fields (minute hour day month weekday); \"{expr}\" has {}.",
                fields.len()
            ));
        };
        let weekdays = field(weekday, 0, 7, &WEEKDAYS, 0, "weekday")?;
        // 7 is Sunday too.
        let weekdays = (weekdays & 0x7f) | u64::from(weekdays & (1 << 7) != 0);
        Ok(Cron {
            minutes: field(minute, 0, 59, &[], 0, "minute")?,
            hours: narrow(field(hour, 0, 23, &[], 0, "hour")?),
            days: narrow(field(day, 1, 31, &[], 0, "day of the month")?),
            months: narrow(field(month, 1, 12, &MONTHS, 1, "month")?),
            weekdays: narrow(weekdays),
            any_day: day.starts_with('*'),
            any_weekday: weekday.starts_with('*'),
        })
    }

    fn day_matches(&self, day: u32, month: u32, weekday: u32) -> bool {
        if self.months & (1 << month) == 0 {
            return false;
        }
        let by_day = self.days & (1 << day) != 0;
        let by_weekday = self.weekdays & (1 << weekday) != 0;
        // As cron has it: with both restricted, either one will do.
        match (self.any_day, self.any_weekday) {
            (true, true) => true,
            (true, false) => by_weekday,
            (false, true) => by_day,
            (false, false) => by_day || by_weekday,
        }
    }

    /// The first time strictly after `after` that matches, in the timezone
    /// `offset` seconds from UTC. None if nothing matches for decades (a
    /// 30 February).
    pub fn next_after(&self, after: u64, offset: i32) -> Option<u64> {
        let local = i64::try_from(after).ok()? + i64::from(offset);
        // The next whole minute.
        let start = local.div_euclid(60) * 60 + 60;
        let first_day = start.div_euclid(86_400);
        let first_minute = start.rem_euclid(86_400) / 60;
        for day in first_day..first_day + SEARCH_DAYS {
            let (_, month, dom) = civil_from_days(day);
            if !self.day_matches(dom, month, weekday_of(day)) {
                continue;
            }
            let from = if day == first_day { first_minute } else { 0 };
            for hour in from / 60..24 {
                if self.hours & (1 << hour) == 0 {
                    continue;
                }
                let lowest = if hour == from / 60 { from % 60 } else { 0 };
                if let Some(minute) = (lowest..60).find(|m| self.minutes & (1 << m) != 0) {
                    let at = day * 86_400 + hour * 3600 + minute * 60 - i64::from(offset);
                    return u64::try_from(at).ok();
                }
            }
        }
        None
    }
}

/// A field's bit set. `base` is the value bit 0 stands for in `names`
/// (months start at 1).
fn field(
    text: &str,
    min: u32,
    max: u32,
    names: &[&str],
    base: u32,
    what: &str,
) -> Result<u64, String> {
    let bad = |why: &str| format!("Bad {what} \"{text}\": {why}.");
    let value = |s: &str| -> Result<u32, String> {
        let s = s.to_ascii_lowercase();
        if let Some(ix) = names.iter().position(|n| s.starts_with(n) && s.len() >= 3) {
            return Ok(u32::try_from(ix).unwrap_or(0) + base);
        }
        let n: u32 = s.parse().map_err(|_| bad(&format!("\"{s}\" isn't a number")))?;
        if n < min || n > max {
            return Err(bad(&format!("{n} is outside {min}–{max}")));
        }
        Ok(n)
    };
    let mut bits = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step.parse().map_err(|_| bad("the step isn't a number"))?;
                if step == 0 {
                    return Err(bad("a step of 0"));
                }
                (range, step)
            }
            None => (part, 1),
        };
        let (lo, hi) = match range {
            "*" => (min, max),
            _ => match range.split_once('-') {
                Some((a, b)) => (value(a)?, value(b)?),
                // `5/15` means 5, 20, 35, 50: from 5 to the end.
                None if part.contains('/') => (value(range)?, max),
                None => {
                    let v = value(range)?;
                    (v, v)
                }
            },
        };
        if lo > hi {
            return Err(bad(&format!("{lo}–{hi} runs backwards")));
        }
        for v in (lo..=hi).step_by(step as usize) {
            bits |= 1 << v;
        }
    }
    if bits == 0 {
        return Err(bad("it matches nothing"));
    }
    Ok(bits)
}

/// Bits that fit (values are range-checked before they're set).
fn narrow<T: TryFrom<u64> + Default>(bits: u64) -> T {
    T::try_from(bits).unwrap_or_default()
}

/// 0 is Sunday. Day 0 (1 January 1970) was a Thursday.
fn weekday_of(day: i64) -> u32 {
    u32::try_from((day + 4).rem_euclid(7)).unwrap_or(0)
}

/// (year, month 1–12, day 1–31) of a day counted from 1970-01-01, after
/// Howard Hinnant's `civil_from_days`.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Days from 1970-01-01 to a date (the inverse of [`civil_from_days`]).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// When a schedule runs: on a cron, or once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Every(Cron),
    /// Once, at this local date and time: seconds from 1970-01-01 00:00 in
    /// local time, not UTC, so it stays at 9:00 across a daylight-saving
    /// change.
    Once(i64),
}

impl When {
    /// The first time strictly after `after` that it comes up (see
    /// [`Cron::next_after`]).
    pub fn next_after(&self, after: u64, offset: i32) -> Option<u64> {
        match self {
            When::Every(cron) => cron.next_after(after, offset),
            When::Once(local) => {
                let at = u64::try_from(local - i64::from(offset)).ok()?;
                (at > after).then_some(at)
            }
        }
    }

    /// The times it came up after `after`, up to and including `until`: how
    /// many (no more than `cap`), and the last.
    pub fn between(&self, after: u64, until: u64, offset: i32, cap: u32) -> (u32, Option<u64>) {
        let (mut count, mut last, mut at) = (0, None, after);
        while count < cap {
            match self.next_after(at, offset) {
                Some(next) if next <= until => {
                    count += 1;
                    last = Some(next);
                    at = next;
                }
                _ => break,
            }
        }
        (count, last)
    }

    pub fn is_once(&self) -> bool {
        matches!(self, When::Once(_))
    }

    /// How to keep `text` (what was typed for it): a one-off with its year
    /// written in (`on 2027-01-20 09:00`), so "jan 20" doesn't move to the
    /// next year once it's past; anything else as typed.
    pub fn canonical(&self, text: &str) -> String {
        match self {
            When::Every(_) => text.trim().to_owned(),
            When::Once(local) => {
                let (y, m, d) = civil_from_days(local.div_euclid(86_400));
                let secs = local.rem_euclid(86_400);
                format!("on {y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
            }
        }
    }
}

/// What the user typed for when it runs: a short form, a date, or a cron
/// expression. `now` and `offset` place a date given without its year: the
/// next one to come.
///
/// Short forms (case doesn't matter, "at" and "on" are optional):
/// - `every 15m`, `every 15 minutes`, `every 2h`, `every 2 hours`
/// - `hourly`
/// - `daily 9:00`, `every day at 9:00`
/// - `weekdays 9:00`, `weekends 10:30`
/// - `mon 9:00`, `mon,wed,fri 18:30`, `monday 7:15`
///
/// Once: `on 2027-01-20 9:00`, `jan 20 9:00`, `20 january 9:00`,
/// `jan 20 2027 9:00`, `20th jan at 9:00`; or after a while from `now`:
/// `in 30m`, `in 2 hours`, `in 1h 30m`, `in 3 days`.
///
/// A cron expression that never comes up (`0 0 30 feb *`) is refused, so a
/// schedule can't be saved that silently never runs. A one-off in the past
/// parses (one that has run is kept), and saving checks it's still to come.
pub fn parse_when(text: &str, now: u64, offset: i32) -> Result<When, String> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err("Say when it runs: \"every 30m\", \"weekdays 9:00\", \"jan 20 9:00\" or a \
                    cron expression."
            .into());
    }
    let words: Vec<&str> = lower.split_whitespace().filter(|w| *w != "at" && *w != "on").collect();
    if let Some(once) = read_once(&words, now, offset)? {
        return Ok(When::Once(once));
    }
    let cron = read_cron(&lower, &words, text)?;
    // Any date comes up within the years `next_after` searches (29 February
    // included), so from any start will do.
    if cron.next_after(0, 0).is_none() {
        return Err(format!("\"{}\" never comes up.", text.trim()));
    }
    Ok(When::Every(cron))
}

const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// A month by name: `jan`, `january`, `sept` (1–12).
fn month_of(word: &str) -> Option<u32> {
    let word = word.trim_end_matches([',', '.']);
    let ix = MONTH_NAMES.iter().position(|name| word.len() >= 3 && name.starts_with(word))?;
    u32::try_from(ix + 1).ok()
}

/// A day of the month: `20`, `20th`, `1st,`.
fn day_of(word: &str) -> Option<u32> {
    let word = word.trim_end_matches([',', '.']);
    let digits = ["st", "nd", "rd", "th"].iter().find_map(|s| word.strip_suffix(s)).unwrap_or(word);
    digits.parse().ok().filter(|d| (1..=31).contains(d))
}

/// `YYYY-MM-DD`.
fn iso_date(word: &str) -> Option<(i64, u32, u32)> {
    let mut parts = word.splitn(3, '-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if y.len() != 4 {
        return None;
    }
    let (y, m, d) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    // Month 13 or day 40 isn't a date (30 February is caught later).
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

/// `9:00` as (hour, minute), 24-hour.
fn clock(time: &str) -> Result<(u32, u32), String> {
    let bad = || format!("\"{time}\" isn't a time like 9:00 (24-hour).");
    let (h, m) = time.split_once(':').ok_or_else(bad)?;
    match (h.parse(), m.parse()) {
        (Ok(h), Ok(m)) if h < 24 && m < 60 => Ok((h, m)),
        _ => Err(bad()),
    }
}

/// A one-off date and time, as local seconds (see [`When::Once`]); None if
/// `words` aren't a date.
fn read_once(words: &[&str], now: u64, offset: i32) -> Result<Option<i64>, String> {
    if let ["in", amount @ ..] = words {
        let secs =
            i64::try_from(duration(amount)?).map_err(|_| "That's too far off.".to_owned())?;
        let now_local = i64::try_from(now).unwrap_or(0) + i64::from(offset);
        // Up to the whole minute: it's kept as a time of day (09:45).
        let at = (now_local + secs + 59).div_euclid(60) * 60;
        return Ok(Some(at));
    }
    // Split off the time, if the last word is one.
    let (time, date) = match words.split_last() {
        Some((last, rest)) if last.contains(':') => (Some(*last), rest),
        _ => (None, words),
    };
    // (year if given, month, day)
    let parsed = match date {
        [iso] => iso_date(iso).map(|(y, m, d)| (Some(y), m, d)),
        [a, b] => match (month_of(a), day_of(b), day_of(a), month_of(b)) {
            (Some(m), Some(d), ..) | (_, _, Some(d), Some(m)) => Some((None, m, d)),
            _ => None,
        },
        [a, b, year] if year.len() == 4 => {
            let year = year.trim_end_matches(',').parse().ok();
            match (month_of(a), day_of(b), day_of(a), month_of(b)) {
                (Some(m), Some(d), ..) | (_, _, Some(d), Some(m)) => year.map(|y| (Some(y), m, d)),
                _ => None,
            }
        }
        _ => None,
    };
    let Some((year, month, day)) = parsed else { return Ok(None) };
    let Some(time) = time else {
        return Err("Say what time on that day, like \"jan 20 9:00\".".into());
    };
    let (h, m) = clock(time)?;
    let at = |year: i64| -> Option<i64> {
        let days = days_from_civil(year, month, day);
        // 30 February and the like don't round-trip.
        (civil_from_days(days) == (year, month, day))
            .then(|| days * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60)
    };
    let name = capitalized(MONTH_NAMES[(month - 1) as usize]);
    match year {
        Some(year) => at(year).map(Some).ok_or_else(|| format!("There's no {day} {name} {year}.")),
        None => {
            // The next one to come: this year's, or a later one (29 February).
            let now_local = i64::try_from(now).unwrap_or(0) + i64::from(offset);
            let (this_year, ..) = civil_from_days(now_local.div_euclid(86_400));
            // Within the last day (this year's, or last year's just after New
            // Year) is a slip, not next year's.
            let just_passed = [this_year, this_year - 1]
                .into_iter()
                .filter_map(at)
                .any(|t| t <= now_local && now_local - t < 86_400);
            if just_passed {
                return Err(format!(
                    "{day} {name} {h}:{m:02} has just passed. Give the year to mean next year's."
                ));
            }
            (this_year..this_year + 9)
                .filter_map(at)
                .find(|local| *local > now_local)
                .map(Some)
                .ok_or_else(|| format!("There's no {day} {name}."))
        }
    }
}

/// The furthest `in …` reaches.
const MAX_IN_SECS: u64 = 10 * 366 * 86_400;

/// `30m`, `30 minutes`, `1h 30m`, `1 hour and 30 minutes`, `2 days`,
/// `1 week`, in seconds.
fn duration(words: &[&str]) -> Result<u64, String> {
    let bad = || {
        format!(
            "\"in {}\" isn't an amount of time like \"in 30 minutes\", \"in 2h\" or \"in 1h 30m\".",
            words.join(" ")
        )
    };
    let mut total: u64 = 0;
    let mut pending: Option<u64> = None;
    for word in words.iter().filter(|w| **w != "and") {
        let split = word.find(|c: char| !c.is_ascii_digit()).unwrap_or(word.len());
        let (digits, unit) = word.split_at(split);
        let n = match (digits, pending.take()) {
            ("", Some(n)) => n,
            (digits, None) if !digits.is_empty() => digits.parse().map_err(|_| bad())?,
            // No number, or two in a row.
            _ => return Err(bad()),
        };
        if unit.is_empty() {
            // `30 minutes`: the unit is the next word.
            pending = Some(n);
            continue;
        }
        let secs = match unit {
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "d" | "day" | "days" => 86_400,
            "w" | "week" | "weeks" => 7 * 86_400,
            _ => return Err(bad()),
        };
        total = n.checked_mul(secs).and_then(|s| total.checked_add(s)).ok_or_else(bad)?;
    }
    if pending.is_some() || total == 0 {
        return Err(bad());
    }
    // Kept as a date with a 4-digit year: keep it within reach.
    if total > MAX_IN_SECS {
        return Err("That's more than ten years off.".into());
    }
    Ok(total)
}

fn read_cron(lower: &str, words: &[&str], text: &str) -> Result<Cron, String> {
    match words {
        ["hourly"] => return Cron::parse("0 * * * *"),
        ["daily" | "everyday", time] | ["every", "day", time] => return at_time(time, "*"),
        ["every", amount] if amount.starts_with(|c: char| c.is_ascii_digit()) => {
            return every(amount, None);
        }
        ["every", amount, unit] if amount.starts_with(|c: char| c.is_ascii_digit()) => {
            return every(amount, Some(unit));
        }
        ["weekdays", time] => return at_time(time, "1-5"),
        ["weekends", time] => return at_time(time, "0,6"),
        [days, time] if time.contains(':') => {
            let list = weekday_list(days)?;
            return at_time(time, &list);
        }
        _ => {}
    }
    if words.len() == 5 {
        return Cron::parse(lower);
    }
    Err(format!(
        "Couldn't read \"{}\". Try \"every 30m\", \"hourly\", \"daily 9:00\", \"weekdays 9:00\", \
         \"mon,thu 18:30\", a date such as \"jan 20 9:00\", or a cron expression (minute hour \
         day month weekday).",
        text.trim()
    ))
}

/// `every 15m`, `every 15 minutes`, `every 2h`. Only steps that divide the
/// hour (or day) evenly: cron restarts the count at each hour, so `every 7m`
/// would run at :56 and again at :00.
fn every(amount: &str, unit: Option<&str>) -> Result<Cron, String> {
    let (digits, suffix) =
        amount.split_at(amount.find(|c: char| !c.is_ascii_digit()).unwrap_or(amount.len()));
    // The message says what was typed; the parse error would add nothing.
    let n: u32 = digits.parse().map_err(|_| format!("\"{amount}\" isn't a number."))?;
    let unit = if suffix.is_empty() { unit.unwrap_or("") } else { suffix };
    match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => match n {
            1 => Cron::parse("* * * * *"),
            60 => Cron::parse("0 * * * *"),
            n if n < 60 && 60 % n == 0 => Cron::parse(&format!("*/{n} * * * *")),
            _ => {
                Err("Every so many minutes: one of 1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30 or 60, so \
                      the gaps stay even. For others, write a cron expression."
                    .into())
            }
        },
        "h" | "hr" | "hrs" | "hour" | "hours" => match n {
            1 => Cron::parse("0 * * * *"),
            24 => Cron::parse("0 0 * * *"),
            n if n < 24 && 24 % n == 0 => Cron::parse(&format!("0 */{n} * * *")),
            _ => Err("Every so many hours: one of 1, 2, 3, 4, 6, 8, 12 or 24, so the gaps stay \
                      even. For others, write a cron expression."
                .into()),
        },
        _ => {
            Err(format!("Every {n} what? Say minutes (\"every {n}m\") or hours (\"every {n}h\")."))
        }
    }
}

/// `9:00` on the given weekdays (a cron weekday field).
fn at_time(time: &str, weekdays: &str) -> Result<Cron, String> {
    let (h, m) = clock(time)?;
    Cron::parse(&format!("{m} {h} * * {weekdays}"))
}

/// `mon,wed,fri` or `monday` as a cron weekday field.
fn weekday_list(days: &str) -> Result<String, String> {
    days.split(',')
        .map(|d| {
            WEEKDAYS
                .iter()
                .position(|w| d.len() >= 3 && d.starts_with(w))
                .map(|ix| ix.to_string())
                .ok_or_else(|| format!("\"{d}\" isn't a day of the week."))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|list| list.join(","))
}

/// A local date and time for people: "today 09:00", "tomorrow 07:30",
/// "Mon 3 Dec 09:00" (with the year when it isn't this one).
pub fn label(at: u64, now: u64, offset: i32) -> String {
    let local = |t: u64| i64::try_from(t).unwrap_or(0) + i64::from(offset);
    let (at_l, now_l) = (local(at), local(now));
    let (day, now_day) = (at_l.div_euclid(86_400), now_l.div_euclid(86_400));
    let secs = at_l.rem_euclid(86_400);
    let clock = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    match day - now_day {
        0 => format!("today {clock}"),
        1 => format!("tomorrow {clock}"),
        -1 => format!("yesterday {clock}"),
        _ => {
            let (year, month, dom) = civil_from_days(day);
            let (now_year, ..) = civil_from_days(now_day);
            let name = capitalized(WEEKDAYS[weekday_of(day) as usize]);
            let mon = capitalized(MONTHS[(month - 1) as usize]);
            if year == now_year {
                format!("{name} {dom} {mon} {clock}")
            } else {
                format!("{name} {dom} {mon} {year} {clock}")
            }
        }
    }
}

/// The next `n` times `when` comes up after `now`, as [`label`]s.
pub fn upcoming(when: &When, now: u64, offset: i32, n: usize) -> Vec<String> {
    let mut at = now;
    let mut times = Vec::new();
    while times.len() < n {
        let Some(next) = when.next_after(at, offset) else { break };
        times.push(label(next, now, offset));
        at = next;
    }
    times
}

/// "mon" → "Mon".
fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|c| c.to_ascii_uppercase()).into_iter().chain(chars).collect()
}

/// A date the user typed, `YYYY-MM-DD`, as the end of that day in local
/// time (the last second of it).
pub fn parse_date_end(text: &str, offset: i32) -> Result<u64, String> {
    let bad = || format!("\"{text}\" isn't a date like 2026-12-31.");
    let mut parts = text.trim().splitn(3, '-');
    let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(bad());
    };
    let (y, m, d): (i64, u32, u32) = match (y.parse(), m.parse(), d.parse()) {
        (Ok(y), Ok(m), Ok(d)) if (1..=12).contains(&m) && (1..=31).contains(&d) => (y, m, d),
        _ => return Err(bad()),
    };
    let end = (days_from_civil(y, m, d) + 1) * 86_400 - 1 - i64::from(offset);
    u64::try_from(end).map_err(|_| bad())
}

/// `YYYY-MM-DD` of a time, in local time.
pub fn date(at: u64, offset: i32) -> String {
    let day = (i64::try_from(at).unwrap_or(0) + i64::from(offset)).div_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-26 (a Thursday) at hh:mm UTC.
    fn at(day_offset: i64, h: i64, m: i64) -> u64 {
        let day = days_from_civil(2026, 11, 26) + day_offset;
        u64::try_from(day * 86_400 + h * 3600 + m * 60).unwrap()
    }

    /// `parse_when` at noon UTC on 2026-11-26, in UTC.
    fn when(text: &str) -> Result<When, String> {
        parse_when(text, at(0, 12, 0), 0)
    }

    /// The one-off `text` comes up at, in UTC.
    fn once_at(text: &str, offset: i32) -> Option<u64> {
        match parse_when(text, at(0, 12, 0), offset) {
            Ok(w @ When::Once(_)) => w.next_after(0, offset),
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn in_an_amount_of_time() {
        // From 12:00 UTC; kept to the minute, rounded up.
        let in_ = |text: &str| once_at(text, 0);
        assert_eq!(in_("in 30m"), Some(at(0, 12, 30)));
        assert_eq!(in_("in 30 minutes"), Some(at(0, 12, 30)));
        assert_eq!(in_("in 2 hours"), Some(at(0, 14, 0)));
        assert_eq!(in_("in 1h 30m"), Some(at(0, 13, 30)));
        assert_eq!(in_("in 1 hour and 30 minutes"), Some(at(0, 13, 30)));
        assert_eq!(in_("in 3 days"), Some(at(3, 12, 0)));
        assert_eq!(in_("in 1 week"), Some(at(7, 12, 0)));
        // Mid-minute: up to the next whole one.
        let w = parse_when("in 1m", at(0, 12, 0) + 20, 0).unwrap();
        assert_eq!(w.next_after(0, 0), Some(at(0, 12, 2)));
        // Kept as the time it works out to, not "in 30m" from whenever.
        assert_eq!(when("in 30m").unwrap().canonical("in 30m"), "on 2026-11-26 12:30");
        // Local time doesn't move it: 30 minutes is 30 minutes.
        assert_eq!(once_at("in 30m", 7200), Some(at(0, 12, 30)));
        assert!(when("in 3650 days").is_ok());
        assert!(when("in 5000000d").is_err());
        assert!(when("in 99999999999999999999 weeks").is_err());
        for bad in ["in", "in 30", "in soon", "in 0m", "in 30 parsecs", "in m", "in 5 5 minutes"] {
            assert!(when(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn one_offs() {
        // 2027-01-20 is 55 days after 2026-11-26.
        let jan20 = Some(at(55, 9, 0));
        for text in [
            "on 2027-01-20 9:00",
            "2027-01-20 09:00",
            "jan 20 9:00",
            "January 20 at 9:00",
            "20 jan 9:00",
            "20th january 9:00",
            "jan 20, 2027 9:00",
            "on 20 jan 2027 at 9:00",
        ] {
            assert_eq!(once_at(text, 0), jan20, "{text}");
        }
        // Without a year: the next one to come. Today's is still ahead at
        // 13:00; at 11:00 it's gone, and refused (below) rather than moved
        // to next year.
        assert_eq!(once_at("nov 26 13:00", 0), Some(at(0, 13, 0)));
        // Local time: 9:00 in UTC+2 is 7:00 UTC.
        assert_eq!(once_at("2027-01-20 9:00", 7200), Some(at(55, 7, 0)));
        // 29 February: the next year that has one.
        assert_eq!(
            once_at("feb 29 9:00", 0),
            Some(at(days_from_civil(2028, 2, 29) - days_from_civil(2026, 11, 26), 9, 0))
        );
        // Once only: nothing after it.
        let w = when("2027-01-20 9:00").unwrap();
        assert!(w.is_once());
        assert_eq!(w.next_after(at(55, 9, 0), 0), None);
        assert_eq!(w.between(at(0, 0, 0), at(60, 0, 0), 0, 100), (1, jan20));
        // Kept with its year.
        assert_eq!(when("jan 20 9:05").unwrap().canonical("jan 20 9:05"), "on 2027-01-20 09:05");
        assert_eq!(when("hourly").unwrap().canonical(" hourly "), "hourly");
        // Past ones parse (one that ran is kept); saving checks they're ahead.
        assert_eq!(when("2020-01-01 9:00").unwrap().next_after(at(0, 0, 0), 0), None);
        assert!(when("2027-02-30 9:00").is_err());
        assert!(when("feb 30 9:00").is_err());
        assert!(when("jan 20").is_err());
        assert!(when("jan 20 25:00").is_err());
        // Not months: refused, not a panic.
        assert!(when("2027-13-01 9:00").is_err());
        assert!(when("on 2027-00-01 9:00").is_err());
        assert!(when("2027-01-40 9:00").is_err());
        // Earlier today (noon now): a slip, not next year's.
        assert!(when("nov 26 9:00").is_err());
        // Yesterday evening, 14 hours ago: just passed too.
        assert!(when("nov 25 22:00").is_err());
        // Just after New Year, last night's 31 December.
        let new_year = u64::try_from(days_from_civil(2027, 1, 1) * 86_400 + 1800).unwrap();
        assert!(parse_when("dec 31 23:00", new_year, 0).is_err());
        // Yesterday's is next year's, as any other past date.
        assert_eq!(once_at("nov 25 9:00", 0), Some(at(364, 9, 0)));
        assert_eq!(when("feb 30 9:00"), Err("There's no 30 February.".into()));
        // Not dates: still the short forms they were.
        assert!(!when("mon 9:00").unwrap().is_once());
        assert!(!when("every 2 hours").unwrap().is_once());
        assert!(!when("0 9 20 1 *").unwrap().is_once());
    }

    #[test]
    fn civil_round_trips() {
        for day in [-1000, 0, 1, 365, 10_957, 20_000, 20_783] {
            let (y, m, d) = civil_from_days(day);
            assert_eq!(days_from_civil(y, m, d), day);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday_of(days_from_civil(2026, 11, 26)), 4);
    }

    #[test]
    fn next_minute_and_steps() {
        let every = Cron::parse("* * * * *").unwrap();
        assert_eq!(every.next_after(at(0, 10, 0), 0), Some(at(0, 10, 1)));
        // Strictly after, even mid-minute.
        assert_eq!(every.next_after(at(0, 10, 0) + 30, 0), Some(at(0, 10, 1)));
        let quarter = Cron::parse("*/15 * * * *").unwrap();
        assert_eq!(quarter.next_after(at(0, 10, 7), 0), Some(at(0, 10, 15)));
        assert_eq!(quarter.next_after(at(0, 10, 45), 0), Some(at(0, 11, 0)));
        let from_five = Cron::parse("5/20 * * * *").unwrap();
        assert_eq!(from_five.next_after(at(0, 10, 26), 0), Some(at(0, 10, 45)));
    }

    #[test]
    fn days_and_weekdays() {
        let weekdays = when("weekdays 9:00").unwrap();
        // Thursday 10:00 → Friday 9:00 → (Sat, Sun skipped) Monday 9:00.
        assert_eq!(weekdays.next_after(at(0, 10, 0), 0), Some(at(1, 9, 0)));
        assert_eq!(weekdays.next_after(at(1, 9, 0), 0), Some(at(4, 9, 0)));
        let first = Cron::parse("0 8 1 * *").unwrap();
        assert_eq!(first.next_after(at(0, 0, 0), 0), Some(at(5, 8, 0)));
        // Both restricted: either matches (1st of the month, or a Monday).
        let either = Cron::parse("0 8 1 * mon").unwrap();
        assert_eq!(either.next_after(at(0, 0, 0), 0), Some(at(4, 8, 0)));
        let sunday = Cron::parse("0 0 * * 7").unwrap();
        assert_eq!(sunday.next_after(at(0, 0, 0), 0), Some(at(3, 0, 0)));
        let feb30 = Cron::parse("0 0 30 feb *").unwrap();
        assert_eq!(feb30.next_after(at(0, 0, 0), 0), None);
    }

    #[test]
    fn local_time() {
        // UTC+2: 9:00 local is 7:00 UTC.
        let daily = when("daily 9:00").unwrap();
        assert_eq!(daily.next_after(at(0, 6, 0), 7200), Some(at(0, 7, 0)));
        assert_eq!(daily.next_after(at(0, 7, 0), 7200), Some(at(1, 7, 0)));
        // UTC-5: 23:30 local on the 26th is 04:30 UTC on the 27th.
        let late = when("daily 23:30").unwrap();
        assert_eq!(late.next_after(at(0, 12, 0), -18_000), Some(at(1, 4, 30)));
    }

    #[test]
    fn short_forms() {
        let same = |a: &str, b: &str| {
            assert_eq!(when(a).unwrap(), When::Every(Cron::parse(b).unwrap()), "{a}")
        };
        same("every 15m", "*/15 * * * *");
        same("Every 15 minutes", "*/15 * * * *");
        same("every 1m", "* * * * *");
        same("every 2h", "0 */2 * * *");
        same("every 3 hours", "0 */3 * * *");
        same("hourly", "0 * * * *");
        same("daily 9:05", "5 9 * * *");
        same("every day at 9:05", "5 9 * * *");
        same("weekdays at 18:30", "30 18 * * 1-5");
        same("weekends 10:00", "0 10 * * 0,6");
        same("mon,wed,fri 7:15", "15 7 * * 1,3,5");
        same("monday 7:15", "15 7 * * 1");
        same("30 9 * * 1-5", "30 9 * * mon-fri");
        assert!(when("every 90m").is_err());
        // Uneven steps: cron would restart them each hour (or day).
        assert!(when("every 7m").is_err());
        assert!(when("every 5h").is_err());
        same("every 20m", "*/20 * * * *");
        same("every 8h", "0 */8 * * *");
        // Never comes up.
        assert!(when("0 0 30 feb *").is_err());
        same("0 0 29 feb *", "0 0 29 2 *");
        assert!(when("daily 25:00").is_err());
        assert!(when("whenever").is_err());
        assert!(when("").is_err());
        assert!(Cron::parse("60 * * * *").is_err());
        assert!(Cron::parse("* * * *").is_err());
        assert!(Cron::parse("*/0 * * * *").is_err());
        assert!(Cron::parse("5-1 * * * *").is_err());
    }

    #[test]
    fn counting_stops_at_the_cap() {
        let every = when("every 1m").unwrap();
        let (count, last) = every.between(at(0, 0, 0), at(3, 0, 0), 0, 1000);
        assert_eq!(count, 1000);
        // The 1000th, not the latest: callers mustn't take it for the last.
        assert_eq!(last, Some(at(0, 0, 0) + 1000 * 60));
    }

    #[test]
    fn counts_missed_times() {
        let hourly = when("hourly").unwrap();
        assert_eq!(hourly.between(at(0, 8, 30), at(0, 12, 10), 0, 100).0, 4);
        assert_eq!(hourly.between(at(0, 8, 30), at(0, 8, 59), 0, 100).0, 0);
        assert_eq!(hourly.between(at(0, 0, 0), at(30, 0, 0), 0, 50).0, 50);
    }

    #[test]
    fn labels_and_dates() {
        let now = at(0, 12, 0);
        assert_eq!(label(at(0, 9, 0), now, 0), "today 09:00");
        assert_eq!(label(at(1, 7, 30), now, 0), "tomorrow 07:30");
        assert_eq!(label(at(4, 9, 0), now, 0), "Mon 30 Nov 09:00");
        assert_eq!(label(at(40, 9, 0), now, 0), "Tue 5 Jan 2027 09:00");
        assert_eq!(parse_date_end("2026-11-26", 0), Ok(at(1, 0, 0) - 1));
        assert_eq!(parse_date_end("2026-11-26", 3600), Ok(at(1, 0, 0) - 1 - 3600));
        assert!(parse_date_end("26/11/2026", 0).is_err());
        assert_eq!(date(at(0, 23, 0), 3600), "2026-11-27");
    }
}
