//! Building JSON values by hand.

use hal_sdk::json::Value;

pub fn string(s: &str) -> Value {
    Value::String(s.to_owned())
}

/// A JSON number as a count: negative and NaN as 0, past `u64::MAX` as it.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped first; `as` from f64 saturates"
)]
pub fn count(n: f64) -> u64 {
    if n.is_nan() || n <= 0. { 0 } else { n.min(u64::MAX as f64) as u64 }
}

pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}
