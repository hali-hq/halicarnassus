// compile-flags: --test
// Lints that leave test code alone: nothing here should warn. `--test` keeps the
// `#[cfg(test)]` module and the `#[test]` functions.

#![allow(unused)]

// Proves the header took: without `--test` this stops the build.
#[cfg(not(test))]
compile_error!("compile with --test");

extern crate gpui;

use std::{env::VarError, fs::File, sync::Arc};

use gpui::SharedString;

pub fn non_local_effect(flag: &mut bool) -> Result<(), VarError> {
    *flag = true;
    Err(VarError::NotPresent)
}

#[cfg(test)]
mod tests {
    use super::*;

    // shared_string_from_str_literal
    #[test]
    fn shared_string_from_literal() {
        let _s: SharedString = "label".into();
    }

    // owned_string_into_shared
    #[test]
    fn owned_string_into_arc() {
        let _s: Arc<str> = String::from("label").into();
    }

    // try_io_result
    #[test]
    fn opens_a_file() -> Result<(), Box<dyn std::error::Error>> {
        let _ = File::open("/nonexistent")?;
        Ok(())
    }

    // non_local_effect_before_unhandled_error
    #[test]
    fn checks_the_effect() {
        let mut flag = false;
        assert_eq!(non_local_effect(&mut flag), Err(VarError::NotPresent));
        let _ = non_local_effect(&mut flag);
    }
}
