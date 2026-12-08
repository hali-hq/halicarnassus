//! A small JSON value with parsing and printing, plus [`Persist`] for saving
//! plugin state across hot reloads.
//!
//! The SDK deliberately doesn't use serde: its derive macros and build scripts
//! are compiled for the Mac, which needs Xcode. Without them a plugin builds
//! with nothing but Rust's WebAssembly target. Derive [`Persist`] with
//! [`persist!`](crate::persist) and [`persist_enum!`](crate::persist_enum):
//!
//! ```ignore
//! #[derive(Default)]
//! struct State { query: String, pinned: Vec<String>, tab: Tab, cache: Vec<u8> }
//! persist!(State { query, pinned, tab });   // `cache` isn't saved
//!
//! #[derive(Default, Clone, Copy, PartialEq)]
//! enum Tab { #[default] Plugins, Layout }
//! persist_enum!(Tab { Plugins, Layout });
//! ```

use std::collections::{BTreeMap, HashMap};

/// A JSON value. `Display` writes it compactly; [`Value::parse`] reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// Any number (JSON has one kind; see [`Persist`] for integers).
    Number(f64),
    /// A string, unescaped.
    String(String),
    /// `[…]`.
    Array(Vec<Value>),
    /// `{…}`, its keys sorted.
    Object(BTreeMap<String, Value>),
}

impl Value {
    /// An object's field. None if it has no such key or isn't an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(map) => map.get(key),
            _ => None,
        }
    }
    /// The string, if it is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    /// The number, if it is one.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }
    /// The bool, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    /// The items, if it's an array.
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    /// The fields, if it's an object.
    pub fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }
    /// Whether it's `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Indented JSON, for showing to people.
    pub fn pretty(&self) -> String {
        fn go(v: &Value, depth: usize, out: &mut String) {
            let pad = |d: usize| "  ".repeat(d);
            match v {
                Value::Array(items) if !items.is_empty() => {
                    out.push_str("[\n");
                    for (i, item) in items.iter().enumerate() {
                        out.push_str(&pad(depth + 1));
                        go(item, depth + 1, out);
                        out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                    }
                    out.push_str(&pad(depth));
                    out.push(']');
                }
                Value::Object(map) if !map.is_empty() => {
                    out.push_str("{\n");
                    for (i, (k, item)) in map.iter().enumerate() {
                        out.push_str(&pad(depth + 1));
                        out.push_str(&Value::String(k.clone()).to_string());
                        out.push_str(": ");
                        go(item, depth + 1, out);
                        out.push_str(if i + 1 < map.len() { ",\n" } else { "\n" });
                    }
                    out.push_str(&pad(depth));
                    out.push('}');
                }
                other => out.push_str(&other.to_string()),
            }
        }
        let mut out = String::new();
        go(self, 0, &mut out);
        out
    }

    /// Parse JSON text. None if it isn't JSON, or nests arrays and objects
    /// more than [`MAX_DEPTH`] deep. A lone UTF-16 surrogate escape
    /// (`\ud800` with no low half after it) becomes U+FFFD.
    pub fn parse(text: &str) -> Option<Value> {
        let mut p = Parser { s: text.as_bytes(), i: 0, depth: 0 };
        let value = p.value()?;
        p.ws();
        (p.i == p.s.len()).then_some(value)
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) if n.is_finite() => {
                if n.fract() == 0. && n.abs() < 1e15 {
                    write!(f, "{}", *n as i64)
                } else {
                    write!(f, "{n}")
                }
            }
            Value::Number(_) => f.write_str("null"),
            Value::String(s) => write_string(f, s),
            Value::Array(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
            Value::Object(map) => {
                f.write_str("{")?;
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write_string(f, k)?;
                    write!(f, ":{v}")?;
                }
                f.write_str("}")
            }
        }
    }
}

