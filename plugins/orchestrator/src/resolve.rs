//! Which of a role's models a new thread gets, and why: drop the ones that
//! can't be used, then take the first with allowance above the floor (an
//! unknown allowance counts as above), else the first usable one.

use hal_sdk::{
    ModelInfo,
    accounts::{self, Account, Accounts},
    allowance::{Source, State},
    models::{self, Providers},
};

use crate::store::{Candidate, Family, Role, Roles, SHIPPED};

/// What the app knows now: the catalog, the accounts and the allowances.
#[derive(Default)]
pub struct World {
    pub models: Vec<ModelInfo>,
    pub providers: Providers,
    pub accounts: Vec<Accounts>,
    pub sources: Vec<Source>,
    /// Unix seconds.
    pub now: u64,
}

/// How one candidate stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// It can't be used (why).
    Unusable(String),
    /// The share left of the tightest window that limits it, and when that
    /// window refills.
    Left(f64, Option<u64>),
    /// Usable, its allowance unknown (why).
    Unknown(String),
}

/// The answer for a role: the candidate chosen, with its effort and account
/// filled in (none when it lists none), and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub candidate: Option<Candidate>,
    pub reason: String,
}

/// The effort a model runs at when its entry names none: `medium` if it
/// takes it, else its first level. Never the parent's, which may be another
/// provider's.
pub fn default_effort(levels: &[String]) -> Option<String> {
    levels.iter().find(|l| *l == "medium").or_else(|| levels.first()).cloned()
}

impl World {
    /// The catalog entry for `model` (an exact id or a catalog value).
    pub fn model(&self, model: &str) -> Option<&ModelInfo> {
        self.models
            .iter()
            .find(|m| m.value == model || models::model_id(m, &self.providers) == model)
    }

    /// "Opus 5.5", "Codex · GPT-6.3-Astra" with `provider`.
    pub fn model_name(&self, model: &str, provider: bool) -> String {
        let name = self.model(model).map_or_else(
            || model.split_once(':').map_or(model, |(_, m)| m).to_owned(),
            |m| m.display_name.clone(),
        );
        let plugin = model.split_once(':').map(|(p, _)| p);
        match plugin.and_then(|p| self.providers.name(p)).filter(|_| provider) {
            Some(p) => format!("{p} · {name}"),
            None => name,
        }
    }

    /// The candidate as a reason names it: its model, and its account when
    /// the provider has more than one.
    pub fn label(&self, c: &Candidate) -> String {
        let name = self.model_name(&c.model, false);
        match self.account_name(&c.model, c.account.as_deref()) {
            Some(account) => format!("{name} on {account}"),
            None => name,
        }
    }

    /// Account `id`'s name (`None`: the default's), when `model`'s
    /// provider lists several. One that's gone is named by its id.
    pub fn account_name(&self, model: &str, id: Option<&str>) -> Option<String> {
        let list = self.accounts_of(model).filter(|l| l.several())?;
        Some(match id {
            Some(id) => list
                .list
                .iter()
                .find(|a| a.id == id)
                .map_or_else(|| format!("{id} (gone)"), |a| a.name.clone()),
            None => list.resolve(None)?.name.clone(),
        })
    }

    pub fn accounts_of(&self, model: &str) -> Option<&Accounts> {
        accounts::of(&self.accounts, model.split_once(':')?.0)
    }

    /// The account `c` runs on (none when its provider lists none), or why
    /// it can't.
    fn account(&self, c: &Candidate, m: &ModelInfo) -> Result<Option<&Account>, String> {
        let list = self.accounts_of(&c.model);
        let account = match (list, c.account.as_deref()) {
            (Some(list), Some(id)) => match list.list.iter().find(|a| a.id == id) {
                Some(a) => Some(a),
                None => return Err(format!("its account “{id}” is gone")),
            },
            (Some(list), None) => list.resolve(None),
            (None, Some(id)) => return Err(format!("its account “{id}” is gone")),
            (None, None) => None,
        };
        if let (Some(list), Some(a)) = (list, account)
            && !list.offers(a, &c.model)
            && !list.offers(a, &m.value)
        {
            return Err(format!("{} doesn't offer it", a.name));
        }
        Ok(account)
    }

    /// `c` as it would run: its effort and account filled in.
    fn settled(&self, c: &Candidate) -> Candidate {
        let m = self.model(&c.model);
        let account = m.and_then(|m| self.account(c, m).ok().flatten());
        Candidate {
            model: c.model.clone(),
            effort: c.effort.clone().or_else(|| m.and_then(|m| default_effort(&m.effort_levels))),
            account: account.map(|a| a.id.clone()).or_else(|| c.account.clone()),
        }
    }

