//! Data: inline rows, values read as numbers, text or times, time units,
//! bins, the `transform` subset and aggregation.
//!
//! Times are milliseconds since 1970 in UTC, as numbers: dates without a
//! zone are read as UTC and shown as UTC, so a chart reads the same
//! wherever it's drawn.

use std::{cmp::Ordering, collections::BTreeMap};

use hal_sdk::json::Value;

/// More rows than this isn't a chart to draw on the main thread.
pub const MAX_ROWS: usize = 5000;

/// One value in a row.
#[derive(Clone, Debug, Default)]
pub enum Datum {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
}

impl Datum {
    pub fn from_json(value: &Value) -> Datum {
        match value {
            Value::Null => Datum::Null,
            Value::Bool(b) => Datum::Bool(*b),
            Value::Number(n) if n.is_finite() => Datum::Num(*n),
            Value::Number(_) => Datum::Null,
            Value::String(s) => Datum::Str(s.clone()),
            other => Datum::Str(other.to_string()),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Datum::Null)
    }

    /// As a number: numbers, and text that reads as one ("1,234.5", "12%"
    /// doesn't). None for anything else.
    pub fn num(&self) -> Option<f64> {
        match self {
            Datum::Num(n) => Some(*n),
            Datum::Bool(b) => Some(f64::from(u8::from(*b))),
            Datum::Str(s) => {
                let t = s.trim();
                let t = t.strip_prefix('$').unwrap_or(t);
                let clean: String = t.chars().filter(|c| *c != ',' && *c != '_').collect();
                clean.parse::<f64>().ok().filter(|n| n.is_finite())
            }
            Datum::Null => None,
        }
    }

    /// As a time (ms since 1970, UTC): numbers are milliseconds, except
    /// whole numbers 1000–9999, which models write as years.
    pub fn time(&self) -> Option<f64> {
        match self {
            Datum::Num(n) if n.fract() == 0. && (1000. ..=9999.).contains(n) => {
                Some(civil_ms(*n as i64, 1, 1, 0, 0, 0, 0.))
            }
            Datum::Num(n) => Some(*n),
            Datum::Str(s) => parse_time(s),
            _ => None,
        }
    }

    /// As text, for labels when nothing formats it.
    pub fn text(&self) -> String {
        match self {
            Datum::Null => "null".into(),
            Datum::Bool(b) => b.to_string(),
            Datum::Num(n) => super::format::plain_number(*n),
            Datum::Str(s) => s.clone(),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Datum::Null => 0,
            Datum::Bool(_) => 1,
            Datum::Num(_) => 2,
            Datum::Str(_) => 3,
        }
    }
}

/// A total order: nulls, then booleans, numbers, text.
impl Ord for Datum {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Datum::Bool(a), Datum::Bool(b)) => a.cmp(b),
            (Datum::Num(a), Datum::Num(b)) => a.total_cmp(b),
            (Datum::Str(a), Datum::Str(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for Datum {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Datum {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Datum {}

/// A row: field name to value. Nested objects are flattened to `a.b`.
pub type Row = BTreeMap<String, Datum>;

/// `data.values` as rows: objects, or bare values (as the field `data`).
pub fn rows_of(values: &[Value]) -> Result<Vec<Row>, String> {
    if values.len() > MAX_ROWS {
        return Err(format!("The data has {} rows, more than the {MAX_ROWS} drawn.", values.len()));
    }
    Ok(values
        .iter()
        .map(|v| {
            let mut row = Row::new();
            match v {
                Value::Object(map) => flatten(&mut row, "", map, 0),
                other => {
                    row.insert("data".into(), Datum::from_json(other));
                }
            }
            row
        })
        .collect())
}

fn flatten(row: &mut Row, prefix: &str, map: &BTreeMap<String, Value>, depth: usize) {
    for (k, v) in map {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            Value::Object(inner) if depth < 3 => flatten(row, &key, inner, depth + 1),
            other => {
                row.insert(key, Datum::from_json(other));
            }
        }
    }
}

/// A field's value in a row. `a\.b` names a field with a dot in it.
pub fn get<'a>(row: &'a Row, field: &str) -> &'a Datum {
    static NULL: Datum = Datum::Null;
    if let Some(v) = row.get(field) {
        return v;
    }
    if field.contains('\\') {
        let plain = field.replace("\\.", ".").replace("\\[", "[").replace("\\]", "]");
        if let Some(v) = row.get(&plain) {
            return v;
        }
    }
    // `a[0]`-style paths aren't read; `a.b` is flattened already.
    &NULL
}

// ---- Times -----------------------------------------------------------------------------

const DAY_MS: f64 = 86_400_000.;

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month 1–12, day 1–31) of a day since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A time's parts, in UTC.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Civil {
    pub year: i64,
    /// 1–12.
    pub month: i64,
    /// 1–31.
    pub day: i64,
    /// 0 is Sunday.
    pub weekday: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub ms: f64,
}

/// Times this far out are nonsense in a chart: kept away from overflow.
const MAX_MS: f64 = 1e16;

pub fn civil(ms: f64) -> Civil {
    let ms = ms.clamp(-MAX_MS, MAX_MS);
    let days = (ms / DAY_MS).floor();
    let rest = ms - days * DAY_MS;
    let days = days as i64;
    let (year, month, day) = civil_from_days(days);
    let secs = (rest / 1000.).floor() as i64;
    Civil {
        year,
        month,
        day,
        weekday: (days + 4).rem_euclid(7),
        hour: secs / 3600,
        minute: secs / 60 % 60,
        second: secs % 60,
        ms: rest - secs as f64 * 1000.,
    }
}

/// The time of a date and clock time, in UTC. Months and days out of
/// range roll over, as JavaScript's `Date.UTC` does.
pub fn civil_ms(y: i64, m: i64, d: i64, h: i64, min: i64, s: i64, ms: f64) -> f64 {
    // Out-of-range parts roll over, within bounds that keep the sums in `i64`.
    const PART: i64 = 1_000_000;
    let y = y.clamp(-300_000, 300_000);
    let (m, h, min, s) =
        (m.clamp(-PART, PART), h.clamp(-PART, PART), min.clamp(-PART, PART), s.clamp(-PART, PART));
    let ms = if ms.is_finite() { ms.clamp(-1e12, 1e12) } else { 0. };
    let (y, m) = (y + (m - 1).div_euclid(12), (m - 1).rem_euclid(12) + 1);
    let days = days_from_civil(y, m, 1) + d.clamp(-100_000, 100_000) - 1;
    days as f64 * DAY_MS + (h * 3600 + min * 60 + s) as f64 * 1000. + ms
}

