//! Building JSON values by hand.

use hal_sdk::json::Value;

pub fn string(s: &str) -> Value {
    Value::String(s.to_owned())
}

pub fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}
