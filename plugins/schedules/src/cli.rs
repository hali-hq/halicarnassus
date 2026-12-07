//! `hal call schedules …`: what Claude can do with schedules, and the skill
//! that teaches it.

use crate::{
    Schedules, cron,
    store::{self, Schedule},
};
use hal_sdk::*;

pub const SKILL_DESCRIPTION: &str = "Use when the user wants a prompt run on a schedule or on \
     a recurring basis (every morning, every 30 minutes, weekdays at 9, a cron expression), or asks \
     to list, change, pause, run or remove scheduled prompts.";

pub const SKILL_BODY: &str = r#"# Schedules

The Schedules plugin runs a prompt on a schedule: each run is a new background thread, nested
in the sidebar under a thread named after the schedule. Runs are unattended; their system
prompt asks the agent to start the final reply with `ALERT:` when the user should look, and only
then (or when a run fails or waits on a prompt) does the user get a notification. The user
manages schedules in the Schedules pane (⌘K › Schedules).

Run these with the `hal` tool: `{"args": ["call", "schedules", "<method>", …]}`, one word or
value per item (a prompt with spaces is one item).

## Methods

- `list`: every schedule with its id, timing, state, next run and last result.
- `show <schedule>`: one schedule in full, with its recent runs and their threads.
- `add --name <name> --when <when> --prompt <prompt> [options]`: make one. Prints its id.
- `edit <schedule> [options]`: change one; only the options given change.
- `remove <schedule>`: delete it. Its run threads stay.
- `run <schedule>`: run it now (doesn't count toward `--count`).
- `pause <schedule>`, `resume <schedule>`; `pause-all`, `resume-all`.
- `check <when>`: say whether a timing parses and when it would next run.

`<schedule>` is its id (`s-…`) or its exact name.

## When (`--when`)

Short forms: `every 15m`, `every 2h` (steps that divide the hour or day evenly), `hourly`, `daily 9:00`, `weekdays 9:00`,
`weekends 10:30`, `mon,wed,fri 18:30`. Or a 5-field cron expression in local time:
`"30 8 * * 1-5"` (minute hour day month weekday). Times are 24-hour. Check one with `check`
first when unsure.

Once, on a date: `jan 20 9:00`, `20 january 9:00`, `on 2027-01-20 9:00`, `jan 20 2027 9:00`.
Without a year it's the next one to come; it's kept with its year (`on 2027-01-20 09:00`).
Once, after a while: `in 30m`, `in 2 hours`, `in 1h 30m`, `in 3 days`, counted from when it's
saved and kept as the time that works out to (to the minute). A
one-off runs once and then turns itself off. If the app is closed then, it runs when the app is
next open, unless `--skip-late` says to skip it when it's more than a day late.

## Options

- `--cwd <folder>`: where runs start. Defaults to your thread's folder. From a chat with no
  project, each run is a new chat with no project, in a new folder of its own (so no
  `--worktree`); `--cwd` makes it run in that folder instead.
- `--model <model>`, `--effort <level>`: e.g. `haiku` and `low` for a cheap frequent check.
  `<provider>:<model>` runs on another agent provider.
- `--account <id>` with `--model`: which of that provider's accounts runs it (`hal models`
  lists them). Without it, a schedule runs on the provider's `main` account. An account that's
  gone fails the run rather than running on another.