    /// How `c` stands now.
    pub fn judge(&self, c: &Candidate) -> Verdict {
        let Some(m) = self.model(&c.model) else {
            return Verdict::Unusable("its model isn't offered now".into());
        };
        if let Some(effort) = &c.effort
            && !m.effort_levels.is_empty()
            && !m.effort_levels.contains(effort)
        {
            return Verdict::Unusable(format!("it doesn't take effort “{effort}”"));
        }
        let account = match self.account(c, m) {
            Ok(account) => account,
            Err(why) => return Verdict::Unusable(why),
        };
        let provider = c.model.split_once(':').map_or("", |(p, _)| p);
        let provider = provider.strip_prefix("hal.").unwrap_or(provider);
        let Some(source) = self.sources.iter().find(|s| {
            s.origin == "direct"
                && s.provider == provider
                && s.account_id.as_deref() == account.map(|a| a.id.as_str())
        }) else {
            return Verdict::Unknown("no allowance reading".into());
        };
        // As the Usage pane decides: set-up and unavailability first.
        if let State::NeedsSetup(what) = &source.state {
            return Verdict::Unusable(format!("it needs setup: {what}"));
        }
        if let Some(u) = &source.unavailable
            && (u.needs_user || u.until.is_none_or(|t| t > self.now))
        {
            let why =
                if u.reasons.is_empty() { "unavailable".into() } else { u.reasons.join("; ") };
            return Verdict::Unusable(why);
        }
        match &source.state {
            State::NotApplicable(why) => return Verdict::Unknown(why.clone()),
            State::Error(_) => return Verdict::Unknown("its last reading failed".into()),
            _ if source.buckets().next().is_none() => {
                return Verdict::Unknown("not read yet".into());
            }
            _ => {}
        }
        let limiting: Vec<_> = source
            .buckets()
            .map(|(_, b)| b)
            .filter(|b| b.limits(&c.model) || b.limits(&m.value))
            .collect();
        if limiting.is_empty() {
            return Verdict::Unknown("no window of its reading applies to it".into());
        }
        let tightest = limiting
            .into_iter()
            .filter(|b| !b.window_passed(source.fetched_at, self.now))
            .min_by(|a, b| a.remaining.total_cmp(&b.remaining));
        match tightest {
            Some(b) => Verdict::Left(b.remaining, b.resets_at),
            None => Verdict::Unknown("its reading is older than its windows' resets".into()),
        }
    }

    /// Whether the catalog has a model of family `f` (`None`: its
    /// provider offers no models yet).
    pub fn offers_family(&self, f: &Family) -> Option<bool> {
        let offered: Vec<&ModelInfo> = self
            .models
            .iter()
            .filter(|m| m.value.split_once(':').is_some_and(|(p, _)| p == f.provider))
            .collect();
        (!offered.is_empty()).then(|| newest(&offered, f.words, &self.providers).is_some())
    }
}

