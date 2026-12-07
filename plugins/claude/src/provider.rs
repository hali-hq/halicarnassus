//! Discovery, project completions and command environment for Claude Code.

use super::*;
use hal_sdk::agent::{CommandInfo, ImportedSkills, Model};
use imports::MAKE_DIR;
use setup::{Owner, SKILLS_DIR, imports_answer};

// Respect an explicit CLI override and installations made before the login
// shell PATH included ~/.local/bin. No user-controlled text is shell code.
const LOCATE: &str = r#"if [ -n "${CLAUDE_BIN:-}" ]; then command -v "$CLAUDE_BIN"; exit; fi
command -v claude && exit
for path in "$HOME/.local/bin/claude" "$HOME/.claude/local/claude" /opt/homebrew/bin/claude /usr/local/bin/claude; do
    if [ -x "$path" ] && [ -f "$path" ]; then printf '%s\n' "$path"; exit; fi
done
exit 1"#;

const DETECT: &str = "provider-detect";
const PROBE: &str = "provider-probe-";

/// The launch preferences a process starts with: its account's config
/// folder (as the account has it), 1-hour prompt caching, and whether the
/// auth variables of the app's environment are removed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Prefs {
    pub config_dir: String,
    pub cache_1h: bool,
    /// The account signs in only from its folder ([`accounts::AUTH_VARS`]
    /// go). Saved before accounts: `false`, as they ran then.
    pub strip_auth: bool,
}
persist!(Prefs { config_dir, cache_1h, strip_auth });

impl Prefs {
    /// For `launch`'s account, with prompt caching as it's set now.
    pub(super) fn of(launch: &accounts::Launch) -> Self {
        Self {
            config_dir: launch.dir.clone(),
            cache_1h: host::kv_get("cache-1h").as_deref() == Some("on"),
            strip_auth: !launch.env_auth,
        }
    }
}

/// The one launch function: the command that runs `claude` with `args` as
/// `prefs` say, for every Claude Code process (sessions, helpers, probes,
/// usage). Its script runs after the spawn's environment overlay, so the
/// account's folder and auth policy come last. No secret goes in argv.
/// With a prep, the launch script first makes its generated plugin folder
/// ([`MAKE_DIR`]) and passes it as `--plugin-dir` only if it did.
pub(super) fn claude_command_with(
    prefs: &Prefs,
    args: Vec<String>,
    prep: Option<&imports::Prep>,
) -> Vec<String> {
    command_with_prefs(
        args,
        prefs,
        prep.map_or(("", "", ""), |p| (p.dir.as_str(), p.bind_cwd(), p.token.as_str())),
    )
}

/// Sets the config folder (`$1`, as the account has it) and prompt caching
/// (`$2`), removes the auth variables unless `$3` is `on`
/// ([`accounts::AUTH_VARS`], by name), then drops the three arguments.
const PROFILE: &str = r#"case "$1" in
  "") ;;
  "~/"*) export CLAUDE_CONFIG_DIR="$HOME/${1#\~/}" ;;
  *) export CLAUDE_CONFIG_DIR="$1" ;;
esac
if [ "$2" = on ]; then export ENABLE_PROMPT_CACHING_1H=1; else unset ENABLE_PROMPT_CACHING_1H; fi
if [ "$3" != on ]; then unset ANTHROPIC_AUTH_TOKEN ANTHROPIC_API_KEY ANTHROPIC_BASE_URL CLAUDE_CODE_OAUTH_TOKEN; fi
shift 3
"#;

/// `imports`: the generated folder, the folder the process must run in for
/// it, and its token ([`MAKE_DIR`]'s `$4`, `$5` and `$6`, after the three
/// [`PROFILE`] reads; empty for none).
fn command_with_prefs(
    args: Vec<String>,
    prefs: &Prefs,
    imports: (&str, &str, &str),
) -> Vec<String> {
    let script = format!(
        r#"{MAKE_DIR}unset CLAUDECODE CLAUDE_CODE_ENTRYPOINT
bin=$({LOCATE}) || {{ echo 'Claude Code CLI not found.' >&2; exit 127; }}
{PROFILE}shift 3
if [ -n "$made" ]; then set -- "$@" --plugin-dir "$imports"; fi
exec "$bin" "$@""#
    );
    let mut cmd = with_prefs(script, Vec::new(), prefs);
    cmd.extend([imports.0.to_owned(), imports.1.to_owned(), imports.2.to_owned()]);
    cmd.extend(args);
    cmd
}

