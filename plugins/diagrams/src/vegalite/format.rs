//! Numbers and times as text: the d3-format and d3-time-format subsets
//! Vega-Lite specs use (`format`), and the defaults for ticks and tooltips.

use super::data::civil;
use std::fmt::Write as _;

/// Digits grouped by thousands: `1234567.5` is `1,234,567.5`.
fn group(int: &str) -> String {
    let digits: Vec<char> = int.chars().collect();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*c);
    }
    out
}

/// `n` to `decimals` places, grouped by thousands when `comma`.
fn fixed(n: f64, decimals: usize, comma: bool) -> String {
    let text = format!("{:.*}", decimals.min(20), n.abs());
    let (int, frac) = text.split_once('.').map_or((text.as_str(), ""), |(i, f)| (i, f));
    let int = if comma { group(int) } else { int.to_owned() };
    let sign = if n < 0. && text.chars().any(|c| matches!(c, '1'..='9')) { "−" } else { "" };
    if frac.is_empty() { format!("{sign}{int}") } else { format!("{sign}{int}.{frac}") }
}

fn trim_zeros(text: String) -> String {
    if !text.contains('.') {
        return text;
    }
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_owned()
}

/// A number as a tooltip or label shows it when nothing says how: grouped
/// by thousands, up to 6 significant digits, no trailing zeros.
pub fn plain_number(n: f64) -> String {
    if !n.is_finite() {
        return "—".into();
    }
    if n != 0. && (n.abs() >= 1e15 || n.abs() < 1e-6) {
        return format!("{n:.3e}");
    }
    let magnitude = if n == 0. { 0 } else { n.abs().log10().floor() as i32 };
    let decimals = (5 - magnitude).clamp(0, 10) as usize;
    trim_zeros(fixed(n, decimals, true))
}

/// A number in SI-ish short form: 1.5K, 20M, 3B.
pub fn compact(n: f64, decimals: Option<usize>) -> String {
    let abs = n.abs();
    let (div, suffix) = if abs >= 1e12 {
        (1e12, "T")
    } else if abs >= 1e9 {
        (1e9, "B")
    } else if abs >= 1e6 {
        (1e6, "M")
    } else if abs >= 1e3 {
        (1e3, "K")
    } else {
        (1., "")
    };
    let value = n / div;
    let text = match decimals {
        Some(d) => fixed(value, d, false),
        None => trim_zeros(fixed(value, 2, false)),
    };
    format!("{text}{suffix}")
}

/// A d3 number format (`,.0f`, `.1%`, `$,.2f`, `.2s`, `~s`, `d`, `,`).
/// None when it isn't one.
pub fn number(spec: &str, n: f64) -> Option<String> {
    let mut s = spec.trim();
    if s.len() > 40 {
        return None;
    }
    if !n.is_finite() {
        return Some("—".into());
    }
    // [[fill]align][sign][symbol][0][width][,][.precision][~][type]
    let mut chars = s.chars();
    if let (Some(_), Some(a)) = (chars.next(), chars.next())
        && matches!(a, '<' | '>' | '^' | '=')
    {
        s = &s[s.char_indices().nth(2).map_or(s.len(), |(i, _)| i)..];
    } else if s.starts_with(['<', '>', '^', '=']) {
        s = &s[1..];
    }
    let mut plus = false;
    if let Some(rest) = s.strip_prefix(['+', '-', '(', ' ']) {
        plus = s.starts_with('+');
        s = rest;
    }
    let mut currency = false;
    if let Some(rest) = s.strip_prefix('$') {
        currency = true;
        s = rest;
    } else if let Some(rest) = s.strip_prefix('#') {
        s = rest;
    }
    let s = s.trim_start_matches('0').trim_start_matches(|c: char| c.is_ascii_digit());
    let (comma, s) = match s.strip_prefix(',') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (precision, s) = match s.strip_prefix('.') {
        Some(rest) => {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            (Some(digits.parse::<usize>().unwrap_or(20).min(20)), &rest[digits.len()..])
        }
        None => (None, s),
    };
    let (trim, s) = match s.strip_prefix('~') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let body = match s {
        "f" => fixed(n, precision.unwrap_or(6), comma),
        "d" => fixed(n.round(), 0, comma),
        "%" => format!("{}%", fixed(n * 100., precision.unwrap_or(6), comma)),
        "p" => format!("{}%", significant(n * 100., precision.unwrap_or(6), comma)),
        "e" => format!("{:.*e}", precision.unwrap_or(6), n),
        "s" => si(n, precision.unwrap_or(6)),
        "r" | "g" => significant(n, precision.unwrap_or(6), comma),
        "" => match precision {
            Some(p) => trim_zeros(significant(n, p, comma)),
            None => {
                let text = plain_number(n);
                if comma { text } else { text.replace(',', "") }
            }
        },
        "x" => format!("{:x}", n.round() as i64),
        "X" => format!("{:X}", n.round() as i64),
        "b" => format!("{:b}", n.round() as i64),
        "o" => format!("{:o}", n.round() as i64),
        "c" => n.to_string(),
        _ => return None,
    };
    let body = if trim { trim_number(&body) } else { body };
    let body = if currency {
        match body.strip_prefix('−') {
            Some(rest) => format!("−${rest}"),
            None => format!("${body}"),
        }
    } else {
        body
    };
    Some(if plus && n >= 0. { format!("+{body}") } else { body })
}