/// "1st", "2nd", …
pub fn ordinal(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// A verdict in a few words: "82% left", "allowance unknown: …".
pub fn says(v: &Verdict) -> String {
    match v {
        Verdict::Unusable(why) => why.clone(),
        Verdict::Left(share, _) => format!("{} left", hal_sdk::allowance::percent(*share)),
        Verdict::Unknown(why) => format!("allowance unknown: {why}"),
    }
}

/// The model `role` gets now, or why none can be used.
pub fn resolve(role: &Role, roles: &Roles, world: &World) -> Result<Choice, String> {
    if role.candidates.is_empty() {
        let whose =
            if role.id == crate::store::COORDINATOR { "the composer's" } else { "its parent's" };
        return Ok(Choice {
            candidate: None,
            reason: format!("it lists no models: {whose} model"),
        });
    }
    let floor = f64::from(roles.floor) / 100.;
    let judged: Vec<(usize, &Candidate, Verdict)> =
        role.candidates.iter().enumerate().map(|(i, c)| (i, c, world.judge(c))).collect();
    let usable = || judged.iter().filter(|(_, _, v)| !matches!(v, Verdict::Unusable(_)));
    let above = usable().find(|(_, _, v)| !matches!(v, Verdict::Left(share, _) if *share <= floor));
    let Some((pick, c, v)) = above.or_else(|| usable().next()) else {
        let lines: Vec<String> = judged
            .iter()
            .map(|(i, c, v)| format!("- {}, {}: {}", ordinal(i + 1), world.label(c), says(v)))
            .collect();
        return Err(format!(
            "No model of role “{}” can be used now:\n{}",
            role.title,
            lines.join("\n")
        ));
    };
    let chosen = world.settled(c);
    let mut reason =
        format!("{} ({} choice, {})", world.label(&chosen), ordinal(pick + 1), says(v));
    let skipped: Vec<String> = judged[..*pick]
        .iter()
        .map(|(i, c, v)| {
            let why = match v {
                Verdict::Left(..) => format!("{}, at or under the {}% floor", says(v), roles.floor),
                v => says(v),
            };
            format!("{} ({}): {why}", world.label(c), ordinal(i + 1))
        })
        .collect();
    if !skipped.is_empty() {
        reason = format!("{reason}. Skipped: {}", skipped.join("; "));
    }
    if above.is_none() {
        reason = format!("{reason}. Every usable model is at or under the {}% floor", roles.floor);
    }
    Ok(Choice { candidate: Some(chosen), reason })
}

/// Fill each shipped role's default model once, from the catalog: the
/// newest model of its family, on the provider's default account. A role
/// waits while its provider offers no models yet; one whose family isn't
/// offered stays empty. Whether anything changed.
pub fn fill_defaults(roles: &mut Roles, world: &World) -> bool {
    let mut changed = false;
    for s in &SHIPPED {
        let Some(f) = &s.family else { continue };
        if roles.filled.iter().any(|id| id == s.id) {
            continue;
        }
        let offered: Vec<&ModelInfo> = world
            .models
            .iter()
            .filter(|m| m.value.split_once(':').is_some_and(|(p, _)| p == f.provider))
            .collect();
        if offered.is_empty() {
            continue;
        }
        if let Some(role) = roles.get_mut(s.id)
            && role.candidates.is_empty()
            && let Some(m) = newest(&offered, f.words, &world.providers)
        {
            let effort = Some(f.effort.to_owned())
                .filter(|e| m.effort_levels.is_empty() || m.effort_levels.contains(e));
            let account = accounts::of(&world.accounts, f.provider)
                .map(|l| l.default.clone())
                .filter(|a| !a.is_empty());
            let model = models::model_id(m, &world.providers);
            role.candidates.push(Candidate { model, effort, account });
        }
        roles.filled.push(s.id.to_owned());
        changed = true;
    }
    changed
}

/// The family's model with the highest version (the numbers in its id),
/// the first listed of equals.
pub fn newest<'m>(
    offered: &[&'m ModelInfo],
    words: &[&str],
    providers: &Providers,
) -> Option<&'m ModelInfo> {
    let mut best: Option<(&ModelInfo, Vec<u32>)> = None;
    for m in offered {
        let id = models::model_id(m, providers);
        let bare = id.split_once(':').map_or(id.as_str(), |(_, b)| b).to_ascii_lowercase();
        let parts: Vec<&str> = bare.split(['-', '.', '_']).collect();
        if !words.iter().all(|w| parts.contains(w)) {
            continue;
        }
        let version: Vec<u32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
        if best.as_ref().is_none_or(|(_, v)| version > *v) {
            best = Some((m, version));
        }
    }
    best.map(|(m, _)| m)
}

#[cfg(test)]
pub(crate) mod tests {
    use hal_sdk::allowance::{Bucket, Group, Unavailable};

    use super::*;
    use crate::store::Role;

    const NOW: u64 = 1_000_000;

    fn model(value: &str, name: &str, efforts: &[&str]) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: efforts.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    fn catalog() -> Vec<ModelInfo> {
        let e = ["low", "medium", "high"];
        vec![
            model("hal.claude:opus", "Opus 5.5", &e),
            model("hal.claude:claude-opus-5", "Opus 5", &e),
            model("hal.claude:sonnet", "Sonnet 5.5", &e),
            model("hal.codex:gpt-6.2-astra", "GPT-6.2-Astra", &e),
            model("hal.codex:gpt-6.3-astra", "GPT-6.3-Astra", &e),
            model("hal.antigravity:gemini-pro-orchestrator-neon", "Orchestrator (Neon)", &[]),
            model("hal.antigravity:gemini-4-neon", "Gemini Neon", &e),
        ]
    }

    fn providers() -> Providers {
        Providers::new(
            [
                ("hal.claude", "Claude Code"),
                ("hal.codex", "Codex"),
                ("hal.antigravity", "Antigravity"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned())),
        )
    }