fn with_prefs(script: String, args: Vec<String>, prefs: &Prefs) -> Vec<String> {
    let on = |yes: bool| if yes { "on" } else { "off" }.to_owned();
    let mut cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        script,
        "claude".into(),
        prefs.config_dir.clone(),
        on(prefs.cache_1h),
        on(!prefs.strip_auth),
    ];
    cmd.extend(args);
    cmd
}

/// [`imports::TRUST_SCRIPT`] for `cwd`, with the config folder `claude`
/// gets from `prefs`.
pub(super) fn trust_command(prefs: &Prefs, cwd: &str) -> Vec<String> {
    with_prefs(
        format!("{PROFILE}{}", imports::TRUST_SCRIPT),
        vec![cwd.to_owned()],
        &Prefs { cache_1h: false, ..prefs.clone() },
    )
}

/// Model ids the CLI takes beyond its listed aliases: full ids, and Bedrock's
/// (`arn:…` profiles, `anthropic.…` and its regional `us.anthropic.…` forms).
const MODEL_PREFIXES: &[&str] = &[
    "claude-",
    "arn:",
    "anthropic.",
    "us.anthropic.",
    "eu.anthropic.",
    "apac.anthropic.",
    "global.anthropic.",
];

#[derive(Default)]
pub(super) struct Discovery {
    pub(super) installed: Option<bool>,
    enable_after_detect: bool,
    catalog: Vec<Model>,
    version: Option<String>,
    pub(super) probes: BTreeMap<String, Probe>,
    next: u64,
    /// A probe for the model list has ended (or couldn't start) since the
    /// config last changed: an empty catalog after that isn't "loading".
    pub(super) probed: bool,
}

pub(super) struct Probe {
    cwd: Option<String>,
    /// The account it runs on, where the host named one: its report says so.
    account: Option<String>,
    lines: process::Lines,
    commands: Option<Vec<CommandInfo>>,
    skills: Option<Vec<String>>,
    /// Its `initialize` commands, with a prep (used if the prep fails).
    init_commands: Option<Vec<CommandInfo>>,
    /// Setting up the imported skills it was given ([`imports::Prep`]):
    /// its lists come from that, once done.
    pub(super) prep: Option<imports::Prep>,
    /// The skills generation it was given.
    generation: Option<u64>,
}

impl Probe {
    /// The prep's lists, once it's done, or (it failed) what it listed
    /// itself.
    pub(super) fn prep_done(&mut self, id: &str) {
        let Some(prep) = &self.prep else { return };
        match (&prep.commands, &prep.skills) {
            (Some(commands), Some(skills)) => {
                self.commands = Some(commands.clone());
                self.skills = Some(skills.clone());
            }
            // Ask for its skills as a probe without imports does.
            _ => {
                let reload = object([("subtype", Value::String("reload_skills".into()))]);
                if let Err(err) = write(id, &protocol::control_request("probe-skills", reload)) {
                    host::log(&format!("[claude] probe skills: {err}"));
                }
            }
        }
    }
}

impl Claude {
    pub(super) fn init_provider(&mut self) {
        // Migrate each legacy preference only when absent from provider storage.
        if host::kv_get("enabled").is_none() || host::kv_get("config-dir").is_none() {
            let (enabled, chosen) = host::legacy_claude_settings();
            if host::kv_get("enabled").is_none() {
                host::kv_set("enabled", Some(if enabled { "on" } else { "off" }));
            }
            if host::kv_get("config-dir").is_none() {
                host::kv_set("config-dir", Some(chosen.as_deref().unwrap_or_default()));
            }
        }
        if host::kv_get("cache-1h").is_none() {
            host::kv_set("cache-1h", Some(if host::prompt_cache_1h() { "on" } else { "off" }));
        }
        // The account list, `config-dir` becoming `main` the first time,
        // with this load's challenge: nothing of it is acked yet.
        self.accounts = accounts::Registry::load();
        self.accounts.publish_view();
        self.enabled = host::kv_get("enabled").as_deref() == Some("on");
        self.discovery.catalog = host::kv_get("models")
            .and_then(|json| Vec::from_json(&Value::parse(&json)?))
            .unwrap_or_default();
        self.discovery.version = host::kv_get("version");
        // Probes can't be adopted without the matching cwd. Their ids must
        // stay unique until the old process-exit notifications arrive.
        for p in process::list() {
            if let Some(n) = p.id.strip_prefix(PROBE).and_then(|n| n.parse::<u64>().ok()) {
                self.discovery.next = self.discovery.next.max(n + 1);
                process::kill(&p.id);
                process::forget(&p.id);
            }
        }
        self.publish();
        if self.enabled {
            self.detect();
        }
    }