- Runs always start in auto mode (there's no `--mode`). Your own thread's deny and ask rules
  go with them, and you can't make, change, run or resume a schedule at all if your rules deny
  or ask for `hal thread new`; the user can, in the pane. Nobody is there to answer prompts,
  so a run that asks waits (and the user is notified).
- `--allow <rule>`, `--deny <rule>`, `--ask <rule>`: permission rules in Claude Code's syntax
  (`Bash(git push:*)`), repeatable. `Bash(git push:*)` is denied by default
  (`--no-default-deny` drops it). Your own thread's deny and ask rules are always added.
  On `edit`, giving any of these replaces that list.
- `--worktree` / `--no-worktree`: each run in a new git worktree of the folder's repository,
  so runs that change code don't touch the checkout.
- `--skip-late` / `--no-skip-late`: skip, rather than catch up, a run missed by more than a
  day while the app was closed or this device was asleep (logged as missed either way).
- `--keep <n>`: run threads kept in the sidebar (default 10); older ones are archived.
- `--count <n>`: stop after this many scheduled runs. `--until <YYYY-MM-DD>`: stop after that
  day. `--no-count`, `--no-until` clear them.
- `--paused`: make it paused.
- `--name`, `--when`, `--prompt` on `edit` change those.

Write prompts that stand on their own: each run starts fresh with no memory of the last, so
say what to check, where, and what's worth an `ALERT:`.
"#;

/// `hal call schedules <method> …`.
pub fn call(
    p: &mut Schedules,
    method: &str,
    args: &[String],
    caller: &Caller,
) -> Result<String, String> {
    check_launch_authority(caller, method, || {
        matches!(host::capability("threads"), CapabilityState::Allowed)
    })?;
    match method {
        "list" => Ok(list(p)),
        "show" | "history" => {
            let ix = find(p, args.first())?;
            Ok(show(p, ix))
        }
        "add" => add(p, args, caller),
        "edit" => {
            let ix = find(p, args.first())?;
            edit(p, ix, &args[1..], caller)
        }
        "remove" | "delete" => {
            let ix = find(p, args.first())?;
            let name = p.list[ix].name.clone();
            p.remove(ix);
            Ok(format!("Removed “{name}”. Its run threads stay in the sidebar."))
        }
        "run" => {
            let ix = find(p, args.first())?;
            Limits::of(caller).allow(&p.list[ix])?;
            let run = p.run_now(ix);
            Ok(match run {
                Some(r) if r.status == store::Status::Running => {
                    format!(
                        "Started a run of “{}”: thread {}.",
                        p.list[ix].name,
                        r.thread.unwrap_or_default()
                    )
                }
                Some(r)
                    if r.status == store::Status::Skipped || r.status == store::Status::Error =>
                {
                    format!("Didn't run “{}”: {}", p.list[ix].name, r.note)
                }
                _ => format!(
                    "Starting a run of “{}” (its sidebar thread is being made).",
                    p.list[ix].name
                ),
            })
        }
        "pause" | "resume" => {
            let ix = find(p, args.first())?;
            if method == "resume" {
                Limits::of(caller).allow(&p.list[ix])?;
            }
            p.set_enabled(ix, method == "resume");
            Ok(format!(
                "{} “{}”.",
                if method == "resume" { "Resumed" } else { "Paused" },
                p.list[ix].name
            ))
        }
        "pause-all" => {
            p.set_paused(true);
            Ok("Paused every schedule.".into())
        }
        "resume-all" => {
            let limits = Limits::of(caller);
            for s in p.list.iter().filter(|s| s.enabled) {
                limits.allow(s).map_err(|err| format!("“{}”: {err}", s.name))?;
            }
            p.set_paused(false);
            Ok("Schedules run again.".into())
        }
        "check" => {
            let text = args.join(" ");
            let (now, offset) = (host::now(), host::utc_offset());
            let when = cron::parse_when(&text, now, offset)?;
            let times = cron::upcoming(&when, now, offset, 5);
            match (times.as_slice(), when.is_once()) {
                ([], true) => Err(format!("“{text}” has passed.")),
                ([], false) => Err(format!("“{text}” never comes up.")),
                ([once], true) => {
                    Ok(format!("“{text}” runs once, {once} (kept as “{}”).", when.canonical(&text)))
                }
                _ => Ok(format!("“{text}” next runs: {}.", times.join(", "))),
            }
        }
        "help" => Ok(SKILL_BODY.to_owned()),
        _ => Err(format!(
            "No method “{method}”. Methods: list, show, add, edit, remove, run, pause, resume, pause-all, \
             resume-all, check, help."
        )),
    }
}

fn find(p: &Schedules, key: Option<&String>) -> Result<usize, String> {
    let key = key.ok_or("Say which schedule (its id or name).")?;
    p.find(key).ok_or_else(|| format!("No schedule “{key}”. `list` shows them."))
}

fn list(p: &Schedules) -> String {
    if p.list.is_empty() {
        return "No schedules yet.".into();
    }
    let (now, offset) = (host::now(), host::utc_offset());
    let mut out = String::new();
    if p.paused {
        out.push_str("Everything is paused (pause-all).\n");
    }
    for s in &p.list {
        let state = if s.enabled {
            "on".to_owned()
        } else {
            s.ended.clone().unwrap_or_else(|| "paused".into())
        };
        let next = p.next_run(s).map_or_else(|| "-".into(), |t| cron::label(t, now, offset));
        let last = p.runs.iter().rev().find(|r| r.schedule == s.id);
        let last = last.map_or_else(
            || "never ran".into(),
            |r| format!("{} {}", r.status.name(), cron::label(r.at, now, offset)),
        );
        out.push_str(&format!(
            "{}  “{}”  {}  [{state}]  next: {next}  last: {last}\n",
            s.id, s.name, s.when
        ));
    }
    out
}

fn show(p: &Schedules, ix: usize) -> String {
    let s = &p.list[ix];
    let (now, offset) = (host::now(), host::utc_offset());
    let mut out = format!("{} “{}”\n", s.id, s.name);
    let line = |out: &mut String, k: &str, v: &str| out.push_str(&format!("  {k}: {v}\n"));
    line(&mut out, "when", &s.when);
    line(&mut out, "folder", s.folder());
    line(
        &mut out,
        "state",
        &if s.enabled { "on".into() } else { s.ended.clone().unwrap_or_else(|| "paused".into()) },
    );
    if let Some(next) = p.next_run(s) {
        line(&mut out, "next", &cron::label(next, now, offset));
    }
    line(&mut out, "model", s.model.as_deref().unwrap_or("default"));
    if let Some(account) = &s.account {
        line(&mut out, "account", account);
    }
    if let Some(e) = &s.effort {
        line(&mut out, "effort", e);
    }
    line(&mut out, "worktree", if s.worktree { "yes, a new one per run" } else { "no" });
    if s.skip_late {
        line(&mut out, "missed runs", "skipped when more than a day late");
    }
    for (k, rules) in [("allow", &s.allow), ("deny", &s.deny), ("ask", &s.ask)] {
        if !rules.is_empty() {
            line(&mut out, k, &rules.join(", "));
        }
    }
    line(&mut out, "keep", &s.keep.to_string());
    if let Some(n) = s.remaining {
        line(&mut out, "runs left", &n.to_string());
    }
    if let Some(u) = s.until {
        line(&mut out, "until", &cron::date(u, offset));
    }
    if let Some(h) = &s.header {
        line(&mut out, "sidebar thread", h);
    }
    out.push_str(&format!("  prompt:\n{}\n", indent(&s.prompt)));
    let runs: Vec<_> = p.runs.iter().rev().filter(|r| r.schedule == s.id).take(10).collect();
    if runs.is_empty() {
        out.push_str("  No runs yet.\n");
    } else {
        out.push_str("  Recent runs:\n");
        for r in runs {
            out.push_str(&format!(
                "    {}  {}{}  {}{}\n",
                cron::label(r.at, now, offset),
                r.status.name(),
                if r.by_hand { " (by hand)" } else { "" },
                r.thread.as_deref().map(|t| format!("thread {t}  ")).unwrap_or_default(),
                r.note
            ));
        }
    }
    out
}

fn indent(text: &str) -> String {
    text.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
}

/// Options given to `add` or `edit`.
#[derive(Default)]
struct Opts {
    name: Option<String>,
    when: Option<String>,
    prompt: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    /// `--account`: None not given; Some("") cleared.
    account: Option<String>,
    effort: Option<String>,
    worktree: Option<bool>,
    skip_late: Option<bool>,
    allow: Option<Vec<String>>,
    deny: Option<Vec<String>>,
    ask: Option<Vec<String>>,
    no_default_deny: bool,
    keep: Option<u32>,
    /// None: not given (unchanged); Some(None): cleared (`--no-count`,
    /// `--no-until`); Some(Some(_)): set.
    count: Option<Option<u32>>,
    until: Option<Option<u64>>,
    paused: bool,
}

fn parse_opts(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{flag} needs a value."));
        let push =
            |list: &mut Option<Vec<String>>, v: String| list.get_or_insert_with(Vec::new).push(v);
        match flag.as_str() {
            "--name" => o.name = Some(value()?),
            "--when" => o.when = Some(value()?),
            "--prompt" => o.prompt = Some(value()?),
            "--cwd" => o.cwd = Some(value()?),
            "--model" => o.model = Some(value()?),
            "--account" => o.account = Some(value()?.trim().to_owned()),
            "--effort" => o.effort = Some(value()?),
            "--mode" => {
                return Err("There's no --mode: runs always start in auto mode. Limit them \
                            with --deny or --ask rules."
                    .into());
            }
            "--worktree" => o.worktree = Some(true),
            "--no-worktree" => o.worktree = Some(false),
            "--skip-late" => o.skip_late = Some(true),
            "--no-skip-late" => o.skip_late = Some(false),
            "--allow" => push(&mut o.allow, value()?),
            "--deny" => push(&mut o.deny, value()?),
            "--ask" => push(&mut o.ask, value()?),
            "--no-default-deny" => o.no_default_deny = true,
            "--keep" => o.keep = Some(number(&value()?, "--keep")?),
            "--count" => o.count = Some(Some(number(&value()?, "--count")?.max(1))),
            "--no-count" => o.count = Some(None),
            "--until" => o.until = Some(Some(cron::parse_date_end(&value()?, host::utc_offset())?)),
            "--no-until" => o.until = Some(None),
            "--paused" => o.paused = true,
            other => return Err(format!("Unknown option “{other}”. `help` lists them.")),
        }
    }
    Ok(o)
}

