//! Answering `hal call` before the work is done.
//!
//! A [`Plugin::call`](crate::Plugin::call) method that has started something
//! it can't finish within the call (a network write, say) answers `Ok` with
//! [`line`] as its first line: `hal-pending/1 <result-method> <op-id>`. `hal
//! call` then calls `<your-id> <result-method> <op-id>` for the same caller,
//! about every 250 ms at first and every 2 s later, until that answers
//! anything whose first line isn't a pending one, and prints that answer.
//! The result method answers [`line`] again while the work runs, naming the
//! same method and op (`hal call` keeps asking the first one it got), and
//! the outcome (`Ok` or `Err`) once it's done.
//!
//! After [`DEADLINE_SECS`] from the first call, `hal call` gives up and exits
//! non-zero, printing the last pending answer, that it's still running and
//! the command to check it (`hal call <your-id> <result-method> <op-id>`).
//! So keep the operation's state where the result method finds it later,
//! across a reload too. Lines after the first are yours (what's going on,
//! say) and are printed if `hal call` gives up.
//!
//! If your plugin is removed or turned off meanwhile, `hal call` stops
//! waiting and says so; while it reloads, it asks again later.
//!
//! Only `hal call` waits (from a shell, the `hal` tool, the Local provider).
//! Plugins calling you with `call_plugin`, and remote machines, get the line
//! as it is.

/// What starts the first line of a pending answer.
pub const PREFIX: &str = "hal-pending/1 ";

/// How long `hal call` waits, at most, from the first call (seconds).
pub const DEADLINE_SECS: u64 = 45;

/// The first line of a pending answer: `method` (one of yours) is called
/// with `op` as its only argument. Neither may be empty or hold whitespace,
/// and `method` doesn't start with `-`; otherwise the line is printed as it
/// is and nothing waits.
pub fn line(method: &str, op: &str) -> String {
    debug_assert!(valid(method, op), "not a pending line: {method:?} {op:?}");
    format!("{PREFIX}{method} {op}")
}

/// Whether [`line`] would make a line `hal call` waits on.
pub fn valid(method: &str, op: &str) -> bool {
    let word = |w: &str| !w.is_empty() && !w.contains(char::is_whitespace);
    word(method) && word(op) && !method.starts_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_the_line_hal_call_waits_on() {
        assert_eq!(line("issue-result", "op-1"), "hal-pending/1 issue-result op-1");
        assert!(!valid("issue result", "op"));
        assert!(!valid("r", ""));
        assert!(!valid("--r", "op"));
    }
}
