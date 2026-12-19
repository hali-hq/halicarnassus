//! Allowance alerts: when a bucket that a live run uses has less left than
//! the warn threshold, its coordinator hears it once per bucket and reset
//! window, with each role's next usable model. This module decides what is
//! low and writes the message; `lib.rs` checks at checkpoints and sends.

use std::fmt::Write as _;

use hal_sdk::allowance::{Bucket, Source, State};

use crate::{
    resolve::{Verdict, World},
    store::{Candidate, Roles},
};

/// A model a thread of the run runs on, and its role.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Used {
    pub role: Option<String>,
    /// Qualified (`hal.claude:opus`).
    pub model: String,
    /// `None`: its provider's default.
    pub account: Option<String>,
}

/// A bucket under the threshold, and the roles of the run on it.
#[derive(Clone, Debug)]
pub struct Low<'a> {
    pub source: &'a Source,
    pub bucket: &'a Bucket,
    pub roles: Vec<String>,
}

/// Whether `bucket` of `source` limits `model` on `account`.
fn limits(
    world: &World,
    source: &Source,
    bucket: &Bucket,
    model: &str,
    account: Option<&str>,
) -> bool {
    let provider = model.split_once(':').map_or("", |(p, _)| p);
    if source.origin != "direct"
        || source.provider != provider.strip_prefix("hal.").unwrap_or(provider)
    {
        return false;
    }
    let default = world.accounts_of(model).and_then(|l| l.resolve(None)).map(|a| a.id.as_str());
    if source.account_id.as_deref() != account.or(default) {
        return false;
    }
    let value = world.model(model).map(|m| m.value.as_str());
    bucket.limits(model) || value.is_some_and(|v| bucket.limits(v))
}

/// The buckets the run's threads use that have less than `warn` percent
/// left. A failed reading, or a window that has passed since the reading,
/// says nothing.
pub fn low<'a>(used: &[Used], world: &'a World, roles: &Roles) -> Vec<Low<'a>> {
    let warn = f64::from(roles.warn) / 100.;
    let mut out = Vec::new();
    for source in &world.sources {
        if matches!(source.state, State::Error(_) | State::NotApplicable(_) | State::NeedsSetup(_))
        {
            continue;
        }
        for (_, bucket) in source.buckets() {
            if bucket.remaining >= warn || bucket.window_passed(source.fetched_at, world.now) {
                continue;
            }
            let on: Vec<&Used> = used
                .iter()
                .filter(|u| limits(world, source, bucket, &u.model, u.account.as_deref()))
                .collect();
            if on.is_empty() {
                continue;
            }
            // In the order of the role list.
            let roles: Vec<String> = roles
                .roles
                .iter()
                .filter(|r| on.iter().any(|u| u.role.as_deref() == Some(&r.id)))
                .map(|r| r.id.clone())
                .collect();
            out.push(Low { source, bucket, roles });
        }
    }
    out
}

/// Role `role`'s first model that isn't on a low bucket and has more than
/// `warn` left (or an unknown allowance), with what it has left.
pub fn next_model(
    role: &str,
    roles: &Roles,
    world: &World,
    low: &[Low],
) -> Option<(Candidate, String)> {
    let warn = f64::from(roles.warn) / 100.;
    roles.get(role)?.candidates.iter().find_map(|c| {
        let on_low =
            low.iter().any(|l| limits(world, l.source, l.bucket, &c.model, c.account.as_deref()));
        match world.judge(c) {
            _ if on_low => None,
            Verdict::Left(share, _) if share >= warn => {
                Some((c.clone(), crate::resolve::says(&Verdict::Left(share, None))))
            }
            Verdict::Unknown(_) => Some((c.clone(), "allowance unknown".to_owned())),
            _ => None,
        }
    })
}

/// A thread of the run at a check, the coordinator first.
#[derive(Clone, Debug, Default)]
pub struct Member {
    pub id: String,
    pub running: bool,
    /// It waits on the user: a prompt, or a question its turn ended on.
    pub waits: bool,
    /// What it runs on, when that's known.
    pub used: Option<Used>,
}