fn number(text: &str, flag: &str) -> Result<u32, String> {
    text.trim().parse().map_err(|_| format!("{flag} takes a number, not “{text}”."))
}

/// What a calling thread may hand to unattended runs. A thread mustn't get
/// round its own limits by scheduling work: the runs keep its deny and ask
/// rules, and a thread barred from
/// starting threads (`hal(thread new)`) can't start runs either. `hal call`
/// itself needs no approval, so these are the only checks.
#[derive(Default)]
struct Limits {
    /// Both empty when not called from a thread (a script, the user's
    /// terminal).
    deny: Vec<String>,
    ask: Vec<String>,
}

impl Limits {
    fn of(caller: &Caller) -> Limits {
        let Some(t) = caller.thread.as_deref().and_then(host::thread) else {
            return Limits::default();
        };
        Limits { deny: t.rules.deny, ask: t.rules.ask }
    }

    /// Whether the calling thread may make, change or start runs of `s`.
    fn allow(&self, s: &Schedule) -> Result<(), String> {
        // Denied, or only with the user's say: either way, not unattended.
        if self.deny.iter().chain(&self.ask).any(|r| covers_thread_new(r)) {
            return Err("This thread may not start threads unasked (its rules deny or ask for \
                        `hal thread new`), so it can't start scheduled runs either. The user \
                        can, in the Schedules pane."
                .into());
        }
        let missing: Vec<&String> = (self.deny.iter().filter(|r| !s.deny.contains(r)))
            .chain(self.ask.iter().filter(|r| !s.ask.contains(r)))
            .collect();
        if !missing.is_empty() {
            let missing: Vec<&str> = missing.iter().map(|r| r.as_str()).collect();
            return Err(format!(
                "Its runs would drop this thread's rules ({}). `edit` it from here to add them.",
                missing.join(", ")
            ));
        }
        Ok(())
    }

