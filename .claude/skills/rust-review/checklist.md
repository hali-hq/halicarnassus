# Rust quality checklist

A condensed reviewer's checklist. Ids point to the full text:

- **`C-*`:** the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/checklist.html).
- **`M-*`:** Microsoft's [Pragmatic Rust Guidelines](https://microsoft.github.io/rust-guidelines/)
  (the whole set as one file for agents: <https://microsoft.github.io/rust-guidelines/agents/all.txt>,
  about 34k tokens; fetch it only to quote a rule).

Read the sections the change touches. Each item is a question to ask of the code, not a rule
to apply blindly. [project.md](project.md) overrides anything here.

## Errors and panics

- **Panics are for bugs, errors are for everything else** (M-PANIC-ON-BUG, M-PANIC-IS-STOP).
  - **Errors:** I/O, parsing, CLI output, plugin input and user input return or report errors.
  - **Panics:** reaching a panic should mean the program itself is wrong.
- **`expect` names its invariant** (M-PANIC-MESSAGE). For example,
  `expect("registry lock poisoned")`. Not `expect("failed")`, and not an unexplained `unwrap()`.
- **No silently swallowed errors.** `let _ =`, `.ok()`, `map_err(|_| …)` and `if let Ok(..)`
  with no else branch each need a reason to drop the failure.
  - **Persisting or reporting:** anything that persists data or reports status must log the
    error or return it.
- **Errors keep their cause.** Use `context(..)` or `with_context(..)` in anyhow code rather
  than formatting the error into a new string. Print chains with `{err:#}`.
- **Error type by audience** (M-APP-ERROR, C-GOOD-ERR):
  - **Applications:** `anyhow`.
  - **Library-like APIs:** a type callers can match on.
- **`?` is preferred** over match-and-return boilerplate.
- **Fallible conversions use `TryFrom`/`try_into`**, not `as`.
- **Byte-index string slicing is UTF-8 safe**, with the index coming from the same string's
  `find` or `char_indices`.
- **Indexing `v[i]` on external data** has the bound checked nearby, or uses `get(i)`.

## Ownership, borrowing and allocation

- **Parameters take the weakest form that works.** Prefer `&str` over `&String`, `&[T]` over
  `&Vec<T>`, and `impl AsRef<Path>` where it helps (M-IMPL-ASREF). Take ownership only when the
  value is stored or consumed (C-CALLER-CONTROL).
- **`.clone()` is justified.** It's cheap (`Rc`/`Arc`/`SharedString`), or the borrow can't
  work. A clone added to make the borrow checker quiet usually means the structure is wrong.
- **Shared immutable data uses `Arc<str>`/`Arc<[T]>`/`SharedString`**, not `Arc<String>`, and
  isn't cloned deeply (M-BOX-DST).
- **Hot paths don't allocate per item** (M-HOTPATH, M-MEM-REUSE, M-INITIAL-CAPACITY). Watch
  for `format!` in render loops, `collect` only to iterate again, or `to_string()` for a
  comparison. Use `with_capacity` when the size is known.
- **Iterators over index loops**, unless the index is the point.
- **`Rc<RefCell<..>>`/`Arc<Mutex<..>>`** are a last resort. Is there a clear single owner?

## Types and API design

- **Make illegal states unrepresentable** (C-CUSTOM-TYPE, C-NEWTYPE). Use an enum, not a set of
  bools or `Option`s that have to agree. Use a newtype for ids that mustn't be mixed (thread id
  vs plugin id vs pid).
- **A `bool` or `Option` parameter that changes behavior** reads badly at the call site; use an
  enum or two functions.
- **Common traits are derived where they make sense** (C-COMMON-TRAITS, C-DEBUG): `Debug`
  always, plus `Clone`, `PartialEq`/`Eq`, `Hash` and `Default`.
- **Conversions are `From`/`TryFrom`/`AsRef`** (C-CONV-TRAITS), and ad-hoc ones are named
  `as_`/`to_`/`into_` (C-CONV).
- **Constructors are `new`/`with_…`/`from_…`** (C-CTOR). Use a builder only once there are
  several optional settings (C-BUILDER).
- **Visibility is as narrow as possible:** private, then `pub(crate)`, then `pub`. Each item
  has one canonical path (M-SINGLE-ITEM-PATH, M-NO-GLOB-REEXPORTS).
- **Prefer free functions** when there's no obvious receiver (M-REGULAR-FN).
- **Traits earn their place.** A trait with one impl and no test double is indirection. Use
  generics where the caller picks the type, and `dyn` where the set is open at runtime.
- **`Deref` only on smart pointers** (C-DEREF). No out-parameters (C-NO-OUT).

## Naming

- **RFC 430 casing** (C-CASE). Getters have no `get_` prefix (C-GETTER).
- **Names are short and say what the thing is** (M-SHORT-NAMES). No weasel words: `Manager`,
  `Service`, `Helper`, `Util`, `Data`, `Info` (M-WEASEL-WORDS), unless they really are the best
  word.