/// What to do at a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing low that the coordinator wasn't told of, or nobody to tell:
    /// it's archived or deleted, or its run is over.
    Nothing,
    /// The coordinator asks the user something: tell it after the answer.
    Hold,
    /// Send `text`, then keep `keys` (see [`warned_key`]).
    Send { text: String, keys: Vec<String> },
}

/// What says `coordinator` was told of `l` in its window: the reset time,
/// else the reset as the provider wrote it.
pub fn warned_key(coordinator: &str, l: &Low) -> String {
    let window = match (l.bucket.resets_at, &l.bucket.resets_label) {
        (Some(at), _) => at.to_string(),
        (None, Some(label)) => label.clone(),
        (None, None) => String::new(),
    };
    format!("warned:{coordinator}:{}:{}:{window}", l.source.id, l.bucket.id)
}

/// What to do for `coordinator`, whose run is `family` (empty when it's
/// gone). `warned` says whether a [`warned_key`] is kept.
pub fn plan(
    coordinator: &str,
    family: &[Member],
    world: &World,
    roles: &Roles,
    warned: impl Fn(&str) -> bool,
) -> Plan {
    let Some(head) = family.first().filter(|m| m.id == coordinator) else { return Plan::Nothing };
    if !family.iter().any(|m| m.running || m.waits) {
        return Plan::Nothing;
    }
    let used: Vec<Used> = family.iter().filter_map(|m| m.used.clone()).collect();
    let low: Vec<Low> = low(&used, world, roles)
        .into_iter()
        .filter(|l| !warned(&warned_key(coordinator, l)))
        .collect();
    if low.is_empty() {
        return Plan::Nothing;
    }
    if head.waits {
        return Plan::Hold;
    }
    Plan::Send {
        text: message(&low, roles, world),
        keys: low.iter().map(|l| warned_key(coordinator, l)).collect(),
    }
}

/// "2 d 8 h", "3 h 5 min", "12 min".
fn span(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (d, h) {
        (0, 0) => format!("{} min", m.max(1)),
        (0, h) => format!("{h} h {m} min"),
        (d, h) => format!("{d} d {h} h"),
    }
}