    /// Add the calling thread's deny and ask rules to `s`.
    fn impose(&self, s: &mut Schedule) {
        add_missing(&mut s.deny, self.deny.clone());
        add_missing(&mut s.ask, self.ask.clone());
    }
}

/// Whether a permission rule covers `hal thread new`, in the grammar the
/// host reads `hal` rules in (`src/plugins/hal_rules.rs`): `hal` or
/// `mcp__hal__hal` alone (every command), `hal(<words>)` or
/// `mcp__hal__hal(<words>)` (commands starting with those words), and
/// `Bash(hal <words>…)` with `hal` or the CLI's path. A `*` after a word lets
/// it go on (`hal(thread n*)`). Where the host would read a rule more
/// narrowly (a `Bash` rule without a wildcard is the exact command), this
/// still counts it: refusing too much is safe here, too little isn't.
fn covers_thread_new(rule: &str) -> bool {
    let rule = rule.trim();
    let words = if rule == "hal" || rule == "mcp__hal__hal" {
        ""
    } else if let Some(inner) = ["hal(", "mcp__hal__hal("]
        .iter()
        .find_map(|tool| rule.strip_prefix(tool))
        .and_then(|r| r.strip_suffix(')'))
    {
        inner
    } else if let Some(inner) = rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) {
        // The program first: `hal`, or the CLI by its path.
        let (program, rest) = inner.trim().split_once(' ').unwrap_or_else(|| (inner.trim(), ""));
        let program = program.trim_end_matches(":*").trim_end_matches('*');
        if program != "hal" && !program.ends_with("/hal") {
            return false;
        }
        rest
    } else {
        return false;
    };
    // `:*` and a lone `*` at the end: anything after the words.
    let words = words.trim().trim_end_matches(":*").trim();
    let words: Vec<&str> = words.split_whitespace().filter(|w| *w != "*").collect();
    if words.len() > 2 {
        return false;
    }
    words.iter().zip(["thread", "new"]).all(|(rule_word, word)| match rule_word.strip_suffix('*') {
        Some(start) => word.starts_with(start),
        None => *rule_word == word,
    })
}