/// Trailing zeros dropped from the number in `text` (`1.50%` is `1.5%`).
fn trim_number(text: &str) -> String {
    let end = text.rfind(|c: char| c.is_ascii_digit()).map_or(0, |i| i + 1);
    let (num, suffix) = text.split_at(end);
    format!("{}{suffix}", trim_zeros(num.to_owned()))
}

fn significant(n: f64, digits: usize, comma: bool) -> String {
    let digits = digits.clamp(1, 21) as i32;
    if n == 0. {
        return fixed(0., (digits - 1) as usize, comma);
    }
    let magnitude = n.abs().log10().floor() as i32;
    let decimals = (digits - 1 - magnitude).clamp(0, 20) as usize;
    let scale = 10f64.powi(magnitude + 1 - digits);
    fixed((n / scale).round() * scale, decimals, comma)
}

/// d3's `s`: SI prefix, `digits` significant digits.
fn si(n: f64, digits: usize) -> String {
    const PREFIXES: [(i32, &str); 9] = [
        (-12, "p"),
        (-9, "n"),
        (-6, "µ"),
        (-3, "m"),
        (0, ""),
        (3, "k"),
        (6, "M"),
        (9, "G"),
        (12, "T"),
    ];
    if n == 0. {
        return significant(0., digits, false);
    }
    let exp = (n.abs().log10().floor() as i32).div_euclid(3).clamp(-4, 4) * 3;
    let (_, prefix) = PREFIXES.iter().find(|(e, _)| *e == exp).copied().unwrap_or((0, ""));
    format!("{}{prefix}", significant(n / 10f64.powi(exp), digits, false))
}