    fn accounts() -> Vec<Accounts> {
        let json = r#"{"default":"personal","list":[{"id":"personal","name":"Personal"},
            {"id":"work","name":"Work","models":["opus","sonnet"]}]}"#;
        vec![Accounts::parse("hal.claude", json).unwrap()]
    }

    fn bucket(id: &str, remaining: f64, models: &[&str]) -> Bucket {
        Bucket {
            id: id.into(),
            remaining,
            resets_at: Some(NOW + 3600),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            ..Bucket::default()
        }
    }

    fn source(provider: &str, account: Option<&str>, buckets: Vec<Bucket>) -> Source {
        Source {
            account_id: account.map(str::to_owned),
            state: State::Ok,
            fetched_at: Some(NOW - 60),
            groups: vec![Group { buckets, ..Group::default() }],
            ..Source::new(format!("{provider}:{account:?}"), provider, "direct")
        }
    }

    fn cand(model: &str, effort: Option<&str>, account: Option<&str>) -> Candidate {
        Candidate {
            model: model.into(),
            effort: effort.map(str::to_owned),
            account: account.map(str::to_owned),
        }
    }

    fn role(candidates: Vec<Candidate>) -> Role {
        Role { id: "builder".into(), title: "Builder".into(), candidates, ..Role::default() }
    }

    fn world(models: Vec<ModelInfo>, accounts: Vec<Accounts>, sources: &[Source]) -> World {
        World { models, providers: providers(), accounts, sources: sources.to_vec(), now: NOW }
    }

    /// Resolve `candidates` against `sources` with the test catalog.
    fn pick(candidates: Vec<Candidate>, sources: &[Source]) -> Result<Choice, String> {
        let world = world(catalog(), accounts(), sources);
        resolve(&role(candidates), &Roles::default(), &world)
    }

    fn chosen(result: &Result<Choice, String>) -> (String, Option<String>) {
        let c = result.as_ref().unwrap().candidate.clone().unwrap();
        (c.model, c.account)
    }

    /// The test catalog and accounts, with no allowance readings.
    pub(crate) fn test_world() -> World {
        world(catalog(), accounts(), &[])
    }

    pub(crate) const OPUS: &str = "hal.claude:claude-opus-5-5";
    const ASTRA: &str = "hal.codex:gpt-6.3-astra";

    #[test]
    fn the_first_with_allowance_is_chosen_and_says_why() {
        let sources = [source("claude", Some("personal"), vec![bucket("five_hour", 0.82, &[])])];
        let got = pick(vec![cand(OPUS, Some("medium"), None), cand(ASTRA, None, None)], &sources);
        // The default account and the effort are settled in the answer.
        assert_eq!(chosen(&got), (OPUS.into(), Some("personal".into())));
        let reason = got.unwrap().reason;
        assert!(reason.starts_with("Opus 5.5 on Personal (1st choice, 82% left)"), "{reason}");
        let got = pick(vec![cand(ASTRA, None, None)], &[]).unwrap();
        assert_eq!(got.candidate.unwrap().effort.as_deref(), Some("medium"), "never the parent's");
    }

    /// At exactly the floor is not above it.
    #[test]
    fn the_floor_itself_is_skipped() {
        let sources = [
            source("claude", Some("personal"), vec![bucket("five_hour", 0.10, &[])]),
            source("codex", None, vec![bucket("codex.primary", 0.8, &[])]),
        ];
        let got = pick(vec![cand(OPUS, None, None), cand(ASTRA, None, None)], &sources);
        assert_eq!(chosen(&got).0, ASTRA);
        assert!(got.unwrap().reason.contains("10% left, at or under the 10% floor"));
    }

    /// A removed account is named by its id, not as the default.
    #[test]
    fn a_gone_account_isnt_named_as_the_default() {
        let world = world(catalog(), accounts(), &[]);
        assert_eq!(world.account_name(OPUS, Some("old")).as_deref(), Some("old (gone)"));
        assert_eq!(world.account_name(OPUS, None).as_deref(), Some("Personal"));
        assert_eq!(world.account_name(ASTRA, None), None, "Codex lists one");
    }

    /// An error that comes with a set-up need or unavailability is not
    /// unknown: the account is skipped.
    #[test]
    fn unavailable_wins_over_a_failed_reading() {
        let mut signed_out = source("codex", None, vec![bucket("codex.primary", 0.9, &[])]);
        signed_out.state = State::Error("timed out".into());
        signed_out.unavailable =
            Some(Unavailable { reasons: vec!["Signed out".into()], until: None, needs_user: true });
        let got = pick(vec![cand(ASTRA, None, None), cand(OPUS, None, None)], &[signed_out]);
        assert_eq!(chosen(&got).0, OPUS);
    }

    #[test]
    fn unusable_candidates_are_dropped_with_their_reason() {
        let cases = [
            (cand("hal.claude:claude-opus-3", None, None), "isn't offered"),
            (cand(OPUS, Some("ultra"), None), "doesn't take effort “ultra”"),
            (cand(OPUS, None, Some("old")), "account “old” is gone"),
            (cand("hal.claude:sonnet", None, Some("work")), "allowance unknown"),
            (cand("hal.claude:claude-opus-5", None, Some("work")), "Work doesn't offer it"),
            (cand(ASTRA, None, Some("work")), "account “work” is gone"),
        ];
        for (first, why) in cases {
            let got = pick(vec![first, cand(ASTRA, None, None)], &[]);
            let reason = got.as_ref().unwrap().reason.clone();
            if why == "allowance unknown" {
                // Usable: unknown is never skipped.
                assert_eq!(chosen(&got).0, "hal.claude:sonnet");
            } else {
                assert_eq!(chosen(&got).0, ASTRA, "{why}");
                assert!(reason.contains(why), "{reason} should say {why}");
            }
        }
    }

    #[test]
    fn a_signed_out_or_unavailable_account_is_skipped() {
        let mut needs = source("codex", None, vec![bucket("codex.primary", 0.9, &[])]);
        needs.state = State::NeedsSetup("Log in to Codex".into());
        let got = pick(vec![cand(ASTRA, None, None), cand(OPUS, None, None)], &[needs]);
        assert_eq!(chosen(&got).0, OPUS);
        assert!(got.unwrap().reason.contains("it needs setup: Log in to Codex"));

        let mut off = source("codex", None, vec![bucket("codex.primary", 0.9, &[])]);
        off.unavailable = Some(Unavailable {
            reasons: vec!["Needs signing in again".into()],
            until: None,
            needs_user: true,
        });
        let got = pick(vec![cand(ASTRA, None, None), cand(OPUS, None, None)], &[off]);
        assert!(got.unwrap().reason.contains("Needs signing in again"));
    }

    #[test]
    fn unknown_allowance_is_never_skipped() {
        let mut failed = source("codex", None, vec![bucket("codex.primary", 0.0, &[])]);
        failed.state = State::Error("timed out".into());
        let mut expired = source("codex", None, vec![bucket("codex.primary", 0.0, &[])]);
        expired.groups[0].buckets[0].resets_at = Some(NOW - 10);
        let unmatched = source("codex", None, vec![bucket("spark", 0.0, &["gpt-5.3-codex-spark"])]);
        let unread = Source { groups: Vec::new(), ..source("codex", None, Vec::new()) };
        let cases: [(&[Source], &str); 5] = [
            (&[], "no allowance reading"),
            (&[unread], "not read yet"),
            (&[failed], "its last reading failed"),
            (&[expired], "older than its windows' resets"),
            (&[unmatched], "no window of its reading applies"),
        ];
        for (sources, why) in cases {
            let got = pick(vec![cand(ASTRA, None, None), cand(OPUS, None, None)], sources);
            assert_eq!(chosen(&got).0, ASTRA, "{why}");
            assert!(got.unwrap().reason.contains(why), "{why}");
        }
    }

    #[test]
    fn an_empty_bucket_for_another_model_doesnt_stop_this_one() {
        let sources = [source(
            "claude",
            Some("personal"),
            vec![bucket("five_hour", 0.6, &[]), bucket("seven_day_sonnet", 0.0, &["sonnet"])],
        )];
        let got = pick(vec![cand(OPUS, None, None), cand(ASTRA, None, None)], &sources);
        assert_eq!(chosen(&got).0, OPUS);
        assert!(got.unwrap().reason.contains("60% left"));
    }

    #[test]
    fn the_same_model_on_a_second_account_takes_over_under_the_floor() {
        let sources = [
            source("claude", Some("personal"), vec![bucket("five_hour", 0.05, &[])]),
            source("claude", Some("work"), vec![bucket("five_hour", 0.7, &[])]),
        ];
        let list = vec![cand(OPUS, None, Some("personal")), cand(OPUS, None, Some("work"))];
        let got = pick(list, &sources);
        assert_eq!(chosen(&got), (OPUS.into(), Some("work".into())));
        let reason = got.unwrap().reason;
        assert!(reason.starts_with("Opus 5.5 on Work (2nd choice, 70% left)"), "{reason}");
        assert!(
            reason.contains("Opus 5.5 on Personal (1st): 5% left, at or under the 10% floor"),
            "{reason}"
        );
    }

    #[test]
    fn every_model_under_the_floor_takes_the_first_usable() {
        let sources = [
            source("claude", Some("personal"), vec![bucket("five_hour", 0.05, &[])]),
            source("codex", None, vec![bucket("codex.primary", 0.02, &[])]),
        ];
        let got = pick(
            vec![
                cand("hal.claude:gone", None, None),
                cand(OPUS, None, None),
                cand(ASTRA, None, None),
            ],
            &sources,
        );
        assert_eq!(chosen(&got).0, OPUS);
        assert!(got.unwrap().reason.contains("Every usable model is at or under the 10% floor"));
    }

    #[test]
    fn nothing_usable_fails_with_every_reason() {
        let err =
            pick(vec![cand("hal.claude:gone", None, None), cand(ASTRA, Some("max"), None)], &[])
                .unwrap_err();
        assert!(err.contains("No model of role “Builder” can be used now"), "{err}");
        assert!(err.contains("- 1st, gone on Personal: its model isn't offered now"), "{err}");
        assert!(err.contains("- 2nd, GPT-6.3-Astra: it doesn't take effort “max”"), "{err}");
    }

    #[test]
    fn an_empty_list_takes_the_parents_or_the_composers_model() {
        let got = pick(Vec::new(), &[]).unwrap();
        assert_eq!(got.candidate, None);
        assert!(got.reason.contains("its parent's model"));
        let world = world(catalog(), Vec::new(), &[]);
        let coordinator = Roles::default().roles[0].clone();
        let got = resolve(&coordinator, &Roles::default(), &world).unwrap();
        assert!(got.reason.contains("the composer's model"));
    }

    #[test]
    fn defaults_are_filled_once_from_the_catalog() {
        let all = catalog();
        let mut roles = Roles::default();
        // No catalog yet: nothing is filled, and nothing is marked.
        let world = world(Vec::new(), accounts(), &[]);
        assert!(!fill_defaults(&mut roles, &world));
        assert!(roles.filled.is_empty());
        // Claude's models only: the builder now, the reviewers wait.
        let claude: Vec<ModelInfo> =
            all.iter().filter(|m| m.value.starts_with("hal.claude")).cloned().collect();
        let world = World { models: claude, ..world };
        assert!(fill_defaults(&mut roles, &world));
        assert_eq!(
            roles.get("builder").unwrap().candidates,
            [cand(OPUS, Some("medium"), Some("personal"))]
        );
        assert!(roles.get("code-reviewer").unwrap().candidates.is_empty());
        // The rest arrive: the newest of each family, never the builder again.
        roles.get_mut("builder").unwrap().candidates.clear();
        let world = World { models: all, ..world };
        assert!(fill_defaults(&mut roles, &world));
        assert!(roles.get("builder").unwrap().candidates.is_empty(), "filled once");
        assert_eq!(
            roles.get("code-reviewer").unwrap().candidates,
            [cand(ASTRA, Some("high"), None)]
        );
        assert_eq!(
            roles.get("visual-reviewer").unwrap().candidates,
            [cand("hal.antigravity:gemini-4-neon", Some("high"), None)]
        );
        assert!(!fill_defaults(&mut roles, &world), "nothing left to fill");
    }

    #[test]
    fn a_family_the_catalog_doesnt_offer_leaves_the_list_empty() {
        let mut roles = Roles::default();
        let codex = vec![model("hal.codex:gpt-6-luna", "GPT-6-Luna", &["high"])];
        let world = world(codex, Vec::new(), &[]);
        assert!(fill_defaults(&mut roles, &world));
        let astra = crate::store::shipped("code-reviewer").unwrap().family.as_ref().unwrap();
        assert_eq!(world.offers_family(astra), Some(false));
        assert!(roles.get("code-reviewer").unwrap().candidates.is_empty());
        assert!(roles.filled.iter().any(|id| id == "code-reviewer"));
        // A removed shipped role isn't brought back.
        let mut roles = Roles::default();
        roles.remove("design-challenger");
        let world = World { models: catalog(), ..world };
        assert_eq!(world.offers_family(astra), Some(true));
        fill_defaults(&mut roles, &world);
        assert!(roles.get("design-challenger").is_none());
    }
}