fn add_missing(list: &mut Vec<String>, more: Vec<String>) {
    for rule in more {
        if !list.contains(&rule) {
            list.push(rule);
        }
    }
}

pub const DEFAULT_DENY: &str = "Bash(git push:*)";

/// The account `--account` gives a schedule running `model`: only with a
/// model, and an id in form. The app checks it against that provider's
/// accounts when a run starts, and fails the run rather than use another.
fn account_for(model: Option<&str>, account: Option<String>) -> Result<Option<String>, String> {
    let Some(account) = account.filter(|a| !a.is_empty()) else { return Ok(None) };
    if model.is_none_or(str::is_empty) {
        return Err("--account goes with --model: name the model too.".into());
    }
    let valid = account.len() <= 32
        && account.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && account.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(format!("“{account}” isn't an account id (`hal models` lists them)."));
    }
    Ok(Some(account))
}

fn add(p: &mut Schedules, args: &[String], caller: &Caller) -> Result<String, String> {
    let o = parse_opts(args)?;
    let mut deny = o.deny.unwrap_or_default();
    if !o.no_default_deny {
        add_missing(&mut deny, vec![DEFAULT_DENY.to_owned()]);
    }
    let limits = Limits::of(caller);
    // Made from a chat with no project: so is each run, in a new folder.
    let projectless = o.cwd.is_none() && from_projectless(caller);
    let account = account_for(o.model.as_deref(), o.account)?;
    let mut s = Schedule {
        account,
        name: o.name.ok_or("Give it a name (--name).")?,
        when: o.when.ok_or("Say when it runs (--when).")?,
        prompt: o.prompt.ok_or("Give it a prompt (--prompt).")?,
        cwd: if projectless { String::new() } else { o.cwd.unwrap_or_else(|| caller.cwd.clone()) },
        projectless,
        model: o.model.filter(|m| !m.is_empty()),
        effort: o.effort.filter(|e| !e.is_empty()),
        worktree: o.worktree.unwrap_or(false),
        skip_late: o.skip_late.unwrap_or(false),
        allow: o.allow.unwrap_or_default(),
        deny,
        ask: o.ask.unwrap_or_default(),
        keep: o.keep.unwrap_or(store::DEFAULT_KEEP),
        remaining: o.count.flatten(),
        until: o.until.flatten(),
        enabled: !o.paused,
        ..Default::default()
    };
    limits.impose(&mut s);
    limits.allow(&s)?;
    let id = p.put(s)?;
    let ix = p.index(&id).ok_or("It went missing.")?;
    let next = p.next_run(&p.list[ix]).map(|t| cron::label(t, host::now(), host::utc_offset()));
    Ok(format!(
        "Made {id} “{}”{}.",
        p.list[ix].name,
        next.map(|n| format!(", next run {n}")).unwrap_or_else(|| ", paused".into())
    ))
}

