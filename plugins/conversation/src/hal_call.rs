//! Calls of the `hal` tool (`mcp__hal__hal`), drawn as what they do. How a
//! call reads is `hal_sdk::hal_call`, shared with the phone apps; this adds
//! what only the Mac has: the input as the SDK's JSON, the app's icon, and
//! plugin names from the host.

use hal_sdk::json::Value;

pub use hal_sdk::hal_call::{APP, TOOL, command_line, words_from_summary};
use hal_sdk::hal_call::{HalCall, describe, plugin_matches};

/// The icon every call's row has: the app's own.
pub const ICON: &str = "halicarnassus";

/// The command's words, from the tool's input (`{"args": [...]}`).
pub fn words(input: &Value) -> Option<Vec<String>> {
    let args = input.get("args")?.as_array()?;
    Some(args.iter().map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned)).collect())
}

/// [`describe`], naming plugins as the app does (the first match, like
/// `hal call` itself picks one).
pub fn describe_in_app(words: &[String]) -> HalCall {
    describe(words, &|given| {
        hal_sdk::host::plugins().into_iter().find(|p| plugin_matches(&p.id, given)).map(|p| p.name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_input() {
        let input = Value::parse(r#"{"args": ["call", "tasks", "list", 3]}"#).unwrap();
        assert_eq!(words(&input).unwrap(), ["call", "tasks", "list", "3"]);
        assert_eq!(words(&Value::parse(r#"{"args": "x"}"#).unwrap()), None);
    }
}