    pub(super) fn publish(&self) {
        let available = self.enabled && self.discovery.installed == Some(true);
        let models = if available { self.discovery.catalog.clone() } else { Vec::new() };
        let fast_model = models
            .iter()
            .find(|m| m.value == "haiku" || m.display_name.to_ascii_lowercase().contains("haiku"))
            .map(|m| m.value.clone());
        let info = ProviderInfo {
            // Full ids, Bedrock's forms of them, and its aliases' variants
            // (`opus[1m]`).
            model_prefixes: MODEL_PREFIXES
                .iter()
                .map(|p| (*p).to_owned())
                .chain(models.iter().map(|m| format!("{}[", m.value)))
                .collect(),
            // Until discovery says whether the CLI is there, and the probe
            // has listed its models.
            loading: self.enabled
                && match self.discovery.installed {
                    None => true,
                    Some(installed) => {
                        installed && self.discovery.catalog.is_empty() && !self.discovery.probed
                    }
                },
            utility: Some(agent::Utility::Standalone),
            name: "Claude Code".into(),
            available,
            installed: self.discovery.installed,
            cant_move: None,
            // The private handshake: the host acks it ([`accounts`]).
            accounts: Some(self.accounts.handshake()),
            off: !self.enabled,
            echoes: true,
            fast_model,
            models,
            note: self.discovery.version.clone().unwrap_or_default(),
            imports_skills: true,
        };
        if let Err(err) = agent::provide(&info) {
            host::log(&format!("[claude] {err}"));
        }
    }

    pub(super) fn set_enabled(&mut self, on: bool) -> Result<(), String> {
        if !on && !agent::others_on(ID) {
            return Err(agent::LAST_ONE.into());
        }
        self.discovery.enable_after_detect = false;
        if self.enabled == on {
            return Ok(());
        }
        if on {
            self.discovery.enable_after_detect = true;
            self.detect();
        } else {
            self.enabled = false;
            host::kv_set("enabled", Some("off"));
            for id in std::mem::take(&mut self.discovery.probes).into_keys() {
                process::kill(&id);
            }
            self.stop_usage();
        }
        self.publish();
        self.publish_allowance();
        Ok(())
    }

    /// Main is on another folder or login (Settings' Change folder…, or a
    /// recovery): what was read from the old one goes. The host's ack of
    /// the new list probes and reads usage again (`agent::ACCOUNTS_ACK`).
    pub(super) fn main_moved(&mut self) {
        self.forget_main_readings();
        host::kv_set("models", None);
        host::kv_set("version", None);
    }

    /// What [`Self::main_moved`] drops from memory and the channel.
    fn forget_main_readings(&mut self) {
        for id in std::mem::take(&mut self.discovery.probes).into_keys() {
            process::kill(&id);
        }
        self.stop_usage();
        self.usage = None;
        self.usage_error = None;
        self.usage_account = None;
        // Withdrawn, not published again: the next would start from the one
        // published, the old login's reading. The ack's read publishes anew.
        self.allowance.withdraw(SOURCE);
        // Probed again after the ack, on the new login. Its models keep
        // their names meanwhile (a thread's picker shows them), and the
        // probe's answer replaces them.
        self.discovery.version = None;
        self.discovery.probed = false;
    }

    pub(super) fn detect(&mut self) {
        if process::is_running(DETECT) {
            return;
        }
        process::forget(DETECT);
        if let Err(err) = Spawn::sh(LOCATE).cwd("/tmp").start(DETECT) {
            host::log(&format!("[claude] discovery: {err}"));
        }
    }

    /// The model probe (no `cwd`), or a folder's on main (or the default
    /// once main was removed).
    pub(super) fn probe(
        &mut self,
        cwd: Option<String>,
        imports: Option<ImportedSkills>,
    ) -> Result<(), String> {
        self.probe_for(cwd, imports, None)
    }