fn edit(p: &mut Schedules, ix: usize, args: &[String], caller: &Caller) -> Result<String, String> {
    let o = parse_opts(args)?;
    let mut s = p.list[ix].clone();
    if let Some(v) = o.name {
        s.name = v;
    }
    if let Some(v) = o.when {
        s.when = v;
    }
    if let Some(v) = o.prompt {
        s.prompt = v;
    }
    // A folder makes it an ordinary schedule, running there.
    if let Some(v) = o.cwd {
        s.cwd = v;
        s.projectless = false;
    }
    // A new model drops the account unless one comes with it: an account
    // is never carried to another provider.
    if o.model.is_some() || o.account.is_some() {
        let model = o.model.clone().or_else(|| s.model.clone());
        s.account = account_for(model.as_deref(), o.account.clone())?;
    }
    if let Some(v) = o.model {
        s.model = Some(v).filter(|m| !m.is_empty());
    }
    if let Some(v) = o.effort {
        s.effort = Some(v).filter(|e| !e.is_empty());
    }
    if let Some(v) = o.worktree {
        s.worktree = v;
    }
    if let Some(v) = o.skip_late {
        s.skip_late = v;
    }
    if let Some(v) = o.allow {
        s.allow = v;
    }
    if let Some(v) = o.deny {
        s.deny = v;
        if !o.no_default_deny {
            add_missing(&mut s.deny, vec![DEFAULT_DENY.to_owned()]);
        }
    }
    if let Some(v) = o.ask {
        s.ask = v;
    }
    let limits = Limits::of(caller);
    limits.impose(&mut s);
    if let Some(v) = o.keep {
        s.keep = v;
    }
    if let Some(v) = o.count {
        s.remaining = v;
    }
    if let Some(v) = o.until {
        s.until = v;
    }
    if o.paused {
        s.enabled = false;
    }
    // Pausing is always allowed; anything that leaves it running answers to
    // the caller's limits.
    if s.enabled {
        limits.allow(&s)?;
    }
    p.put(s)?;
    Ok(format!("Updated “{}”.\n{}", p.list[ix].name, show(p, ix)))
}

/// A saved schedule can launch later under the built-in's authority, even
/// after its project is closed. Check the calling plugin before saving or
/// dispatching it, regardless of its folder.
fn check_launch_authority(
    caller: &Caller,
    method: &str,
    has_grant: impl FnOnce() -> bool,
) -> Result<(), String> {
    // Pausing or removing a single schedule also calls `tick`, which can
    // launch another schedule that's due. Pausing all prevents those runs.
    if caller.plugin.is_some()
        && matches!(
            method,
            "add" | "edit" | "remove" | "delete" | "run" | "pause" | "resume" | "resume-all"
        )
        && !has_grant()
    {
        return Err(
            "The calling plugin needs the threads grant to change or start scheduled runs.".into(),
        );
    }
    Ok(())
}