const MONTHS: [&str; 12] = [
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

fn month_named(word: &str) -> Option<i64> {
    let w = word.trim_end_matches('.').to_ascii_lowercase();
    if w.len() < 3 {
        return None;
    }
    let ix = MONTHS.iter().position(|m| m.starts_with(&w) || (w == "sept" && *m == "september"))?;
    Some(ix as i64 + 1)
}

/// A date or date-time as models write them: ISO 8601 (`2024`, `2024-03`,
/// `2024-03-05`, `2024-03-05T14:30:00Z`, with an offset or a space),
/// `2024/03/05`, `03/05/2024`, `Mar 2024`, `March 5, 2024`,
/// `5 Mar 2024`, `2024-Q1` or `Q1 2024`.
pub fn parse_time(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() || t.len() > 40 {
        return None;
    }
    iso(t).or_else(|| slashed(t)).or_else(|| quarter(t)).or_else(|| named(t))
}

fn number(s: &str, digits: std::ops::RangeInclusive<usize>) -> Option<i64> {
    (digits.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
}

fn valid_date(y: i64, m: i64, d: i64) -> Option<(i64, i64, i64)> {
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

fn iso(t: &str) -> Option<f64> {
    let (date, time) = match t.find(['T', 't', ' ']) {
        Some(i) => (&t[..i], Some(t[i + 1..].trim())),
        None => (t, None),
    };
    let mut parts = date.split('-');
    let y = number(parts.next()?, 4..=4)?;
    let m = parts.next().map(|p| number(p, 1..=2)).unwrap_or(Some(1))?;
    let d = parts.next().map(|p| number(p, 1..=2)).unwrap_or(Some(1))?;
    if parts.next().is_some() {
        return None;
    }
    let (y, m, d) = valid_date(y, m, d)?;
    let base = civil_ms(y, m, d, 0, 0, 0, 0.);
    match time {
        None => Some(base),
        Some(time) => Some(base + clock(time)?),
    }
}

/// `14:30`, `14:30:05.250`, then `Z` or `+02:00` (moved to UTC), or `pm`.
fn clock(t: &str) -> Option<f64> {
    let (t, offset) = split_zone(t)?;
    let lower = t.trim().to_ascii_lowercase();
    let (t, pm) = match (lower.strip_suffix("pm"), lower.strip_suffix("am")) {
        (Some(rest), _) => (rest.trim().to_owned(), Some(true)),
        (_, Some(rest)) => (rest.trim().to_owned(), Some(false)),
        _ => (lower, None),
    };
    let mut parts = t.split(':');
    let mut h = number(parts.next()?, 1..=2)?;
    let min = parts.next().map(|p| number(p, 2..=2)).unwrap_or(Some(0))?;
    let sec: f64 = match parts.next() {
        Some(p) => {
            let (whole, frac) = p.split_once('.').unwrap_or((p, ""));
            let s = number(whole, 2..=2)? as f64;
            if !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // ASCII digits only, so any byte is a char boundary.
            let frac = if frac.is_empty() {
                0.
            } else {
                format!("0.{}", &frac[..frac.len().min(6)]).parse::<f64>().ok()?
            };
            s + frac
        }
        None => 0.,
    };
    if let Some(pm) = pm {
        h = h % 12 + if pm { 12 } else { 0 };
    }
    (h <= 24 && min < 60 && sec < 61.)
        .then(|| (h * 3600 + min * 60) as f64 * 1000. + sec * 1000. - offset)
}

/// The time without its zone, and the zone's offset from UTC in ms.
fn split_zone(t: &str) -> Option<(&str, f64)> {
    if let Some(rest) = t.strip_suffix(['Z', 'z']) {
        return Some((rest, 0.));
    }
    if let Some(i) = t.rfind(['+', '-']) {
        let (clock, zone) = (&t[..i], &t[i + 1..]);
        let sign = if t[i..].starts_with('-') { -1. } else { 1. };
        let digits: String = zone.chars().filter(|c| *c != ':').collect();
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // ASCII digits only, so any byte is a char boundary.
        let (h, m) = match digits.len() {
            2 => (number(&digits, 2..=2)?, 0),
            4 => (number(&digits[..2], 2..=2)?, number(&digits[2..], 2..=2)?),
            _ => return None,
        };
        return Some((clock, sign * (h * 3600 + m * 60) as f64 * 1000.));
    }
    Some((t, 0.))
}

fn slashed(t: &str) -> Option<f64> {
    let (date, time) = match t.find(' ') {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let parts: Vec<&str> = date.split('/').collect();
    let (y, m, d) = match parts.as_slice() {
        [y, m, d] if y.len() == 4 => (number(y, 4..=4)?, number(m, 1..=2)?, number(d, 1..=2)?),
        [m, d, y] => (number(y, 4..=4)?, number(m, 1..=2)?, number(d, 1..=2)?),
        [m, y] if y.len() == 4 => (number(y, 4..=4)?, number(m, 1..=2)?, 1),
        _ => return None,
    };
    let (y, m, d) = valid_date(y, m, d)?;
    let base = civil_ms(y, m, d, 0, 0, 0, 0.);
    match time {
        None => Some(base),
        Some(time) => Some(base + clock(time.trim())?),
    }
}

fn quarter(t: &str) -> Option<f64> {
    let upper = t.to_ascii_uppercase();
    let (y, q) = if let Some((y, q)) = upper.split_once("-Q").or_else(|| upper.split_once(" Q")) {
        (number(y.trim(), 4..=4)?, number(q.trim(), 1..=1)?)
    } else {
        let rest = upper.strip_prefix('Q')?;
        let (q, y) = rest.split_once([' ', '-'])?;
        (number(y.trim(), 4..=4)?, number(q, 1..=1)?)
    };
    (1..=4).contains(&q).then(|| civil_ms(y, (q - 1) * 3 + 1, 1, 0, 0, 0, 0.))
}

/// `Mar 2024`, `March 5, 2024`, `5 March 2024`, `Mar 5 2024 10:00`.
fn named(t: &str) -> Option<f64> {
    let words: Vec<&str> = t.split([' ', ',']).map(str::trim).filter(|w| !w.is_empty()).collect();
    let (date, time) = match words.iter().position(|w| w.contains(':')) {
        Some(i) => (&words[..i], Some(words[i..].join(" "))),
        None => (&words[..], None),
    };
    let (mut y, mut m, mut d) = (None, None, None);
    for w in date {
        if let Some(month) = month_named(w) {
            m = Some(month);
        } else if let Some(n) = number(w, 4..=4) {
            y = Some(n);
        } else if let Some(n) = number(w.trim_end_matches(['s', 't', 'n', 'd', 'r', 'h']), 1..=2) {
            d = Some(n);
        } else if month_named(w).is_none() && !is_weekday(w) {
            return None;
        }
    }
    let (y, m, d) = valid_date(y?, m?, d.unwrap_or(1))?;
    let base = civil_ms(y, m, d, 0, 0, 0, 0.);
    match time {
        None => Some(base),
        Some(time) => Some(base + clock(&time)?),
    }
}

fn is_weekday(w: &str) -> bool {
    let w = w.trim_end_matches('.').to_ascii_lowercase();
    w.len() >= 3
        && ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"]
            .iter()
            .any(|d| d.starts_with(&w))
}

// ---- Time units ------------------------------------------------------------------------

/// A `timeUnit`: which parts of a time it keeps (`yearmonth` keeps the
/// year and month).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeUnit(u16);

impl TimeUnit {
    pub const YEAR: u16 = 1;
    pub const QUARTER: u16 = 2;
    pub const MONTH: u16 = 4;
    pub const WEEK: u16 = 8;
    pub const DATE: u16 = 16;
    pub const DAY: u16 = 32;
    pub const DAYOFYEAR: u16 = 64;
    pub const HOURS: u16 = 128;
    pub const MINUTES: u16 = 256;
    pub const SECONDS: u16 = 512;
    pub const MILLISECONDS: u16 = 1024;

    const NAMES: [(&'static str, u16); 11] = [
        ("year", Self::YEAR),
        ("quarter", Self::QUARTER),
        ("month", Self::MONTH),
        ("week", Self::WEEK),
        ("dayofyear", Self::DAYOFYEAR),
        ("date", Self::DATE),
        ("day", Self::DAY),
        ("hours", Self::HOURS),
        ("minutes", Self::MINUTES),
        ("seconds", Self::SECONDS),
        ("milliseconds", Self::MILLISECONDS),
    ];

    /// `yearmonth`, `utcmonthdate`, `hoursminutes`… None if it isn't one.
    pub fn parse(text: &str) -> Option<TimeUnit> {
        let lower = text.to_ascii_lowercase();
        let mut rest = lower.strip_prefix("binned").unwrap_or(&lower);
        rest = rest.strip_prefix("utc").unwrap_or(rest);
        let mut bits = 0;
        while !rest.is_empty() {
            let (name, bit) = Self::NAMES.iter().find(|(name, _)| rest.starts_with(name))?;
            bits |= bit;
            rest = &rest[name.len()..];
        }
        (bits != 0).then_some(TimeUnit(bits))
    }

    pub fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    /// The time cut down to this unit's parts. Parts it leaves out start
    /// over (a `month` of any year lands in 2012, as Vega-Lite does).
    pub fn apply(self, ms: f64) -> f64 {
        let c = civil(ms);
        let year = if self.has(Self::YEAR) { c.year } else { 2012 };
        if self.has(Self::WEEK) {
            // The Sunday the week starts on.
            let start = civil_ms(c.year, c.month, c.day - c.weekday, 0, 0, 0, 0.);
            let s = civil(start);
            return civil_ms(
                if self.has(Self::YEAR) { s.year } else { year },
                s.month,
                s.day,
                0,
                0,
                0,
                0.,
            );
        }
        let month = if self.has(Self::MONTH) {
            c.month
        } else if self.has(Self::QUARTER) {
            (c.month - 1) / 3 * 3 + 1
        } else {
            1
        };
        let day = if self.has(Self::DATE) {
            c.day
        } else if self.has(Self::DAYOFYEAR) {
            let start = days_from_civil(c.year, 1, 1);
            days_from_civil(c.year, c.month, c.day) - start + 1
        } else if self.has(Self::DAY) {
            // Sunday 1 January 2012, plus the weekday.
            1 + c.weekday
        } else {
            1
        };
        let hour = if self.has(Self::HOURS) { c.hour } else { 0 };
        let minute = if self.has(Self::MINUTES) { c.minute } else { 0 };
        let second = if self.has(Self::SECONDS) { c.second } else { 0 };
        let ms = if self.has(Self::MILLISECONDS) { c.ms } else { 0. };
        let month = if self.has(Self::DAY) && !self.has(Self::MONTH) { 1 } else { month };
        civil_ms(year, month, day, hour, minute, second, ms)
    }

    /// How its values are labelled (a d3 time format).
    pub fn format(self) -> String {
        let mut date = Vec::new();
        if self.has(Self::DAY) && !self.has(Self::DATE) {
            date.push("%a");
        }
        if self.has(Self::QUARTER) && !self.has(Self::MONTH) {
            date.push("Q%q");
        }
        if self.has(Self::MONTH) || self.has(Self::WEEK) {
            date.push("%b");
        }
        if self.has(Self::DATE) || self.has(Self::WEEK) {
            date.push("%-d");
        }
        if self.has(Self::DAYOFYEAR) {
            date.push("day %j");
        }
        let mut out = date.join(" ");
        if self.has(Self::YEAR) {
            if self.has(Self::DATE) || self.has(Self::WEEK) {
                out.push(',');
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("%Y");
        }
        let time = if self.has(Self::SECONDS) {
            "%H:%M:%S"
        } else if self.has(Self::MINUTES) {
            "%H:%M"
        } else if self.has(Self::HOURS) {
            "%-I %p"
        } else {
            ""
        };
        if !time.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(time);
        }
        out
    }

    /// The unit's step after `ms` (for a bar's end on a time axis).
    pub fn next(self, ms: f64) -> f64 {
        let c = civil(ms);
        let small = |bit, step: f64| self.has(bit).then_some(ms + step);
        small(Self::MILLISECONDS, 1.)
            .or_else(|| small(Self::SECONDS, 1000.))
            .or_else(|| small(Self::MINUTES, 60_000.))
            .or_else(|| small(Self::HOURS, 3_600_000.))
            .or_else(|| small(Self::DATE | Self::DAY | Self::DAYOFYEAR, DAY_MS))
            .or_else(|| small(Self::WEEK, 7. * DAY_MS))
            .unwrap_or_else(|| {
                let months = if self.has(Self::MONTH) {
                    1
                } else if self.has(Self::QUARTER) {
                    3
                } else {
                    12
                };
                civil_ms(c.year, c.month + months, c.day, c.hour, c.minute, c.second, c.ms)
            })
    }
}

// ---- Aggregates ------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Count,
    Sum,
    Mean,
    Median,
    Min,
    Max,
    Distinct,
    Valid,
    Missing,
    Q1,
    Q3,
    Stdev,
    Variance,
    Product,
}

impl Op {
    pub fn parse(name: &str) -> Result<Op, String> {
        Ok(match name {
            "count" => Op::Count,
            "sum" => Op::Sum,
            "mean" | "average" => Op::Mean,
            "median" => Op::Median,
            "min" => Op::Min,
            "max" => Op::Max,
            "distinct" => Op::Distinct,
            "valid" => Op::Valid,
            "missing" => Op::Missing,
            "q1" => Op::Q1,
            "q3" => Op::Q3,
            "stdev" | "stdevp" => Op::Stdev,
            "variance" | "variancep" => Op::Variance,
            "product" => Op::Product,
            other => return Err(format!("the `{other}` aggregate")),
        })
    }

    /// As Vega-Lite titles it: "Sum of", "Count of"…
    pub fn title(self) -> &'static str {
        match self {
            Op::Count => "Count of",
            Op::Sum => "Sum of",
            Op::Mean => "Mean of",
            Op::Median => "Median of",
            Op::Min => "Min of",
            Op::Max => "Max of",
            Op::Distinct => "Distinct of",
            Op::Valid => "Valid of",
            Op::Missing => "Missing of",
            Op::Q1 => "Q1 of",
            Op::Q3 => "Q3 of",
            Op::Stdev => "Stdev of",
            Op::Variance => "Variance of",
            Op::Product => "Product of",
        }
    }

    /// The aggregate of a group: `values` are the field's values, one per
    /// row (nulls included).
    pub fn apply(self, values: &[Datum]) -> f64 {
        let mut nums: Vec<f64> = values.iter().filter_map(Datum::num).collect();
        let quantile = |nums: &mut Vec<f64>, p: f64| {
            if nums.is_empty() {
                return f64::NAN;
            }
            nums.sort_by(f64::total_cmp);
            let h = (nums.len() - 1) as f64 * p;
            let (lo, hi) = (h.floor() as usize, h.ceil() as usize);
            let (a, b) = (nums.get(lo).copied().unwrap_or(0.), nums.get(hi).copied().unwrap_or(0.));
            a + (b - a) * (h - h.floor())
        };
        let mean = |nums: &[f64]| nums.iter().sum::<f64>() / nums.len() as f64;
        match self {
            Op::Count => values.len() as f64,
            Op::Valid => values.iter().filter(|v| !v.is_null()).count() as f64,
            Op::Missing => values.iter().filter(|v| v.is_null()).count() as f64,
            Op::Distinct => {
                let mut seen: Vec<&Datum> = values.iter().collect();
                seen.sort();
                seen.dedup();
                seen.len() as f64
            }
            Op::Sum => nums.iter().sum(),
            Op::Product => nums.iter().product(),
            Op::Mean if nums.is_empty() => f64::NAN,
            Op::Mean => mean(&nums),
            Op::Median => quantile(&mut nums, 0.5),
            Op::Q1 => quantile(&mut nums, 0.25),
            Op::Q3 => quantile(&mut nums, 0.75),
            Op::Min => nums.iter().copied().reduce(f64::min).unwrap_or(f64::NAN),
            Op::Max => nums.iter().copied().reduce(f64::max).unwrap_or(f64::NAN),
            Op::Stdev | Op::Variance if nums.len() < 2 => f64::NAN,
            Op::Stdev | Op::Variance => {
                let m = mean(&nums);
                let var =
                    nums.iter().map(|n| (n - m).powi(2)).sum::<f64>() / (nums.len() - 1) as f64;
                if self == Op::Stdev { var.sqrt() } else { var }
            }
        }
    }
}

// ---- Bins ------------------------------------------------------------------------------

/// `bin`: `maxbins`, or a fixed `step`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bin {
    pub maxbins: f64,
    pub step: Option<f64>,
}

impl Default for Bin {
    fn default() -> Self {
        Bin { maxbins: 10., step: None }
    }
}

impl Bin {
    /// Where the bins of `values` start and how wide they are.
    pub fn layout(&self, values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
        let (lo, hi) =
            values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let step = match self.step {
            Some(step) if step > 0. && (hi - lo) / step <= 1000. => step,
            _ => {
                let span = if hi > lo { hi - lo } else { 1. };
                let maxbins = self.maxbins.clamp(1., 200.);
                super::scale::nice_step(span / maxbins, true)
            }
        };
        Some(((lo / step).floor() * step, step))
    }
}

// ---- Transforms ------------------------------------------------------------------------

/// Run a `transform` list over `rows`. Unsupported ones are an error
/// naming them.
pub fn transform(rows: Vec<Row>, list: &[Value]) -> Result<Vec<Row>, String> {
    let mut rows = rows;
    for t in list.iter().take(32) {
        rows = one_transform(rows, t)?;
        if rows.len() > MAX_ROWS {
            return Err(format!("The transforms make more than the {MAX_ROWS} rows drawn."));
        }
    }
    Ok(rows)
}

fn one_transform(rows: Vec<Row>, t: &Value) -> Result<Vec<Row>, String> {
    let unsupported = |name: &str| Err(format!("the `{name}` transform"));
    let Some(obj) = t.as_object() else { return Err("A transform isn't an object.".into()) };
    if let Some(pred) = obj.get("filter") {
        let pred = Predicate::parse(pred)?;
        return Ok(rows.into_iter().filter(|r| pred.test(r)).collect());
    }
    if let Some(fields) = obj.get("fold") {
        let fields: Vec<&str> = fields
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let names = strings(obj.get("as"));
        let key = names.first().cloned().unwrap_or_else(|| "key".into());
        let value = names.get(1).cloned().unwrap_or_else(|| "value".into());
        let mut out = Vec::new();
        for row in rows {
            for f in &fields {
                let mut r = row.clone();
                r.insert(key.clone(), Datum::Str((*f).to_owned()));
                r.insert(value.clone(), get(&row, f).clone());
                out.push(r);
                if out.len() > MAX_ROWS {
                    return Err(format!("`fold` makes more than the {MAX_ROWS} rows drawn."));
                }
            }
        }
        return Ok(out);
    }
    if let Some(unit) = obj.get("timeUnit") {
        let unit = unit
            .as_str()
            .or_else(|| unit.get("unit").and_then(Value::as_str))
            .and_then(TimeUnit::parse)
            .ok_or("A `timeUnit` transform has an unknown unit.")?;
        let field = obj.get("field").and_then(Value::as_str).unwrap_or_default();
        let to = obj.get("as").and_then(Value::as_str).unwrap_or(field).to_owned();
        return Ok(rows
            .into_iter()
            .map(|mut r| {
                let v = get(&r, field).time().map_or(Datum::Null, |t| Datum::Num(unit.apply(t)));
                r.insert(to.clone(), v);
                r
            })
            .collect());
    }
    if let Some(ops) = obj.get("aggregate").and_then(Value::as_array) {
        let groupby: Vec<String> = strings(obj.get("groupby")).into_iter().take(16).collect();
        let mut specs = Vec::new();
        for op in ops.iter().take(64) {
            let name = op.get("op").and_then(Value::as_str).unwrap_or("count");
            let field = op.get("field").and_then(Value::as_str).unwrap_or_default().to_owned();
            let to = op.get("as").and_then(Value::as_str).map(str::to_owned);
            let op = Op::parse(name)?;
            let to = to.unwrap_or_else(|| format!("{name}_{field}"));
            specs.push((op, field, to));
        }
        let mut groups: BTreeMap<Vec<Datum>, Vec<Row>> = BTreeMap::new();
        for r in rows {
            let key = groupby.iter().map(|g| get(&r, g).clone()).collect();
            groups.entry(key).or_default().push(r);
        }
        return Ok(groups
            .into_iter()
            .map(|(key, members)| {
                let mut row: Row = groupby.iter().cloned().zip(key).collect();
                for (op, field, to) in &specs {
                    let values: Vec<Datum> =
                        members.iter().map(|r| get(r, field).clone()).collect();
                    row.insert(to.clone(), num_or_null(op.apply(&values)));
                }
                row
            })
            .collect());
    }
    for name in [
        "calculate",
        "window",
        "joinaggregate",
        "lookup",
        "pivot",
        "bin",
        "stack",
        "impute",
        "density",
        "loess",
        "regression",
        "quantile",
        "sample",
        "flatten",
        "extent",
    ] {
        if obj.contains_key(name) {
            return unsupported(name);
        }
    }
    let first = obj.keys().next().map(String::as_str).unwrap_or("empty");
    unsupported(first)
}

pub fn num_or_null(n: f64) -> Datum {
    if n.is_finite() { Datum::Num(n) } else { Datum::Null }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

// ---- Filters ---------------------------------------------------------------------------

/// A `filter` or `condition` test, read once and run on each row.
#[derive(Clone, Debug)]
pub struct Predicate(Pred);

impl Predicate {
    pub fn parse(v: &Value) -> Result<Predicate, String> {
        Pred::parse(v).map(Predicate)
    }

    pub fn test(&self, row: &Row) -> bool {
        self.0.test(row)
    }
}

/// A `filter`: a field predicate, `and`/`or`/`not` of them, or a simple
/// expression (`datum.year == 2024 && datum.region != 'West'`).
#[derive(Clone, Debug)]
enum Pred {
    Field { field: String, unit: Option<TimeUnit>, test: Test },
    And(Vec<Pred>),
    Or(Vec<Pred>),
    Not(Box<Pred>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
enum Test {
    Equal(Datum),
    Lt(Datum),
    Lte(Datum),
    Gt(Datum),
    Gte(Datum),
    Range(Option<Datum>, Option<Datum>),
    OneOf(Vec<Datum>),
    Valid(bool),
}

impl Pred {
    fn parse(v: &Value) -> Result<Pred, String> {
        Self::parse_at(v, 0)
    }

    fn parse_at(v: &Value, depth: usize) -> Result<Pred, String> {
        let bad = || "A `filter` or `test` couldn't be read.".to_owned();
        if depth > 8 {
            return Err(bad());
        }
        if let Some(s) = v.as_str() {
            return Expr::parse(s).map(Pred::Expr);
        }
        let obj = v.as_object().ok_or_else(bad)?;
        let list = |key: &str| -> Result<Vec<Pred>, String> {
            obj.get(key)
                .and_then(Value::as_array)
                .ok_or_else(bad)?
                .iter()
                .take(64)
                .map(|p| Self::parse_at(p, depth + 1))
                .collect()
        };
        if obj.contains_key("and") {
            return Ok(Pred::And(list("and")?));
        }
        if obj.contains_key("or") {
            return Ok(Pred::Or(list("or")?));
        }
        if let Some(inner) = obj.get("not") {
            return Ok(Pred::Not(Box::new(Self::parse_at(inner, depth + 1)?)));
        }
        if obj.contains_key("param") || obj.contains_key("selection") {
            // A selection: nothing is selected in a still chart, so all pass.
            return Ok(Pred::And(Vec::new()));
        }
        let field = obj.get("field").and_then(Value::as_str).ok_or_else(bad)?.to_owned();
        let unit = obj.get("timeUnit").and_then(Value::as_str).and_then(TimeUnit::parse);
        let d = |key: &str| obj.get(key).map(datum_or_date);
        let test = if let Some(v) = d("equal") {
            Test::Equal(v)
        } else if let Some(v) = d("lt") {
            Test::Lt(v)
        } else if let Some(v) = d("lte") {
            Test::Lte(v)
        } else if let Some(v) = d("gt") {
            Test::Gt(v)
        } else if let Some(v) = d("gte") {
            Test::Gte(v)
        } else if let Some(range) = obj.get("range").and_then(Value::as_array) {
            let end = |i: usize| range.get(i).filter(|v| !v.is_null()).map(datum_or_date);
            Test::Range(end(0), end(1))
        } else if let Some(list) =
            obj.get("oneOf").or_else(|| obj.get("in")).and_then(Value::as_array)
        {
            Test::OneOf(list.iter().map(datum_or_date).collect())
        } else if let Some(valid) = obj.get("valid").and_then(Value::as_bool) {
            Test::Valid(valid)
        } else {
            return Err(bad());
        };
        Ok(Pred::Field { field, unit, test })
    }

    fn test(&self, row: &Row) -> bool {
        match self {
            Pred::And(list) => list.iter().all(|p| p.test(row)),
            Pred::Or(list) => list.iter().any(|p| p.test(row)),
            Pred::Not(p) => !p.test(row),
            Pred::Expr(e) => e.eval(row).truthy(),
            Pred::Field { field, unit, test } => {
                let mut value = get(row, field).clone();
                if let Some(unit) = unit {
                    value = value.time().map_or(Datum::Null, |t| Datum::Num(unit.apply(t)));
                }
                let cmp = |other: &Datum| compare(&value, other);
                match test {
                    Test::Equal(d) => cmp(d) == Some(Ordering::Equal),
                    Test::Lt(d) => cmp(d) == Some(Ordering::Less),
                    Test::Lte(d) => matches!(cmp(d), Some(Ordering::Less | Ordering::Equal)),
                    Test::Gt(d) => cmp(d) == Some(Ordering::Greater),
                    Test::Gte(d) => matches!(cmp(d), Some(Ordering::Greater | Ordering::Equal)),
                    Test::Range(lo, hi) => {
                        lo.as_ref().is_none_or(|lo| {
                            matches!(cmp(lo), Some(Ordering::Greater | Ordering::Equal))
                        }) && hi.as_ref().is_none_or(|hi| {
                            matches!(cmp(hi), Some(Ordering::Less | Ordering::Equal))
                        })
                    }
                    Test::OneOf(list) => list.iter().any(|d| cmp(d) == Some(Ordering::Equal)),
                    Test::Valid(valid) => {
                        let ok = !value.is_null() && value.num().is_none_or(|n| n.is_finite());
                        ok == *valid
                    }
                }
            }
        }
    }
}

/// A predicate's value; `{"year": 2024, "month": 3}` date objects become times.
fn datum_or_date(v: &Value) -> Datum {
    if let Some(obj) = v.as_object() {
        let n = |k: &str, d: i64| obj.get(k).and_then(Value::as_f64).map_or(d, |n| n as i64);
        let month = match obj.get("month") {
            Some(Value::String(s)) => month_named(s).unwrap_or(1),
            _ => n("month", 1),
        };
        return Datum::Num(civil_ms(
            n("year", 2012),
            month,
            n("date", 1),
            n("hours", 0),
            n("minutes", 0),
            n("seconds", 0),
            0.,
        ));
    }
    Datum::from_json(v)
}

/// How two values compare: as numbers when both read as numbers, as
/// times when one is a time and the other reads as one, else as text.
fn compare(a: &Datum, b: &Datum) -> Option<Ordering> {
    match (a, b) {
        (Datum::Null, _) | (_, Datum::Null) => None,
        (Datum::Str(x), Datum::Str(y)) => Some(x.cmp(y)),
        _ => match (a.num(), b.num()) {
            (Some(x), Some(y)) => x.partial_cmp(&y),
            _ => match (a.time(), b.time()) {
                (Some(x), Some(y)) => x.partial_cmp(&y),
                _ => Some(a.text().cmp(&b.text())),
            },
        },
    }
}

/// A filter expression: comparisons of `datum.field` with literals, joined
/// by `&&`, `||` and `!`, in parentheses or not. Anything else (functions,
/// arithmetic) is an error naming the expression.
#[derive(Clone, Debug)]
enum Expr {
    Lit(Datum),
    Field(String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, &'static str, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Op(&'static str),
}

impl Expr {
    fn parse(text: &str) -> Result<Expr, String> {
        let bad = || {
            let short: String = text.chars().take(40).collect();
            format!("the expression `{short}`")
        };
        if text.len() > 500 {
            return Err(bad());
        }
        let toks = tokens(text).ok_or_else(bad)?;
        let mut p = ExprParser { toks: &toks, i: 0, depth: 0 };
        let e = p.or().ok_or_else(bad)?;
        if p.i != toks.len() {
            return Err(bad());
        }
        Ok(e)
    }

    fn eval(&self, row: &Row) -> Datum {
        match self {
            Expr::Lit(d) => d.clone(),
            Expr::Field(f) => get(row, f).clone(),
            Expr::Not(e) => Datum::Bool(!e.eval(row).truthy()),
            Expr::And(a, b) => Datum::Bool(a.eval(row).truthy() && b.eval(row).truthy()),
            Expr::Or(a, b) => Datum::Bool(a.eval(row).truthy() || b.eval(row).truthy()),
            Expr::Cmp(a, op, b) => {
                let (a, b) = (a.eval(row), b.eval(row));
                let ord = compare(&a, &b);
                let (a_null, b_null) = (a.is_null(), b.is_null());
                Datum::Bool(match *op {
                    "==" => ord == Some(Ordering::Equal) || (a_null && b_null),
                    "!=" => ord != Some(Ordering::Equal) && !(a_null && b_null),
                    "<" => ord == Some(Ordering::Less),
                    "<=" => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
                    ">" => ord == Some(Ordering::Greater),
                    ">=" => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
                    _ => false,
                })
            }
        }
    }
}

impl Datum {
    fn truthy(&self) -> bool {
        match self {
            Datum::Null => false,
            Datum::Bool(b) => *b,
            Datum::Num(n) => *n != 0. && !n.is_nan(),
            Datum::Str(s) => !s.is_empty(),
        }
    }
}

fn tokens(text: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == 'e')
            {
                i += 1;
            }
            out.push(Tok::Num(chars[start..i].iter().collect::<String>().parse().ok()?));
        } else if c == '"' || c == '\'' {
            let mut s = String::new();
            i += 1;
            while i < chars.len() && chars[i] != c {
                if chars[i] == '\\' {
                    i += 1;
                }
                s.extend(chars.get(i));
                i += 1;
            }
            if i >= chars.len() {
                return None;
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            out.push(Tok::Ident(chars[start..i].iter().collect()));
        } else {
            let two: String = chars[i..chars.len().min(i + 3)].iter().collect();
            let op = [
                "===", "!==", "==", "!=", "<=", ">=", "&&", "||", "<", ">", "!", "(", ")", ".",
                "[", "]",
            ]
            .into_iter()
            .find(|op| two.starts_with(op))?;
            i += op.chars().count();
            out.push(Tok::Op(match op {
                "===" => "==",
                "!==" => "!=",
                other => other,
            }));
        }
    }
    Some(out)
}

struct ExprParser<'a> {
    toks: &'a [Tok],
    i: usize,
    depth: usize,
}

impl ExprParser<'_> {
    fn peek_op(&self, op: &str) -> bool {
        matches!(self.toks.get(self.i), Some(Tok::Op(o)) if *o == op)
    }

    fn or(&mut self) -> Option<Expr> {
        let mut left = self.and()?;
        while self.peek_op("||") {
            self.i += 1;
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Some(left)
    }

    fn and(&mut self) -> Option<Expr> {
        let mut left = self.unary()?;
        while self.peek_op("&&") {
            self.i += 1;
            left = Expr::And(Box::new(left), Box::new(self.unary()?));
        }
        Some(left)
    }

    fn unary(&mut self) -> Option<Expr> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let e = if self.peek_op("!") {
            self.i += 1;
            self.unary().map(|e| Expr::Not(Box::new(e)))
        } else {
            self.cmp()
        };
        self.depth -= 1;
        e
    }

    fn cmp(&mut self) -> Option<Expr> {
        let left = self.primary()?;
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if self.peek_op(op) {
                self.i += 1;
                let right = self.primary()?;
                return Some(Expr::Cmp(Box::new(left), op, Box::new(right)));
            }
        }
        Some(left)
    }

    fn primary(&mut self) -> Option<Expr> {
        let tok = self.toks.get(self.i)?.clone();
        self.i += 1;
        match tok {
            Tok::Num(n) => Some(Expr::Lit(Datum::Num(n))),
            Tok::Str(s) => Some(Expr::Lit(Datum::Str(s))),
            Tok::Op("(") => {
                let e = self.or()?;
                self.peek_op(")").then(|| self.i += 1)?;
                Some(e)
            }
            Tok::Ident(id) => match id.as_str() {
                "true" => Some(Expr::Lit(Datum::Bool(true))),
                "false" => Some(Expr::Lit(Datum::Bool(false))),
                "null" => Some(Expr::Lit(Datum::Null)),
                "datum" => {
                    if self.peek_op(".") {
                        self.i += 1;
                        match self.toks.get(self.i)? {
                            Tok::Ident(f) => {
                                self.i += 1;
                                Some(Expr::Field(f.clone()))
                            }
                            _ => None,
                        }
                    } else if self.peek_op("[") {
                        self.i += 1;
                        let Tok::Str(f) = self.toks.get(self.i)?.clone() else { return None };
                        self.i += 1;
                        self.peek_op("]").then(|| self.i += 1)?;
                        Some(Expr::Field(f))
                    } else {
                        None
                    }
                }
                _ => None,
            },
            // Unary minus isn't supported, nor any other operator here.
            Tok::Op(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(json: &str) -> Vec<Row> {
        let v = Value::parse(json).unwrap();
        rows_of(v.as_array().unwrap()).unwrap()
    }

    fn ymd(ms: f64) -> (i64, i64, i64) {
        let c = civil(ms);
        (c.year, c.month, c.day)
    }

    #[test]
    fn reads_dates_as_models_write_them() {
        let day = civil_ms(2024, 3, 5, 0, 0, 0, 0.);
        for text in [
            "2024-03-05",
            "2024/03/05",
            "03/05/2024",
            "Mar 5, 2024",
            "5 March 2024",
            "March 5th 2024",
            "Tue, Mar 5 2024",
        ] {
            assert_eq!(parse_time(text), Some(day), "{text}");
        }
        assert_eq!(parse_time("2024-03"), Some(civil_ms(2024, 3, 1, 0, 0, 0, 0.)));
        assert_eq!(parse_time("Mar 2024"), Some(civil_ms(2024, 3, 1, 0, 0, 0, 0.)));
        assert_eq!(parse_time("2024"), Some(civil_ms(2024, 1, 1, 0, 0, 0, 0.)));
        assert_eq!(parse_time("2024-Q3"), Some(civil_ms(2024, 7, 1, 0, 0, 0, 0.)));
        assert_eq!(parse_time("Q2 2023"), Some(civil_ms(2023, 4, 1, 0, 0, 0, 0.)));
        assert_eq!(parse_time("2024-03-05T14:30:00Z"), Some(day + 52_200_000.));
        assert_eq!(parse_time("2024-03-05T16:30:00+02:00"), Some(day + 52_200_000.));
        assert_eq!(parse_time("2024-03-05 14:30"), Some(day + 52_200_000.));
        assert_eq!(parse_time("2024-03-05T14:30:00.500Z"), Some(day + 52_200_500.));
        for bad in [
            "2024-01-01T12:30:05.12345é",
            "2024-01-01T12:00+1é1",
            "",
            "hello",
            "2024-13-01",
            "12",
            "Q5 2024",
            "2024-03-05T99:00",
            "ünïcödé 2024",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(Datum::Num(2021.).time(), Some(civil_ms(2021, 1, 1, 0, 0, 0, 0.)));
    }

    #[test]
    fn civil_round_trips() {
        for days in [-800_000, -1, 0, 59, 365, 11_016, 19_782, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil(0.).weekday, 4);
        assert_eq!(ymd(civil_ms(2024, 14, 1, 0, 0, 0, 0.)), (2025, 2, 1));
        // Huge and odd values don't overflow.
        let _ = civil(f64::MAX);
        let _ = civil(f64::NAN);
        let _ = civil_ms(2020, i64::MAX, i64::MIN, i64::MAX, i64::MAX, i64::MIN, f64::INFINITY);
    }

    #[test]
    fn time_units_cut_and_label() {
        let t = parse_time("2024-08-21T15:45:10Z").unwrap();
        let unit = |s: &str| TimeUnit::parse(s).unwrap();
        assert_eq!(ymd(unit("yearmonth").apply(t)), (2024, 8, 1));
        assert_eq!(ymd(unit("year").apply(t)), (2024, 1, 1));
        assert_eq!(ymd(unit("utcquarter").apply(t)), (2012, 7, 1));
        assert_eq!(ymd(unit("month").apply(t)), (2012, 8, 1));
        assert_eq!(ymd(unit("yearmonthdate").apply(t)), (2024, 8, 21));
        // 21 August 2024 is a Wednesday: Sunday 1 January 2012 + 3.
        assert_eq!(ymd(unit("day").apply(t)), (2012, 1, 4));
        assert_eq!(ymd(unit("yearweek").apply(t)), (2024, 8, 18));
        assert_eq!(civil(unit("hours").apply(t)).hour, 15);
        assert_eq!(unit("yearmonth").format(), "%b %Y");
        assert_eq!(unit("month").format(), "%b");
        assert_eq!(unit("yearmonthdate").format(), "%b %-d, %Y");
        assert_eq!(unit("yearquarter").format(), "Q%q %Y");
        assert!(TimeUnit::parse("fortnight").is_none());
        assert!(TimeUnit::parse("").is_none());
        assert_eq!(ymd(unit("month").next(civil_ms(2024, 12, 1, 0, 0, 0, 0.))), (2025, 1, 1));
    }

    #[test]
    fn aggregates() {
        let vals: Vec<Datum> = [3., 1., 4., 1., 5.].map(Datum::Num).into();
        let mut with_null = vals.clone();
        with_null.push(Datum::Null);
        assert_eq!(Op::Sum.apply(&vals), 14.);
        assert_eq!(Op::Mean.apply(&vals), 2.8);
        assert_eq!(Op::Median.apply(&vals), 3.);
        assert_eq!(Op::Min.apply(&vals), 1.);
        assert_eq!(Op::Max.apply(&vals), 5.);
        assert_eq!(Op::Count.apply(&with_null), 6.);
        assert_eq!(Op::Valid.apply(&with_null), 5.);
        assert_eq!(Op::Distinct.apply(&vals), 4.);
        assert_eq!(Op::Median.apply(&[Datum::Num(1.), Datum::Num(2.)]), 1.5);
        assert!(Op::Mean.apply(&[]).is_nan());
        assert!(Op::parse("argmax").is_err());
    }

    #[test]
    fn filters_fold_and_aggregate_transforms() {
        let data =
            rows(r#"[{"a":"x","b":1,"c":2},{"a":"y","b":5,"c":3},{"a":"x","b":3,"c":null}]"#);
        let t =
            |json: &str| transform(data.clone(), Value::parse(json).unwrap().as_array().unwrap());
        assert_eq!(t(r#"[{"filter":"datum.b > 2"}]"#).unwrap().len(), 2);
        assert_eq!(t(r#"[{"filter":"datum.a == 'x' && !(datum.b >= 3)"}]"#).unwrap().len(), 1);
        assert_eq!(t(r#"[{"filter":"datum['a'] === \"y\" || datum.b < 2"}]"#).unwrap().len(), 2);
        assert_eq!(t(r#"[{"filter":{"field":"b","range":[2,5]}}]"#).unwrap().len(), 2);
        assert_eq!(t(r#"[{"filter":{"field":"a","oneOf":["y"]}}]"#).unwrap().len(), 1);
        assert_eq!(t(r#"[{"filter":{"not":{"field":"c","valid":true}}}]"#).unwrap().len(), 1);
        let folded = t(r#"[{"fold":["b","c"],"as":["k","v"]}]"#).unwrap();
        assert_eq!(folded.len(), 6);
        assert_eq!(folded[1].get("k"), Some(&Datum::Str("c".into())));
        let agg = t(r#"[{"aggregate":[{"op":"sum","field":"b","as":"total"}],"groupby":["a"]}]"#)
            .unwrap();
        assert_eq!(agg.len(), 2);
        assert_eq!(agg[0].get("total"), Some(&Datum::Num(4.)));
        assert!(t(r#"[{"calculate":"datum.b * 2","as":"d"}]"#).unwrap_err().contains("calculate"));
        assert!(
            t(r#"[{"filter":"year(datum.d) > 2000"}]"#).unwrap_err().contains("the expression")
        );
        assert!(t(r#"[{"filter":"datum.b > "}]"#).is_err());
    }

    #[test]
    fn bins_land_on_nice_steps() {
        let (start, step) = Bin::default().layout([0.3, 9.7, 4.2].into_iter()).unwrap();
        assert_eq!((start, step), (0., 1.));
        let (start, step) = Bin { maxbins: 5., step: None }.layout([12., 87.].into_iter()).unwrap();
        assert_eq!((start, step), (0., 20.));
        assert!(Bin::default().layout(std::iter::empty()).is_none());
    }
}