    /// [`Self::probe`] on `account`'s folder, where the host named one: a
    /// Work and a Personal thread in one folder each get their account's
    /// commands and skills.
    pub(super) fn probe_for(
        &mut self,
        cwd: Option<String>,
        imports: Option<ImportedSkills>,
        account: Option<&agent::ProbeAccount>,
    ) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let generation = imports.as_ref().map(|i| i.generation);
        let account_id = account.as_ref().map(|a| a.account.clone());
        let running =
            self.discovery.probes.iter().find(|(_, p)| p.cwd == cwd && p.account == account_id);
        match running.map(|(id, p)| (id.clone(), p.generation)) {
            // A probe given other skills is replaced by this one.
            Some((id, given)) if generation.is_some() && given != generation => {
                self.finish_probe(&id);
            }
            Some(_) => return Ok(()),
            None => {}
        }
        let id = format!("{PROBE}{}", self.discovery.next);
        self.discovery.next += 1;
        let mut args: Vec<String> =
            ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]
                .map(str::to_owned)
                .into();
        // Another account doesn't get main's home skills (`~/.claude`'s).
        let other_account = account.is_some_and(|a| a.account != accounts::MAIN);
        let imports = imports.map(|i| if other_account { i.for_other_account() } else { i });
        let given = imports.filter(|i| cwd.is_some() && !i.skills.is_empty());
        let prep = given.and_then(|imports| {
            let (dir, token) = self.imports_dir('p')?;
            // The app's skills too, so their names are reserved as in a
            // session.
            if let Some(builtin) = host::kv_get(SKILLS_DIR) {
                args.extend(["--plugin-dir".to_owned(), builtin]);
            }
            let (mut prep, ask) = imports::Prep::new(dir, imports);
            prep.token = token;
            Some((prep, ask))
        });
        let launch = match account {
            Some(a) => self.accounts.helper(Some(&a.account), Some(a.revision)),
            None => self.accounts.background(),
        };
        let launch = match launch {
            Ok(launch) => launch,
            // Probed again once the host acks the list.
            Err(err) => return Err(format!("[claude] model probe: {err}")),
        };
        let prefs = Prefs::of(&launch);
        let spawn =
            Spawn::new(claude_command_with(&prefs, args, prep.as_ref().map(|(prep, _)| prep)))
                .cwd(cwd.as_deref().unwrap_or("/tmp"));
        if let Err(err) = spawn.start(&id) {
            if cwd.is_none() {
                self.probe_ended();
            }
            return Err(err);
        }
        let ask = prep.as_ref().is_some_and(|(_, ask)| *ask);
        let preparing = prep.is_some();
        self.discovery.probes.insert(
            id.clone(),
            Probe {
                cwd,
                account: account_id,
                lines: process::Lines::from_offset(&id, 0),
                commands: None,
                skills: None,
                init_commands: None,
                prep: prep.map(|(prep, _)| prep),
                generation,
            },
        );
        host::set_timer(20_000, &id);
        let second = if preparing {
            (imports::BASE, "reload_plugins")
        } else {
            ("probe-skills", "reload_skills")
        };
        for (request, subtype) in [("probe", "initialize"), second] {
            write(
                &id,
                &protocol::control_request(
                    request,
                    object([("subtype", Value::String(subtype.into()))]),
                ),
            )?;
        }
        if ask {
            self.ask_trust(&Owner::Probe(id), &prefs, &[]);
        }
        Ok(())
    }

    pub(super) fn remember_catalog(&mut self, mut models: Vec<Model>, version: Option<String>) {
        if models.is_empty() {
            return;
        }
        for m in &mut models {
            if let Some((name, desc)) = m.description.split_once(" · ")
                && let Some(version) =
                    name.strip_prefix(&m.display_name).and_then(|s| s.strip_prefix(' '))
                && version
                    .split('.')
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                m.display_name = name.to_owned();
                m.description = desc.to_owned();
            }
        }
        if self.discovery.catalog == models && self.discovery.version == version {
            return;
        }
        host::kv_set("models", Some(&models.to_json().to_string()));
        host::kv_set("version", version.as_deref());
        self.discovery.catalog = models;
        self.discovery.version = version;
        self.publish();
    }

    pub(super) fn probe_output(&mut self, id: &str) {
        let Some(probe) = self.discovery.probes.get_mut(id) else { return };
        let mut catalog = None;
        let mut answers = Vec::new();
        for line in probe.lines.read() {
            if probe.prep.is_some()
                && let Some(answer) = imports_answer(&line)
            {
                answers.push(answer);
                continue;
            }
            for event in protocol::parse_events(&line) {
                match event {
                    // With imports, the prep's lists are the probe's,
                    // unless it failed.
                    Event::Initialized { models, commands, version } => {
                        if probe.prep.is_none() {
                            probe.commands = Some(commands);
                        } else {
                            probe.init_commands = Some(commands);
                        }
                        catalog = Some((models, version));
                    }
                    Event::Skills { names } => probe.skills = Some(names),
                    Event::CommandFailed { command, .. } if command == "probe-skills" => {
                        probe.skills = Some(Vec::new())
                    }
                    _ => {}
                }
            }
        }
        if let Some((models, version)) = catalog {
            self.remember_catalog(models, version);
        }
        let owner = Owner::Probe(id.to_owned());
        for (label, response) in answers {
            self.prep_answer(&owner, label, &response);
        }
        let Some(probe) = self.discovery.probes.get_mut(id) else { return };
        // A failed prep: what the probe listed itself.
        if probe.prep.as_ref().is_some_and(|p| p.done && p.commands.is_none())
            && probe.commands.is_none()
        {
            probe.commands = probe.init_commands.clone();
        }
        let done = probe.commands.is_some() && (probe.cwd.is_none() || probe.skills.is_some());
        if done {
            self.finish_probe(id);
        }
    }

    /// The model-list probe is over, with or without a list: stop saying
    /// it's loading.
    fn probe_ended(&mut self) {
        if !std::mem::replace(&mut self.discovery.probed, true) {
            self.publish();
        }
    }

    pub(super) fn finish_probe(&mut self, id: &str) {
        let Some(probe) = self.discovery.probes.remove(id) else { return };
        process::kill(id);
        if probe.cwd.is_none() {
            self.probe_ended();
        }
        if probe.prep.is_some() {
            self.sweep_imports();
        }
        // Nothing of ours that isn't verified, whatever the list came from.
        let offers = |name: &str| probe.prep.as_ref().is_none_or(|p| p.offers(name));
        let mut skills = probe.skills.unwrap_or_default();
        skills.retain(|n| offers(n));
        if let (Some(cwd), Some(commands)) = (probe.cwd, probe.commands) {
            let commands = commands
                .into_iter()
                .filter(|c| offers(&c.name))
                .map(|c| SlashCommand {
                    name: c.name,
                    description: c.description,
                    argument_hint: c.argument_hint,
                })
                .collect::<Vec<_>>();
            let reported = match &probe.account {
                Some(account) => host::agent_account_commands(&cwd, account, &commands, &skills),
                None => host::agent_project_commands(&cwd, &commands, &skills),
            };
            if let Err(e) = reported {
                host::log(&e);
            }
        }
    }

    pub(super) fn discovery_event(&mut self, event: &HostEvent) -> bool {
        match event {
            HostEvent::ProcessExited((id, code)) if id == DETECT => {
                self.discovery.installed = Some(*code == Some(0));
                process::forget(id);
                if std::mem::take(&mut self.discovery.enable_after_detect) {
                    if *code == Some(0) {
                        self.enabled = true;
                        host::kv_set("enabled", Some("on"));
                        self.publish_allowance();
                    } else {
                        self.settings.claude_off_error =
                            Some("Install Claude Code and try again.".into());
                    }
                }
                self.publish();
                if self.enabled
                    && *code == Some(0)
                    && let Err(err) = self.probe(None, None)
                {
                    host::log(&err);
                }
            }
            HostEvent::ProcessOutput((id, _)) if id.starts_with(PROBE) => self.probe_output(id),
            HostEvent::ProcessExited((id, _)) if id.starts_with(PROBE) => {
                self.probe_output(id);
                self.finish_probe(id);
                process::forget(id);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{PROFILE, Prefs, command_with_prefs, imports, with_prefs};

    /// Main moved: nothing of the old login's reading is kept, so the next
    /// one published is built from nothing (`main_moved` withdraws the
    /// published one too, a host call these tests can't make).
    #[test]
    fn a_main_move_withdraws_the_old_reading() {
        use super::{Claude, SOURCE, usage};
        let mut claude = Claude {
            enabled: true,
            usage: Some((usage::Report::default(), 1)),
            usage_account: Some("/Users/me/.claude".into()),
            ..Claude::default()
        };
        claude.discovery.probed = true;
        claude.discovery.catalog =
            vec![hal_sdk::agent::Model { value: "opus".into(), ..Default::default() }];
        claude.forget_main_readings();
        assert_eq!(claude.discovery.catalog.len(), 1, "named until the probe answers");
        assert!(claude.allowance.current(SOURCE).is_none(), "nothing to build on");
        assert!(claude.usage.is_none() && claude.usage_account.is_none());
        let next = claude.allowance_source().unwrap();
        assert!(next.groups.is_empty() && next.fetched_at.is_none(), "no old reading");
        assert!(!claude.discovery.probed, "probed again on the new login");
    }

    fn prefs(chosen: &str, cache_1h: bool, strip_auth: bool) -> Prefs {
        Prefs { config_dir: chosen.to_owned(), cache_1h, strip_auth }
    }

    #[test]
    fn launch_passes_config_and_arguments_literally() {
        let run = |chosen: &str, cache: bool| {
            let args = [
                "-c",
                r#"printf '%s|%s|%s' "${CLAUDE_CONFIG_DIR-unset}" "${ENABLE_PROMPT_CACHING_1H-unset}" "$1""#,
                "probe",
                "$HOME/test ; x",
            ];
            let cmd = command_with_prefs(
                args.map(str::to_owned).into(),
                &prefs(chosen, cache, false),
                ("", "", ""),
            );
            let result = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .env("CLAUDE_BIN", "/bin/sh")
                .env("HOME", "/test home")
                .env("CLAUDE_CONFIG_DIR", "/old")
                .env("ENABLE_PROMPT_CACHING_1H", "bad")
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        // ~/.claude is passed like any other folder, never left unset.
        assert_eq!(run("~/.claude", false), "/test home/.claude|unset|$HOME/test ; x");
        assert_eq!(run("~/other dir", true), "/test home/other dir|1|$HOME/test ; x");
        assert_eq!(run("", true), "/old|1|$HOME/test ; x");
    }

    /// An account without `env_auth` loses every auth variable, whatever
    /// the thread's environment set; one with it keeps them. The values
    /// never reach argv.
    #[test]
    fn the_launch_removes_auth_variables_for_an_account_without_env_auth() {
        let run = |strip: bool| {
            let args = [
                "-c",
                r#"printf '%s|%s|%s|%s|%s' "${ANTHROPIC_AUTH_TOKEN-unset}" "${ANTHROPIC_API_KEY-unset}" "${ANTHROPIC_BASE_URL-unset}" "${CLAUDE_CODE_OAUTH_TOKEN-unset}" "${CLAUDE_CONFIG_DIR-unset}""#,
                "probe",
            ];
            let cmd = command_with_prefs(
                args.map(str::to_owned).into(),
                &prefs("/tmp/example-work", false, strip),
                ("", "", ""),
            );
            assert!(!cmd.iter().any(|a| a.contains("secret")), "{cmd:?}");
            let result = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .env("CLAUDE_BIN", "/bin/sh")
                .env("ANTHROPIC_AUTH_TOKEN", "secret-1")
                .env("ANTHROPIC_API_KEY", "secret-2")
                .env("ANTHROPIC_BASE_URL", "https://example.com")
                .env("CLAUDE_CODE_OAUTH_TOKEN", "secret-3")
                .env("CLAUDE_CONFIG_DIR", "/elsewhere")
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        assert_eq!(run(true), "unset|unset|unset|unset|/tmp/example-work");
        assert_eq!(run(false), "secret-1|secret-2|https://example.com|secret-3|/tmp/example-work");
        // Every variable the script removes is one the list names.
        for var in super::accounts::AUTH_VARS {
            assert!(PROFILE.contains(&format!(" {var}")), "{var}");
        }
    }

    /// A fresh folder, by its real path (the trust check resolves links).
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("hal-claude-{name}-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    #[cfg(unix)]
    fn the_launch_passes_the_generated_plugin_only_when_it_made_it() {
        let base = scratch("launch");
        let run_in = |cwd: &std::path::Path, imports: &str, bind: &str| {
            let args = ["-c", r#"printf '%s|' "$@""#, "probe", "x"];
            let cmd = command_with_prefs(
                args.map(str::to_owned).into(),
                &prefs("", false, false),
                (imports, bind, "0123456789abcdef"),
            );
            let out = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .current_dir(cwd)
                .env("CLAUDE_BIN", "/bin/sh")
                // An inherited variable of the old launch does nothing.
                .env("HAL_IMPORTS", base.join("inherited"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let run = |imports: &str| run_in(&base, imports, "");
        let dir = base.join("imports/s1-1").display().to_string();
        assert_eq!(run(""), "x|");
        assert!(!base.join("inherited").exists());
        assert_eq!(run(&dir), format!("x|--plugin-dir|{dir}|"));
        let manifest =
            std::fs::read_to_string(format!("{dir}/.claude-plugin/plugin.json")).unwrap();
        assert!(manifest.contains(r#""name":"hal-imported""#));
        // There already: made by someone else, so not passed.
        assert_eq!(run(&dir), "x|");
        // With repository skills, only in the folder they were found for,
        // by its real path: the trust check is for that one.
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&repo, base.join("alias")).unwrap();
        let (repo_s, other) =
            (repo.display().to_string(), base.join("other").display().to_string());
        let dir = base.join("imports/s1-2").display().to_string();
        assert_eq!(run_in(&base, &dir, &repo_s), "x|", "another folder");
        assert!(!std::path::Path::new(&dir).exists());
        assert_eq!(run_in(&base.join("alias"), &dir, &other), "x|", "another real path");
        assert_eq!(run_in(&base.join("alias"), &dir, &repo_s), format!("x|--plugin-dir|{dir}|"));
        // A shared parent others may write to is refused.
        let open = base.join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o777))
            .unwrap();
        assert_eq!(run(&open.join("s1-3").display().to_string()), "x|");
        assert!(!open.join("s1-3").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_trust_check_reads_the_config_claude_would() {
        let base = scratch("trust");
        let (home, repo) = (base.join("home"), base.join("repo"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let trusting =
            format!(r#"{{"projects":{{"{}":{{"hasTrustDialogAccepted":true}}}}}}"#, repo.display());
        std::fs::write(home.join(".claude.json"), &trusting).unwrap();
        let sub = repo.join("sub").display().to_string();
        let check = |chosen: &str, env: &[(&str, &str)]| {
            let script = format!("{PROFILE}{}", imports::TRUST_SCRIPT);
            let cmd = with_prefs(script, vec![sub.clone()], &prefs(chosen, false, false));
            let mut run = std::process::Command::new(&cmd[0]);
            run.args(&cmd[1..]).env("HOME", &home).env_remove("CLAUDE_CONFIG_DIR");
            for (k, v) in env {
                run.env(k, v);
            }
            let out = run.output().unwrap();
            imports::decide_trust(&String::from_utf8(out.stdout).unwrap(), &sub).0.is_some()
        };
        assert!(check("", &[]));
        // ~/.claude is passed as CLAUDE_CONFIG_DIR, so the CLI reads the
        // `.claude.json` inside it, not the home folder's.
        assert!(!check("~/.claude", &[]));
        std::fs::write(home.join(".claude/.claude.json"), &trusting).unwrap();
        assert!(check("~/.claude", &[]));
        // Another profile reads its own folder's `.claude.json`.
        let profile = home.join("work");
        std::fs::create_dir_all(&profile).unwrap();
        assert!(!check("~/work", &[]));
        std::fs::write(profile.join(".claude.json"), &trusting).unwrap();
        assert!(check("~/work", &[]));
        // Fail closed where Claude would read elsewhere, or nothing.
        assert!(!check("", &[("CLAUDE_CODE_IGNORE_PERSISTED_TRUST", "1")]));
        // A config that isn't a regular file fails at once.
        std::fs::remove_file(home.join(".claude.json")).unwrap();
        std::fs::create_dir(home.join(".claude.json")).unwrap();
        assert!(!check("", &[]));
        // A legacy `.config.json` in the profile's folder may hold them.
        assert!(check("~/work", &[]));
        std::fs::write(profile.join(".config.json"), "{}").unwrap();
        assert!(!check("~/work", &[]));
        std::fs::remove_dir_all(&base).unwrap();
    }
}