/// Tick labels for a numeric axis whose ticks are `step` apart: in full
/// below 10,000, compact (10K, 2.5M) on an axis that reaches it.
pub fn tick_number(n: f64, step: f64, reach: f64) -> String {
    let decimals = |unit: f64| {
        if step <= 0. || !step.is_finite() {
            return 0;
        }
        (-(step / unit).log10().floor()).clamp(0., 10.) as usize
    };
    if reach >= 10_000. {
        let unit = if reach >= 1e12 {
            1e12
        } else if reach >= 1e9 {
            1e9
        } else if reach >= 1e6 {
            1e6
        } else {
            1e3
        };
        let abs = n.abs();
        // Each tick in its own unit (0, 500K, 1M), to the step's precision.
        let own = if abs >= 1e12 {
            1e12
        } else if abs >= 1e9 {
            1e9
        } else if abs >= 1e6 {
            1e6
        } else if abs >= 1e3 {
            1e3
        } else {
            unit
        };
        return if n == 0. { "0".into() } else { compact(n, Some(decimals(own))) };
    }
    fixed(n, decimals(1.), true)
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAY_NAMES: [&str; 7] =
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// A time (ms, UTC) in a d3 time format: `%Y %y %m %d %e %b %B %a %A %H %I
/// %M %S %L %p %q %j %%`, with `%-d` style padding flags.
pub fn time(spec: &str, ms: f64) -> String {
    let c = civil(ms);
    let mut out = String::new();
    let mut chars = spec.chars().take(100);
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let mut code = chars.next();
        let mut pad = true;
        if matches!(code, Some('-' | '_' | '0')) {
            pad = code != Some('-');
            code = chars.next();
        }
        let two = |n: i64| if pad { format!("{n:02}") } else { n.to_string() };
        let month = MONTH_NAMES.get((c.month - 1).clamp(0, 11) as usize).copied().unwrap_or("");
        let day = DAY_NAMES.get(c.weekday.clamp(0, 6) as usize).copied().unwrap_or("");
        match code {
            Some('Y') => out.push_str(&c.year.to_string()),
            Some('y') => out.push_str(&two(c.year.rem_euclid(100))),
            Some('m') => out.push_str(&two(c.month)),
            Some('d') => out.push_str(&two(c.day)),
            Some('e') => out.push_str(&c.day.to_string()),
            Some('b') => out.push_str(month.get(..3).unwrap_or(month)),
            Some('B') => out.push_str(month),
            Some('a') => out.push_str(day.get(..3).unwrap_or(day)),
            Some('A') => out.push_str(day),
            Some('H') => out.push_str(&two(c.hour)),
            Some('I') => out.push_str(&two((c.hour + 11) % 12 + 1)),
            Some('M') => out.push_str(&two(c.minute)),
            Some('S') => out.push_str(&two(c.second)),
            Some('L') => {
                write!(out, "{:03.0}", c.ms.floor()).ok();
            }
            Some('p') => out.push_str(if c.hour < 12 { "AM" } else { "PM" }),
            Some('q') => out.push_str(&((c.month - 1) / 3 + 1).to_string()),
            Some('j') => {
                let doy = super::data::days_from_civil(c.year, c.month, c.day)
                    - super::data::days_from_civil(c.year, 1, 1)
                    + 1;
                if pad {
                    write!(out, "{doy:03}").ok();
                } else {
                    write!(out, "{doy}").ok();
                }
            }
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// A time as a tooltip shows it when nothing says how: the date, and the
/// clock time when there is one.
pub fn plain_time(ms: f64) -> String {
    let c = civil(ms);
    if c.hour == 0 && c.minute == 0 && c.second == 0 {
        if c.day == 1 && c.month == 1 {
            return time("%Y", ms);
        }
        if c.day == 1 {
            return time("%b %Y", ms);
        }
        return time("%b %-d, %Y", ms);
    }
    time("%b %-d, %Y %H:%M", ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vegalite::data::civil_ms;

    #[test]
    fn d3_number_formats() {
        let f = |spec: &str, n: f64| number(spec, n).unwrap();
        assert_eq!(f(",.0f", 1234567.89), "1,234,568");
        assert_eq!(f(".1%", 0.256), "25.6%");
        assert_eq!(f("$,.2f", 1234.5), "$1,234.50");
        assert_eq!(f("$,.2f", -3.), "−$3.00");
        assert_eq!(f(".2s", 1_500_000.), "1.5M");
        assert_eq!(f("~s", 1_500_000.), "1.5M");
        assert_eq!(f(".3~s", 42_000.), "42k");
        assert_eq!(f("d", 41.6), "42");
        assert_eq!(f(",", 9876543.), "9,876,543");
        assert_eq!(f("+.1f", 2.), "+2.0");
        assert_eq!(f(".0%", 1.), "100%");
        assert_eq!(f(".2~f", 1.5), "1.5");
        assert_eq!(f(".3r", 0.012345), "0.0123");
        assert!(number("garbage!", 1.).is_none());
        assert!(number(".999999999999999999999f", 1.).is_some());
    }

    #[test]
    fn tick_labels_go_compact_past_ten_thousand() {
        assert_eq!(tick_number(2000., 1000., 8000.), "2,000");
        assert_eq!(tick_number(0.25, 0.05, 1.), "0.25");
        assert_eq!(tick_number(20_000., 10_000., 60_000.), "20K");
        assert_eq!(tick_number(1_500_000., 500_000., 3_000_000.), "1.5M");
        assert_eq!(tick_number(500_000., 500_000., 3_000_000.), "500K");
        assert_eq!(tick_number(0., 500_000., 3_000_000.), "0");
        assert_eq!(tick_number(-40., 20., 100.), "−40");
    }

    #[test]
    fn plain_numbers() {
        assert_eq!(plain_number(1234.5), "1,234.5");
        assert_eq!(plain_number(0.1 + 0.2), "0.3");
        assert_eq!(plain_number(-7.), "−7");
        assert_eq!(plain_number(f64::NAN), "—");
        assert_eq!(compact(2_500_000., None), "2.5M");
    }

    #[test]
    fn d3_time_formats() {
        let t = civil_ms(2024, 3, 5, 14, 7, 9, 0.);
        assert_eq!(time("%b %-d, %Y", t), "Mar 5, 2024");
        assert_eq!(time("%Y-%m-%d %H:%M:%S", t), "2024-03-05 14:07:09");
        assert_eq!(time("%B %e %a %I%p Q%q", t), "March 5 Tue 02PM Q1");
        assert_eq!(time("100%% %", t), "100% %");
        assert_eq!(time("%S.%L", civil_ms(2024, 3, 5, 14, 7, 9, 5.7)), "09.005");
        assert_eq!(time("%L", civil_ms(2024, 3, 5, 14, 7, 9, 999.)), "999");
        assert_eq!(plain_time(civil_ms(2024, 3, 1, 0, 0, 0, 0.)), "Mar 2024");
        assert_eq!(plain_time(t), "Mar 5, 2024 14:07");
    }
}