- **One concept, one name** across the codebase. Is the new code calling an existing concept
  something new?
- **Booleans read as predicates** (`is_running`, `has_errors`).

## Control flow and idioms

- **`let … else` for early returns.** Use `if let`/`matches!` over `match` with an empty arm,
  and `Option`/`Result` combinators when they're clearer, not as a matter of course.
- **`match` on an enum you own names its variants.** A `_ =>` arm hides new variants.
  - **External enums:** `_` is right for enums from outside you only partly handle, such as CLI
    protocol events.
- **Deep nesting gets flattened** with early returns or a helper with a name.
- **A long function** (more than about 80–100 lines, or several jobs) gets split along seams
  that have names.
- **No dead code, commented-out code or leftover `dbg!`/`println!`.**
- **Magic numbers are named constants** with a comment saying where the value comes from
  (M-DOCUMENTED-MAGIC), especially timeouts, limits and sizes.

## Concurrency and async

- **Every spawned task has an owner.** It's stored, so dropping it cancels it, or it's detached
  on purpose because it must outlive its caller.
- **No blocking in async code or on the UI thread:** no file or network I/O, `std::thread::sleep`,
  long CPU work, or blocking channel `recv` (M-YIELD-POINTS).
- **Locks are held briefly.** Never across `.await`, I/O or a callback that might take the same
  lock. A lock that guards one value means one lock call per access.
- **Channels:** the sender or receiver going away is handled, not unwrapped.
- **"Wait for the next change" takes what the caller saw last** (a version or counter, checked
  under the lock that bumps it). Otherwise a change between two waits is lost until the one
  after it.
- **`Send`/`Sync` come from the types,** not from `unsafe impl` (C-SEND-SYNC, M-TYPES-SEND).
- **Ordering assumptions are written down:** "this runs after X because …"

## Unsafe

- **Every `unsafe` block has a `// SAFETY:` comment** that proves the preconditions, not one
  that restates the call (M-UNSAFE).
- **Is unsafe needed at all?** Is there a safe std or crate API for it?
- **Sound for all inputs** (M-UNSOUND). A safe function that wraps unsafe mustn't be able to
  cause UB, whatever its callers do.
- For any of this, run the `rust-unsafe-audit` skill.

## Docs and comments

- **Modules start with `//!` docs** saying what the module is for and how its pieces fit
  (M-MODULE-DOCS).
- **Public items have a one-line first sentence** of about 15 words (M-FIRST-DOC-SENTENCE).
  Library-like APIs also say `# Errors`, `# Panics` and `# Safety` where they apply
  (C-FAILURE, M-CANONICAL-DOCS).
- **Comments say why,** not what the next line does. Is there a non-obvious constraint, a
  platform quirk or an ordering requirement that isn't written down?
- **No design journals in code** (M-NO-META-DESIGN-DOCUMENTATION): no "we tried X then Y" or
  "previously this…". That history belongs in `docs/history/`.
- **Comments and docs still match the code** after the change. Stale comments are worse than
  none.

## Tests

- **Tricky logic has a unit test:** parsing, protocol handling, layout math, string and UTF-8
  handling, merges, process lifecycle.
- **Tests assert ground truth** (M-TAUTOLOGICAL-TESTS). They check known inputs against known
  outputs, not the implementation's own formula recomputed.
- **Edge cases:** empty input, non-ASCII text, a missing file, a process that already exited.
- **Tests don't depend on the developer's machine:** no real data dir, no running app, no fixed
  sleeps where a condition could be polled with a deadline.

## Dependencies and Cargo

- **A new dependency is worth its weight.** Is it already in the tree, maintained, and
  permissively licensed (C-PERMISSIVE)? Are `default-features = false` and only the needed
  features set, as the rest of `Cargo.toml` does?
- **Pinned git dependencies** (GPUI) are bumped deliberately, with a comment.
- **Features are additive** (M-FEATURES-ADDITIVE). Dev-only features stay dev-only.
- **Prefer static verification** (M-STATIC-VERIFICATION): types, `#[expect]` with a reason over
  `#[allow]` (M-LINT-OVERRIDE-EXPECT), and clippy clean in scope.

## Sources

- Rust API Guidelines: <https://rust-lang.github.io/api-guidelines/>
- Pragmatic Rust Guidelines (Microsoft, MIT):
  <https://microsoft.github.io/rust-guidelines/>, including their agent-specific
  [AI section](https://microsoft.github.io/rust-guidelines/guidelines/ai/)
- Clippy lint list: <https://rust-lang.github.io/rust-clippy/master/>
- Community agent skills reviewed while writing this (none vendored):
  - [leonardomso/rust-skills](https://github.com/leonardomso/rust-skills): a rule index that
    loads rules on demand
  - [awesome-skills/code-review-skill](https://github.com/awesome-skills/code-review-skill):
    a per-language reference file
  - micsapp `rust-review`: modular ownership, errors, concurrency, unsafe and deps passes