/// The message to the coordinator, for every low bucket at once.
pub fn message(low: &[Low], roles: &Roles, world: &World) -> String {
    let mut out = String::from(
        "Allowance alert from the app. Ask the user before you change a model. Workers that run \
         now keep their model.",
    );
    for l in low {
        let name = world
            .providers
            .name(&format!("hal.{}", l.source.provider))
            .unwrap_or(&l.source.provider);
        // The account by its name in the app, and only when there are
        // several: a reading's own account text can be an email address.
        let account = hal_sdk::accounts::of(&world.accounts, &format!("hal.{}", l.source.provider))
            .filter(|list| list.several())
            .and_then(|list| list.list.iter().find(|a| Some(&a.id) == l.source.account_id.as_ref()))
            .map(|a| format!(" ({})", a.name))
            .unwrap_or_default();
        let resets = match (l.bucket.resets_at, &l.bucket.resets_label) {
            (Some(at), _) => format!(" and resets in {}", span(at.saturating_sub(world.now))),
            (None, Some(label)) => format!(". {label}"),
            (None, None) => String::new(),
        };
        write!(
            out,
            "\n\n{name}{account} {}: {} left{resets}.",
            l.bucket.label,
            hal_sdk::allowance::percent(l.bucket.remaining)
        )
        .ok();
        for id in &l.roles {
            let Some(role) = roles.get(id) else { continue };
            match next_model(id, roles, world, low) {
                Some((c, left)) => {
                    let mut flag = format!("--role {id} --model {}", c.model);
                    if let Some(effort) = &c.effort {
                        write!(flag, " --effort {effort}").ok();
                    }
                    if let Some(account) = &c.account {
                        write!(flag, " --account {account}").ok();
                    }
                    write!(
                        out,
                        "\n- {} uses it. Its next usable model is {} ({left}). To use it, start the role's next workers with `{flag}`.",
                        role.title,
                        world.label(&c)
                    )
                    .ok();
                }
                None => {
                    write!(out, "\n- {} uses it. It has no other usable model.", role.title).ok();
                }
            }
        }
        if l.roles.is_empty() {
            out.push_str("\n- Threads of this run without a role use it.");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use hal_sdk::{ModelInfo, accounts::Accounts, allowance::Group, models::Providers};

    use super::*;
    use crate::store::COORDINATOR;

    const NOW: u64 = 1_000_000;

    fn world(sources: Vec<Source>) -> World {
        let model = |value: &str, name: &str| ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: vec!["medium".into(), "high".into()],
        };
        World {
            models: vec![
                model("hal.claude:opus", "Opus 5.5"),
                model("hal.codex:gpt-6.3-astra", "GPT-6.3-Astra"),
            ],
            providers: Providers::new(
                [("hal.claude", "Claude Code"), ("hal.codex", "Codex")]
                    .map(|(a, b)| (a.to_owned(), b.to_owned())),
            ),
            accounts: vec![
                Accounts::parse(
                    "hal.claude",
                    r#"{"default":"personal","list":[{"id":"personal","name":"Personal"},{"id":"work","name":"Work"}]}"#,
                )
                .unwrap(),
            ],
            sources,
            now: NOW,
        }
    }

    fn source(provider: &str, account: Option<&str>, remaining: f64, models: &[&str]) -> Source {
        let bucket = Bucket {
            id: "weekly".into(),
            label: "weekly".into(),
            remaining,
            resets_at: Some(NOW + 2 * 86_400 + 8 * 3600),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            ..Bucket::default()
        };
        Source {
            account_id: account.map(str::to_owned),
            state: State::Ok,
            fetched_at: Some(NOW - 60),
            groups: vec![Group { buckets: vec![bucket], ..Group::default() }],
            ..Source::new(format!("{provider}:{account:?}"), provider, "direct")
        }
    }

    fn roles() -> Roles {
        let mut roles = Roles::default();
        let cand = |model: &str, account: Option<&str>| Candidate {
            model: model.into(),
            effort: Some("high".into()),
            account: account.map(str::to_owned),
        };
        roles.get_mut("code-reviewer").unwrap().candidates =
            vec![cand("hal.codex:gpt-6.3-astra", None), cand("hal.claude:opus", Some("personal"))];
        roles.get_mut("design-challenger").unwrap().candidates =
            vec![cand("hal.codex:gpt-6.3-astra", None)];
        roles
    }

    fn used(role: &str, model: &str, account: Option<&str>) -> Used {
        Used { role: Some(role.into()), model: model.into(), account: account.map(str::to_owned) }
    }

    #[test]
    fn a_low_bucket_names_its_roles_their_next_model_and_the_flag() {
        let w = world(vec![
            source("codex", None, 0.18, &[]),
            source("claude", Some("personal"), 0.82, &[]),
        ]);
        let roles = roles();
        let run = [
            used("code-reviewer", "hal.codex:gpt-6.3-astra", None),
            used("design-challenger", "hal.codex:gpt-6.3-astra", None),
            used("builder", "hal.claude:opus", None),
        ];
        let low = low(&run, &w, &roles);
        assert_eq!(low.len(), 1, "only the Codex bucket is low");
        assert_eq!(low[0].roles, ["code-reviewer", "design-challenger"]);
        let text = message(&low, &roles, &w);
        assert!(text.contains("Codex weekly: 18% left and resets in 2 d 8 h."), "{text}");
        assert!(
            text.contains(
                "Code reviewer uses it. Its next usable model is Opus 5.5 on Personal (82% left)"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "`--role code-reviewer --model hal.claude:opus --effort high --account personal`"
            ),
            "{text}"
        );
        // No usable alternative: it only informs.
        assert!(
            text.contains("Design challenger uses it. It has no other usable model."),
            "{text}"
        );
    }

    #[test]
    fn no_alert_without_a_reading_a_good_one_or_a_bucket_that_limits_the_run() {
        let roles = roles();
        let run = [used("code-reviewer", "hal.codex:gpt-6.3-astra", None)];
        // No reading at all.
        assert!(low(&run, &world(Vec::new()), &roles).is_empty());
        // A failed reading.
        let mut failed = source("codex", None, 0.05, &[]);
        failed.state = State::Error("offline".into());
        assert!(low(&run, &world(vec![failed]), &roles).is_empty());
        // A window that passed since the reading (expired).
        let mut expired = source("codex", None, 0.05, &[]);
        expired.groups[0].buckets[0].resets_at = Some(NOW - 10);
        assert!(low(&run, &world(vec![expired]), &roles).is_empty());
        // A bucket of another model of the same source.
        let other = source("codex", None, 0.05, &["gpt-6.3-spark"]);
        assert!(low(&run, &world(vec![other]), &roles).is_empty());
        // Another account of the same provider.
        let run = [used("builder", "hal.claude:opus", Some("work"))];
        let personal = source("claude", Some("personal"), 0.05, &[]);
        assert!(low(&run, &world(vec![personal.clone()]), &roles).is_empty());
        // The default account is matched when the thread names none.
        let run = [used("builder", "hal.claude:opus", None)];
        assert_eq!(low(&run, &world(vec![personal]), &roles).len(), 1);
    }

    #[test]
    fn several_low_buckets_go_in_one_message() {
        let w = world(vec![
            source("codex", None, 0.1, &[]),
            source("claude", Some("personal"), 0.15, &[]),
        ]);
        let roles = roles();
        let run = [
            used("code-reviewer", "hal.codex:gpt-6.3-astra", None),
            used("builder", "hal.claude:opus", None),
        ];
        let low = low(&run, &w, &roles);
        assert_eq!(low.len(), 2);
        let text = message(&low, &roles, &w);
        assert_eq!(text.matches("Allowance alert").count(), 1);
        assert!(text.contains("Codex weekly: 10% left"));
        assert!(
            text.contains("Claude Code (") || text.contains("Claude Code weekly: 15% left"),
            "{text}"
        );
        // The reviewer's second model is on the other low bucket: none left.
        assert!(text.contains("Code reviewer uses it. It has no other usable model."), "{text}");
        assert!(text.contains("Builder uses it. It has no other usable model."), "{text}");
    }

    fn member(id: &str, running: bool, waits: bool, used: Option<Used>) -> Member {
        Member { id: id.into(), running, waits, used }
    }

    /// A coordinator with a working reviewer on the low Codex bucket.
    fn run(coordinator: &str) -> Vec<Member> {
        vec![
            member(coordinator, false, false, Some(used(COORDINATOR, "hal.claude:opus", None))),
            member("r", true, false, Some(used("code-reviewer", "hal.codex:gpt-6.3-astra", None))),
        ]
    }

    fn keep(plan: &Plan, kept: &mut std::collections::HashSet<String>) {
        if let Plan::Send { keys, .. } = plan {
            kept.extend(keys.iter().cloned());
        }
    }

    #[test]
    fn each_coordinator_is_told_once_per_window_also_after_a_reload() {
        let roles = roles();
        let w = world(vec![source("codex", None, 0.1, &[])]);
        let mut kept = std::collections::HashSet::new();
        let first = plan("c1", &run("c1"), &w, &roles, |k| kept.contains(k));
        assert!(
            matches!(&first, Plan::Send { text, .. } if text.contains("Code reviewer uses it"))
        );
        keep(&first, &mut kept);
        // Checked again, or after a reload (the same kept keys): nothing.
        assert_eq!(plan("c1", &run("c1"), &w, &roles, |k| kept.contains(k)), Plan::Nothing);
        // Another run on the same bucket is told too.
        let second = plan("c2", &run("c2"), &w, &roles, |k| kept.contains(k));
        assert!(matches!(second, Plan::Send { .. }));
        keep(&second, &mut kept);
        // A new window of the bucket: told again.
        let mut next = source("codex", None, 0.1, &[]);
        next.groups[0].buckets[0].resets_at = Some(NOW + 9 * 86_400);
        let later = world(vec![next]);
        assert!(matches!(
            plan("c1", &run("c1"), &later, &roles, |k| kept.contains(k)),
            Plan::Send { .. }
        ));
        // A window known only by the provider's words tells its windows apart too.
        let labelled = |label: &str| {
            let mut s = source("codex", None, 0.1, &[]);
            s.groups[0].buckets[0].resets_at = None;
            s.groups[0].buckets[0].resets_label = Some(label.into());
            world(vec![s])
        };
        let monday =
            plan("c1", &run("c1"), &labelled("Resets Mon 9am"), &roles, |k| kept.contains(k));
        keep(&monday, &mut kept);
        assert!(matches!(monday, Plan::Send { .. }));
        assert_eq!(
            plan("c1", &run("c1"), &labelled("Resets Mon 9am"), &roles, |k| kept.contains(k)),
            Plan::Nothing
        );
        assert!(matches!(
            plan("c1", &run("c1"), &labelled("Resets Tue 9am"), &roles, |k| kept.contains(k)),
            Plan::Send { .. }
        ));
    }

    #[test]
    fn an_alert_waits_for_the_answer_and_goes_only_to_a_live_coordinator() {
        let roles = roles();
        let w = world(vec![source("codex", None, 0.1, &[])]);
        let none = |_: &str| false;
        // Asking the user: held, and sent once answered.
        let mut asking = run("c");
        asking[0].waits = true;
        assert_eq!(plan("c", &asking, &w, &roles, none), Plan::Hold);
        assert!(matches!(plan("c", &run("c"), &w, &roles, none), Plan::Send { .. }));
        // The last worker done while the coordinator asks: still held.
        asking[1].running = false;
        assert_eq!(plan("c", &asking, &w, &roles, none), Plan::Hold);
        // Archived or deleted: its family is empty.
        assert_eq!(plan("c", &[], &w, &roles, none), Plan::Nothing);
        // The run is over: nobody works or waits.
        let mut over = run("c");
        over[1].running = false;
        assert_eq!(plan("c", &over, &w, &roles, none), Plan::Nothing);
    }

    /// A worker's first checkpoint already knows its role (the host records
    /// it before the thread is announced), so the alert names the role.
    #[test]
    fn a_new_workers_role_is_in_its_first_alert() {
        let roles = roles();
        let w = world(vec![source("claude", Some("personal"), 0.15, &[])]);
        let family = vec![
            member("c", true, false, Some(used(COORDINATOR, "hal.codex:gpt-6.3-astra", None))),
            member("b", false, false, Some(used("builder", "hal.claude:opus", None))),
        ];
        let Plan::Send { text, .. } = plan("c", &family, &w, &roles, |_| false) else {
            panic!("an alert");
        };
        assert!(text.contains("Builder uses it."), "{text}");
    }

    /// The account is named as the app names it, never by the reading's
    /// own account text (an email address).
    #[test]
    fn the_account_is_named_by_its_name() {
        let roles = roles();
        let mut personal = source("claude", Some("personal"), 0.1, &[]);
        personal.account = Some("ada@example.com".into());
        let mut codex = source("codex", None, 0.1, &[]);
        codex.account = Some("ada@example.com".into());
        let w = world(vec![personal, codex]);
        let run = [
            used("builder", "hal.claude:opus", None),
            used("code-reviewer", "hal.codex:gpt-6.3-astra", None),
        ];
        let text = message(&low(&run, &w, &roles), &roles, &w);
        assert!(!text.contains("ada@"), "{text}");
        assert!(text.contains("Claude Code (Personal) weekly"), "{text}");
        assert!(text.contains("Codex weekly"), "one account: no name: {text}");
    }

    #[test]
    fn spans_read_short() {
        assert_eq!(span(30), "1 min");
        assert_eq!(span(3 * 3600 + 5 * 60), "3 h 5 min");
        assert_eq!(span(2 * 86_400 + 8 * 3600 + 59), "2 d 8 h");
    }
}