/// Whether `caller` is a chat with no project (or, not from a thread, runs
/// in one's folder): a schedule it makes runs as such chats.
fn from_projectless(caller: &Caller) -> bool {
    let chats = host::projectless().threads;
    if chats.is_empty() {
        return false;
    }
    let folders: Vec<String> = match caller.thread {
        Some(_) => Vec::new(),
        None => {
            host::threads().into_iter().filter(|t| chats.contains(&t.id)).map(|t| t.cwd).collect()
        }
    };
    is_projectless_caller(caller.thread.as_deref(), &caller.cwd, &chats, &folders)
}

/// [`from_projectless`]'s rule: the calling thread is one of `chats`, or,
/// with no thread, `cwd` is in one of their `folders`.
fn is_projectless_caller(
    thread: Option<&str>,
    cwd: &str,
    chats: &[String],
    folders: &[String],
) -> bool {
    match thread {
        Some(t) => chats.iter().any(|c| c == t),
        None => folders.iter().any(|f| {
            let f = f.trim_end_matches('/');
            !f.is_empty()
                && cwd.strip_prefix(f).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hal_sdk::json::Persist;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn an_account_needs_a_model_and_a_well_formed_id() {
        let model = Some("hal.claude:opus");
        assert_eq!(account_for(model, Some("work".into())), Ok(Some("work".into())));
        assert_eq!(account_for(model, None), Ok(None));
        assert_eq!(account_for(model, Some(String::new())), Ok(None), "cleared");
        assert!(account_for(None, Some("work".into())).unwrap_err().contains("--model"));
        assert!(account_for(model, Some("Work Two".into())).is_err());
        let o = parse_opts(&args(&["--model", "hal.claude:opus", "--account", " work "])).unwrap();
        assert_eq!(o.account.as_deref(), Some("work"));
    }

    #[test]
    fn parses_options() {
        let o = parse_opts(&args(&[
            "--name",
            "CI",
            "--when",
            "weekdays 9:00",
            "--prompt",
            "check CI",
            "--deny",
            "Bash(rm:*)",
            "--deny",
            "WebFetch",
            "--worktree",
            "--keep",
            "3",
            "--no-count",
        ]))
        .unwrap();
        assert_eq!(o.name.as_deref(), Some("CI"));
        assert_eq!(o.deny, Some(vec!["Bash(rm:*)".to_owned(), "WebFetch".to_owned()]));
        assert_eq!(o.worktree, Some(true));
        assert_eq!(o.keep, Some(3));
        assert_eq!(o.count, Some(None));
        // `--mode` is gone, and says so.
        let err = parse_opts(&args(&["--mode", "plan"])).err().unwrap();
        assert!(err.contains("auto"), "{err}");
        assert!(parse_opts(&args(&["--name"])).is_err());
        assert!(parse_opts(&args(&["--frobnicate"])).is_err());
    }

    #[test]
    fn knows_rules_that_bar_new_threads() {
        for rule in [
            "hal",
            "hal(*)",
            "hal(thread)",
            "hal(thread new)",
            "hal(thread new:*)",
            "hal(thread n*)",
            "hal(th*)",
            "mcp__hal__hal",
            "mcp__hal__hal(thread new)",
            "Bash(hal thread new:*)",
            "Bash(hal thread new)",
            "Bash(hal:*)",
            "Bash(hal *)",
            "Bash(/Applications/Halicarnassium.app/Contents/MacOS/hal thread new:*)",
        ] {
            assert!(covers_thread_new(rule), "{rule}");
        }
        for rule in [
            "hal(thread send)",
            "hal(call)",
            "halt",
            "hal(threads)",
            "hal(thread new extra)",
            "mcp__hal__hal(status)",
            "Bash(git push:*)",
            "Bash(halt thread new)",
            "Bash(hal status)",
        ] {
            assert!(!covers_thread_new(rule), "{rule}");
        }
        // Ask rules bar it too.
        let asking = Limits { ask: vec!["hal(thread new)".into()], ..Default::default() };
        let s = Schedule { ask: vec!["hal(thread new)".into()], ..Default::default() };
        assert!(asking.allow(&s).is_err());
    }

    #[test]
    fn a_chat_with_no_project_is_told_by_its_thread_or_its_folder() {
        let chats = vec!["chat".to_owned()];
        let folders = vec!["/data/scratch/abc".to_owned()];
        // From a thread: whether it's one of them.
        assert!(is_projectless_caller(Some("chat"), "/anywhere", &chats, &[]));
        assert!(!is_projectless_caller(Some("t1"), "/data/scratch/abc", &chats, &[]));
        // Not from a thread: whether it runs in one's folder.
        assert!(is_projectless_caller(None, "/data/scratch/abc", &chats, &folders));
        assert!(is_projectless_caller(None, "/data/scratch/abc/sub", &chats, &folders));
        assert!(!is_projectless_caller(None, "/data/scratch/abcd", &chats, &folders));
        assert!(!is_projectless_caller(None, "/Users/me/app", &chats, &folders));
    }

    #[test]
    fn limits_hold_for_threads_only() {
        let s = Schedule::default();
        // Not from a thread: the user's own terminal or a script.
        assert!(Limits::default().allow(&s).is_ok());
        let barred = Limits { deny: vec!["hal(thread new)".into()], ..Default::default() };
        assert!(barred.allow(&s).is_err());
        let strict = Limits { deny: vec!["Bash(rm:*)".into()], ..Default::default() };
        assert!(strict.allow(&s).is_err());
        let mut kept = s;
        strict.impose(&mut kept);
        assert!(strict.allow(&kept).is_ok());
    }

    #[test]
    fn plugin_launch_authority_is_checked_before_a_schedule_can_run_after_restart() {
        let caller =
            Caller { plugin: Some("example.scheduler".into()), thread: None, cwd: "/repo".into() };
        for method in ["add", "edit", "resume", "resume-all", "run", "pause", "remove", "delete"] {
            assert!(check_launch_authority(&caller, method, || false).is_err(), "{method}");
        }
        for method in ["list", "pause-all"] {
            assert!(check_launch_authority(&caller, method, || panic!("no launch")).is_ok());
        }
        let now = 1_795_694_400;
        let schedule = Schedule {
            id: "s-demo".into(),
            name: "Example".into(),
            cwd: caller.cwd.clone(),
            prompt: "Check the project".into(),
            when: "hourly".into(),
            enabled: true,
            anchor: now,
            ..Default::default()
        };
        let mut persisted = Vec::new();
        let rejected = check_launch_authority(&caller, "add", || false)
            .map(|()| persisted.push(schedule.clone()));
        assert!(rejected.is_err());
        let mut restarted = Schedules::default();
        assert!(persisted.is_empty());
        let due = now + 3600;
        assert!(!restarted.run_due(due, 0, |_, _| panic!("no schedule was saved")));
        check_launch_authority(&caller, "add", || true).unwrap();
        persisted.push(schedule);

        let saved = persisted.to_json().to_string();
        restarted.list = Vec::<Schedule>::from_json(&json::Value::parse(&saved).unwrap()).unwrap();
        assert!(!restarted.run_due(now, 0, |_, _| panic!("the schedule is not due yet")));
        let mut launches = Vec::new();
        assert!(restarted.run_due(due, 0, |schedules, ix| {
            launches.push(schedules.list[ix].cwd.clone());
            true
        }));
        assert_eq!(launches, ["/repo"]);
        assert!(!restarted.run_due(due, 0, |_, _| panic!("already launched")));

        let agent = Caller { plugin: None, thread: Some("thread".into()), cwd: "/repo".into() };
        assert!(
            check_launch_authority(&agent, "add", || panic!("agent rules are separate")).is_ok()
        );
    }
}