fn write_string(f: &mut std::fmt::Formatter<'_>, s: &str) -> std::fmt::Result {
    f.write_str("\"")?;
    for c in s.chars() {
        match c {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if (c as u32) < 0x20 => write!(f, "\\u{:04x}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}

/// How deep [`Value::parse`] lets arrays and objects nest: deeper text is
/// refused rather than recursing until the stack overflows.
pub const MAX_DEPTH: usize = 512;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    /// Arrays and objects open around the current value.
    depth: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn eat(&mut self, lit: &str) -> bool {
        if self.s[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.ws();
        match *self.s.get(self.i)? {
            b'n' => self.eat("null").then_some(Value::Null),
            b't' => self.eat("true").then_some(Value::Bool(true)),
            b'f' => self.eat("false").then_some(Value::Bool(false)),
            b'"' => self.string().map(Value::String),
            b'[' | b'{' => {
                if self.depth >= MAX_DEPTH {
                    return None;
                }
                self.depth += 1;
                let value = if self.s[self.i] == b'[' { self.array() } else { self.object() };
                self.depth -= 1;
                value
            }
            _ => self.number(),
        }
    }

    fn array(&mut self) -> Option<Value> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.eat("]") {
            return Some(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            if self.eat("]") {
                return Some(Value::Array(items));
            }
            if !self.eat(",") {
                return None;
            }
        }
    }

    fn object(&mut self) -> Option<Value> {
        self.i += 1;
        let mut map = BTreeMap::new();
        self.ws();
        if self.eat("}") {
            return Some(Value::Object(map));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            if !self.eat(":") {
                return None;
            }
            map.insert(key, self.value()?);
            self.ws();
            if self.eat("}") {
                return Some(Value::Object(map));
            }
            if !self.eat(",") {
                return None;
            }
        }
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.i;
        while self.i < self.s.len()
            && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok().map(Value::Number)
    }

    fn string(&mut self) -> Option<String> {
        if !self.eat("\"") {
            return None;
        }
        let mut out = String::new();
        loop {
            let start = self.i;
            while self.i < self.s.len() && !matches!(self.s[self.i], b'"' | b'\\') {
                self.i += 1;
            }
            out.push_str(std::str::from_utf8(&self.s[start..self.i]).ok()?);
            match *self.s.get(self.i)? {
                b'"' => {
                    self.i += 1;
                    return Some(out);
                }
                _ => {
                    self.i += 1;
                    let c = *self.s.get(self.i)?;
                    self.i += 1;
                    match c {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let mut code = self.hex4()?;
                            // A surrogate pair, only when a low half follows:
                            // any other escape after a lone high half is its
                            // own character.
                            if (0xd800..0xdc00).contains(&code)
                                && let Some(low) = self.low_surrogate()
                            {
                                code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return None,
                    }
                }
            }
        }
    }

    /// A `\uDC00`–`\uDFFF` escape next, consumed; nothing consumed if not.
    fn low_surrogate(&mut self) -> Option<u32> {
        let rest = self.s.get(self.i..self.i + 6)?;
        let hex = std::str::from_utf8(rest.strip_prefix(b"\\u")?).ok()?;
        let low = u32::from_str_radix(hex, 16).ok().filter(|c| (0xdc00..0xe000).contains(c))?;
        self.i += 6;
        Some(low)
    }

    fn hex4(&mut self) -> Option<u32> {
        let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
        self.i += 4;
        u32::from_str_radix(hex, 16).ok()
    }
}

// ---- Persist ---------------------------------------------------------------------

/// Convert to and from a JSON [`Value`]. Implemented for common types; use
/// [`persist!`](crate::persist) / [`persist_enum!`](crate::persist_enum) for
/// your own.
///
/// Numbers go through `f64`, as JSON numbers do: a `u64`, `i64`, `usize` or
/// `isize` beyond ±2^53 comes back rounded, and reading one saturates at the
/// type's bounds (a negative number reads as 0 for unsigned types). Store
/// bigger ones (ids, hashes, nanosecond times) as strings.
pub trait Persist: Sized {
    /// Write it as JSON.
    fn to_json(&self) -> Value;
    /// Read it back. None if `value` isn't the right shape.
    fn from_json(value: &Value) -> Option<Self>;
}

impl Persist for Value {
    fn to_json(&self) -> Value {
        self.clone()
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(value.clone())
    }
}

impl Persist for String {
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
    fn from_json(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }
}

impl Persist for bool {
    fn to_json(&self) -> Value {
        Value::Bool(*self)
    }
    fn from_json(value: &Value) -> Option<Self> {
        value.as_bool()
    }
}

macro_rules! persist_number {
    ($($t:ty),*) => {$(
        impl Persist for $t {
            fn to_json(&self) -> Value {
                Value::Number(*self as f64)
            }
            // `allow`, not `expect`: the `f64` instance has no cast to lint.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "saturating on purpose, as the trait docs say: an out-of-range number \
                          keeps a value instead of resetting its field or dropping out of a list"
            )]
            fn from_json(value: &Value) -> Option<Self> {
                value.as_f64().map(|n| n as $t)
            }
        }
    )*};
}
persist_number!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64);

impl<T: Persist> Persist for Option<T> {
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, Persist::to_json)
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(if value.is_null() { None } else { T::from_json(value) })
    }
}

impl<T: Persist> Persist for Vec<T> {
    fn to_json(&self) -> Value {
        Value::Array(self.iter().map(Persist::to_json).collect())
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(value.as_array()?.iter().filter_map(T::from_json).collect())
    }
}

impl<T: Persist + Ord> Persist for std::collections::BTreeSet<T> {
    fn to_json(&self) -> Value {
        Value::Array(self.iter().map(Persist::to_json).collect())
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(value.as_array()?.iter().filter_map(T::from_json).collect())
    }
}

impl<T: Persist> Persist for BTreeMap<String, T> {
    fn to_json(&self) -> Value {
        Value::Object(self.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(
            value
                .as_object()?
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), T::from_json(v)?)))
                .collect(),
        )
    }
}

impl<T: Persist> Persist for HashMap<String, T> {
    fn to_json(&self) -> Value {
        Value::Object(self.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
    }
    fn from_json(value: &Value) -> Option<Self> {
        Some(
            value
                .as_object()?
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), T::from_json(v)?)))
                .collect(),
        )
    }
}

impl<A: Persist, B: Persist> Persist for (A, B) {
    fn to_json(&self) -> Value {
        Value::Array(vec![self.0.to_json(), self.1.to_json()])
    }
    fn from_json(value: &Value) -> Option<Self> {
        let items = value.as_array()?;
        Some((A::from_json(items.first()?)?, B::from_json(items.get(1)?)?))
    }
}

/// Implement [`Persist`] for a struct by listing the fields to save. The
/// struct must be `Default`; unlisted fields get their default on restore.
#[macro_export]
macro_rules! persist {
    ($ty:ty { $($field:ident),* $(,)? }) => {
        impl $crate::json::Persist for $ty {
            fn to_json(&self) -> $crate::json::Value {
                let mut map = ::std::collections::BTreeMap::new();
                $(map.insert(stringify!($field).to_owned(), $crate::json::Persist::to_json(&self.$field));)*
                $crate::json::Value::Object(map)
            }
            fn from_json(value: &$crate::json::Value) -> Option<Self> {
                let _map = value.as_object()?;
                #[allow(unused_mut, reason = "a struct with no fields never assigns to `out`")]
                let mut out = <$ty as ::core::default::Default>::default();
                $(if let Some(v) = _map.get(stringify!($field)).and_then($crate::json::Persist::from_json) {
                    out.$field = v;
                })*
                Some(out)
            }
        }
    };
}

/// Implement [`Persist`] for a field-less enum (saved by variant name).
#[macro_export]
macro_rules! persist_enum {
    ($ty:ty { $($variant:ident),* $(,)? }) => {
        impl $crate::json::Persist for $ty {
            fn to_json(&self) -> $crate::json::Value {
                $crate::json::Value::String(match self {
                    $(Self::$variant => stringify!($variant),)*
                }.to_owned())
            }
            fn from_json(value: &$crate::json::Value) -> Option<Self> {
                match value.as_str()? {
                    $(stringify!($variant) => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default, Debug, PartialEq)]
    struct State {
        name: String,
        tags: Vec<String>,
        count: u32,
        pinned: Option<String>,
        skipped: u8,
    }
    crate::persist!(State { name, tags, count, pinned });

    #[test]
    fn round_trips_json() {
        let text = r#"{"a":[1,2.5,-3e2,true,null],"b":"q\"uo\\te é 😀\n","c":{}}"#;
        let value = Value::parse(text).unwrap();
        assert_eq!(value.get("b").unwrap().as_str().unwrap(), "q\"uo\\te é 😀\n");
        assert_eq!(Value::parse(&value.to_string()).unwrap(), value);
        assert!(Value::parse("{\"a\":}").is_none());
    }

    #[test]
    fn persists_structs() {
        let state =
            State { name: "x".into(), tags: vec!["a".into()], count: 3, pinned: None, skipped: 9 };
        let back = State::from_json(&Value::parse(&state.to_json().to_string()).unwrap()).unwrap();
        assert_eq!(back, State { skipped: 0, ..state });
    }

    #[test]
    fn out_of_range_numbers_saturate() {
        let read = |text: &str| u8::from_json(&Value::parse(text).unwrap());
        assert_eq!(read("-1"), Some(0));
        assert_eq!(read("300"), Some(u8::MAX));
        assert_eq!(read("2.9"), Some(2));
        assert_eq!(read("\"7\""), None, "not a number");
        // The field saturates too, rather than falling back to its default.
        let state = State::from_json(&Value::parse(r#"{"name":"x","count":1e12}"#).unwrap());
        assert_eq!(state, Some(State { name: "x".into(), count: u32::MAX, ..State::default() }));
    }

    #[test]
    fn joins_only_real_surrogate_pairs() {
        let s = |text: &str| Value::parse(text).unwrap().as_str().unwrap().to_owned();
        assert_eq!(s(r#""😀""#), "😀");
        // A lone high half doesn't swallow the escape after it.
        assert_eq!(s(r#""\ud83dA""#), "\u{fffd}A");
        assert_eq!(s(r#""\ud83d\n""#), "\u{fffd}\n");
        assert_eq!(s(r#""\ud83d""#), "\u{fffd}");
        assert_eq!(s(r#""\ude00""#), "\u{fffd}");
    }

    #[test]
    fn refuses_nesting_past_the_limit() {
        let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(Value::parse(&nested(MAX_DEPTH)).is_some());
        assert!(Value::parse(&nested(MAX_DEPTH + 1)).is_none());
        assert!(Value::parse(&"{\"a\":".repeat(100_000)).is_none());
        let objects = format!("{}1{}", "{\"a\":".repeat(MAX_DEPTH), "}".repeat(MAX_DEPTH));
        assert!(Value::parse(&objects).is_some());
    }
}
