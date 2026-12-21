//! Discovery, project completions and command environment for Claude Code.

use super::*;
use hal_sdk::agent::{CommandInfo, ImportedSkills, Model};
use imports::MAKE_DIR;
use setup::{Owner, SKILLS_DIR, imports_answer};

// Respect an explicit CLI override and installations made before the login
// shell PATH included ~/.local/bin. No user-controlled text is shell code.
pub(super) const LOCATE: &str = r#"if [ -n "${CLAUDE_BIN:-}" ]; then command -v "$CLAUDE_BIN"; exit; fi
command -v claude && exit
for path in "$HOME/.local/bin/claude" "$HOME/.claude/local/claude" /opt/homebrew/bin/claude /usr/local/bin/claude; do
    if [ -x "$path" ] && [ -f "$path" ]; then printf '%s\n' "$path"; exit; fi
done
exit 1"#;

const DETECT: &str = "provider-detect";
const PROBE: &str = "provider-probe-";

/// The launch preferences a process starts with: the config folder (as
/// the setting has it) and 1-hour prompt caching.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Prefs {
    pub config_dir: String,
    pub cache_1h: bool,
}
persist!(Prefs { config_dir, cache_1h });

impl Prefs {
    /// As they're set now, for the default account.
    pub(super) fn current() -> Self {
        Self::for_account(None)
    }

    /// As they're set now, for account `id` (else the default).
    pub(super) fn for_account(id: Option<&str>) -> Self {
        Self {
            config_dir: accounts::Accounts::load().dir(id),
            cache_1h: host::kv_get("cache-1h").as_deref() == Some("on"),
        }
    }
}

/// The command that runs `claude` with `args`, in the chosen config folder.
/// With a prep, the launch script first makes its generated plugin folder
/// ([`MAKE_DIR`]) and passes it as `--plugin-dir` only if it did.
pub(super) fn claude_command(args: Vec<String>, prep: Option<&imports::Prep>) -> Vec<String> {
    claude_command_with(&Prefs::current(), args, prep, None)
}

/// [`claude_command`] with these preferences. With `skills` (the app's
/// skills folder, which `args` pass as `--plugin-dir`), the launch script
/// first writes its manifest ([`skills_manifest`]).
pub(super) fn claude_command_with(
    prefs: &Prefs,
    args: Vec<String>,
    prep: Option<&imports::Prep>,
    skills: Option<&str>,
) -> Vec<String> {
    command_with_prefs(
        args,
        prefs.config_dir.clone(),
        prefs.cache_1h,
        prep.map_or(("", "", ""), |p| (p.dir.as_str(), p.bind_cwd(), p.token.as_str())),
        skills.unwrap_or_default(),
    )
}

/// Part of the launch script: with the app's skills folder in `$6`, writes
/// its `.claude-plugin/plugin.json` ([`hal_settings::MANIFEST`]) unless it
/// holds that already. Written aside and moved into place, so a session
/// starting at the same time reads the old file or the new one. If it can't
/// be written, `claude` starts all the same.
fn skills_manifest() -> String {
    let manifest = hal_settings::MANIFEST;
    format!(
        r#"skills=$6
if [ -n "$skills" ]; then
  manifest='{manifest}'
  file=$skills/.claude-plugin/plugin.json
  if [ "$(/bin/cat -- "$file" 2>/dev/null)" != "$manifest" ]; then
    {{ /bin/mkdir -p -- "$skills/.claude-plugin" && printf '%s\n' "$manifest" > "$file.$$" && /bin/mv -f -- "$file.$$" "$file"; }} 2>/dev/null \
      || {{ /bin/rm -f -- "$file.$$"; echo 'hal: the app skills package manifest could not be written' >&2; }}
  fi
fi
"#
    )
}

/// Sets the config folder (`$1`, as the setting has it) and prompt caching
/// (`$2`), then drops both arguments.
const PROFILE: &str = r#"case "$1" in
  "") ;;
  "~/"*)
    case ${USERPROFILE:-} in
      [A-Za-z]:*) h=$USERPROFILE ;;
      *) h=$HOME ;;
    esac
    export CLAUDE_CONFIG_DIR="$h/${1#\~/}"
    ;;
  *) export CLAUDE_CONFIG_DIR="$1" ;;
esac
if [ "$2" = on ]; then export ENABLE_PROMPT_CACHING_1H=1; else unset ENABLE_PROMPT_CACHING_1H; fi
shift 2
"#;

/// `imports`: the generated folder, the folder the process must run in for
/// it, and its token ([`MAKE_DIR`]'s `$3`, `$4` and `$5`; empty for none).
/// `skills`: the app's skills folder ([`skills_manifest`]'s `$6`; empty for
/// none).
fn command_with_prefs(
    args: Vec<String>,
    chosen: String,
    cache_1h: bool,
    imports: (&str, &str, &str),
    skills: &str,
) -> Vec<String> {
    let skills_manifest = skills_manifest();
    let script = format!(
        r#"{MAKE_DIR}{skills_manifest}unset CLAUDECODE CLAUDE_CODE_ENTRYPOINT
bin=$({LOCATE}) || {{ echo 'Claude Code CLI not found.' >&2; exit 127; }}
{PROFILE}shift 4
if [ -n "$made" ]; then set -- "$@" --plugin-dir "$imports"; fi
exec "$bin" "$@""#
    );
    let mut cmd = with_prefs(script, Vec::new(), chosen, cache_1h);
    cmd.extend([
        imports.0.to_owned(),
        imports.1.to_owned(),
        imports.2.to_owned(),
        skills.to_owned(),
    ]);
    cmd.extend(args);
    cmd
}

fn with_prefs(script: String, args: Vec<String>, chosen: String, cache_1h: bool) -> Vec<String> {
    let mut cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        script,
        "claude".into(),
        chosen,
        if cache_1h { "on" } else { "off" }.into(),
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
        prefs.config_dir.clone(),
        false,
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

/// What the provider offers: every account's models, the default
/// account's first, each id once. The picker lists each account's own
/// (the accounts channel); this list is what the host checks ids against.
fn all_models(
    catalogs: &BTreeMap<String, Vec<Model>>,
    accounts: &accounts::Accounts,
) -> Vec<Model> {
    let default = catalogs.get(&accounts.default);
    let mut out: Vec<Model> = Vec::new();
    for m in default.into_iter().chain(catalogs.values()).flatten() {
        if !out.iter().any(|o| o.value == m.value) {
            out.push(m.clone());
        }
    }
    out
}

#[derive(Default)]
pub(super) struct Discovery {
    pub(super) installed: Option<bool>,
    enable_after_detect: bool,
    /// Each account's models, by account id, as its folder's CLI lists them.
    catalogs: BTreeMap<String, Vec<Model>>,
    version: Option<String>,
    pub(super) probes: BTreeMap<String, Probe>,
    next: u64,
    /// A probe for the model list has ended (or couldn't start) since the
    /// config last changed: an empty catalog after that isn't "loading".
    probed: bool,
    /// A model-list probe since the last ask ended without a list, or the
    /// CLI wasn't found (Settings says so).
    list_failed: bool,
}

pub(super) struct Probe {
    cwd: Option<String>,
    /// The account it runs on: its folder is `CLAUDE_CONFIG_DIR`.
    account: String,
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
        self.enabled = host::kv_get("enabled").as_deref() == Some("on");
        self.discovery.catalogs = accounts::stored_models();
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

    fn publish(&self) {
        let available = self.enabled && self.discovery.installed == Some(true);
        let accounts = accounts::Accounts::load();
        let models =
            if available { all_models(&self.discovery.catalogs, &accounts) } else { Vec::new() };
        // Each account's `/limit-reset` screen, the one command Terminal
        // runs for us.
        let home = host::home_dir();
        let sign_in =
            accounts.list.iter().map(|a| super::limit_reset_args(&a.dir, &home)).collect();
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
                    Some(installed) => installed && models.is_empty() && !self.discovery.probed,
                },
            utility: Some(agent::Utility::Standalone),
            name: "Claude Code".into(),
            available,
            installed: self.discovery.installed,
            cant_move: None,
            prepares: true,
            off: !self.enabled,
            echoes: true,
            fast_model,
            models,
            note: self.discovery.version.clone().unwrap_or_default(),
            imports_skills: true,
            blurb: "Anthropic's coding agent.".into(),
            install_url: Some("https://claude.com/claude-code".into()),
            resume_hint: Some("Resumes with claude --resume".into()),
            icon: Some(super::ICON.into()),
            diagrams_skill: Some("halicarnassus:diagrams".into()),
            sign_in,
            prices: prices::all(),
            models_dev: vec!["anthropic".into()],
            ..ProviderInfo::default()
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
        }
        self.publish();
        self.publish_allowance();
        Ok(())
    }

    pub(super) fn config_changed(&mut self) {
        for id in std::mem::take(&mut self.discovery.probes).into_keys() {
            process::kill(&id);
        }
        self.discovery.catalogs.clear();
        self.discovery.version = None;
        self.discovery.probed = false;
        host::kv_set(accounts::MODELS, None);
        host::kv_set("version", None);
        accounts::Accounts::load().publish();
        self.publish();
        if self.discovery.installed == Some(true) {
            self.probe_models();
        }
    }

    /// Probe every account's model list, each in its own folder.
    pub(super) fn probe_models(&mut self) {
        self.discovery.list_failed = false;
        for account in accounts::Accounts::load().list {
            if let Err(err) = self.probe(None, None, Some(account.id)) {
                host::log(&err);
                self.discovery.list_failed = true;
            }
        }
        host::request_render();
    }

    /// Settings' Refresh: ask each account's CLI for its models again (find
    /// the CLI first if it wasn't there).
    pub(super) fn refresh_models(&mut self) {
        if self.discovery.installed == Some(true) {
            self.probe_models();
        } else {
            self.detect();
        }
    }

    /// A model-list probe is running (Settings shows a spinner).
    pub(super) fn listing_models(&self) -> bool {
        self.discovery.probes.values().any(|p| p.cwd.is_none())
    }

    /// A model-list probe since the last ask got no list.
    pub(super) fn list_failed(&self) -> bool {
        self.discovery.list_failed
    }

    /// The CLI version the last model list came from.
    pub(super) fn cli_version(&self) -> Option<&str> {
        self.discovery.version.as_deref()
    }

    pub(super) fn detect(&mut self) {
        if process::is_running(DETECT) {
            return;
        }
        process::forget(DETECT);
        if let Err(err) = Spawn::sh(LOCATE).cwd(&hal_sdk::process::temp_dir()).start(DETECT) {
            host::log(&format!("[claude] discovery: {err}"));
        }
    }

    pub(super) fn probe(
        &mut self,
        cwd: Option<String>,
        imports: Option<ImportedSkills>,
        account: Option<String>,
    ) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let accounts = accounts::Accounts::load();
        let account =
            accounts.resolve(account.as_deref()).map(|a| a.id.clone()).unwrap_or_default();
        let generation = imports.as_ref().map(|i| i.generation);
        let running =
            self.discovery.probes.iter().find(|(_, p)| p.cwd == cwd && p.account == account);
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
        let given = imports.filter(|i| cwd.is_some() && !i.skills.is_empty());
        let mut skills = None;
        let prep = given.and_then(|imports| {
            let (dir, token) = self.imports_dir('p')?;
            // The app's skills too, so their names are reserved as in a
            // session.
            if let Some(builtin) = host::kv_get(SKILLS_DIR) {
                args.extend(["--plugin-dir".to_owned(), builtin.clone()]);
                skills = Some(builtin);
            }
            let (mut prep, ask) = imports::Prep::new(dir, imports);
            prep.token = token;
            Some((prep, ask))
        });
        let prefs = Prefs::for_account(Some(&account));
        let prep_ref = prep.as_ref().map(|(prep, _)| prep);
        let spawn = Spawn::new(claude_command_with(&prefs, args, prep_ref, skills.as_deref()))
            .cwd(&cwd.clone().unwrap_or_else(hal_sdk::process::temp_dir));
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
                account,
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

    /// Account `account`'s catalog, as a session or probe in its folder
    /// listed it.
    pub(super) fn remember_catalog(
        &mut self,
        account: &str,
        mut models: Vec<Model>,
        version: Option<String>,
    ) {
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
        if self.discovery.catalogs.get(account) == Some(&models)
            && self.discovery.version == version
        {
            return;
        }
        self.discovery.catalogs.insert(account.to_owned(), models);
        self.discovery.version = version;
        host::kv_set(accounts::MODELS, Some(&self.discovery.catalogs.to_json().to_string()));
        host::kv_set("version", self.discovery.version.as_deref());
        accounts::Accounts::load().publish();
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
            let account = probe.account.clone();
            self.remember_catalog(&account, models, version);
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
            // Its commands come with its model list (`Initialized`).
            self.discovery.list_failed |= probe.commands.is_none();
            self.probe_ended();
            host::request_render();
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
            if let Err(e) = host::agent_project_commands(&cwd, &commands, &skills) {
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
                if *code == Some(0) {
                    self.probe_models();
                } else {
                    self.discovery.list_failed = true;
                    host::request_render();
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
    use super::{PROFILE, command_with_prefs, imports, with_prefs};

    #[test]
    fn the_provider_offers_every_accounts_models_once_default_first() {
        use super::{BTreeMap, Model, accounts::Accounts, all_models};
        let model = |value: &str| Model { value: value.into(), ..Model::default() };
        let mut accounts = Accounts::first("~/.claude".into());
        accounts.add("Local", "~/.claude-local").unwrap();
        accounts.default = "local".into();
        let catalogs = BTreeMap::from([
            ("main".to_owned(), vec![model("opus"), model("sonnet")]),
            ("local".to_owned(), vec![model("opus"), model("my-local-model")]),
        ]);
        let values: Vec<_> =
            all_models(&catalogs, &accounts).into_iter().map(|m| m.value).collect();
        assert_eq!(values, ["opus", "my-local-model", "sonnet"]);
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
                chosen.into(),
                cache,
                ("", "", ""),
                "",
            );
            let result = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .env("CLAUDE_BIN", "/bin/sh")
                .env("HOME", "/test home")
                .env_remove("USERPROFILE")
                .env("CLAUDE_CONFIG_DIR", "/old")
                .env("ENABLE_PROMPT_CACHING_1H", "bad")
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        // Every account's folder is exported, ~/.claude included.
        assert_eq!(run("~/.claude", false), "/test home/.claude|unset|$HOME/test ; x");
        assert_eq!(
            run("/Users/me/.claude-work", false),
            "/Users/me/.claude-work|unset|$HOME/test ; x"
        );
        assert_eq!(run("~/other dir", true), "/test home/other dir|1|$HOME/test ; x");
        assert_eq!(run("", true), "/old|1|$HOME/test ; x");

        // On Windows a drive-letter `USERPROFILE` wins over MSYS2's `$HOME`
        // for `~/…`; on Unix (e.g. WSL with `USERPROFILE=/mnt/c/…`) `$HOME`
        // still wins, matching `host::home_dir()`.
        let run_home = |home: &str, userprofile: &str| {
            let cmd = command_with_prefs(
                ["-c", r#"printf '%s' "$CLAUDE_CONFIG_DIR""#, "probe"].map(str::to_owned).into(),
                "~/.claude-work".into(),
                false,
                ("", "", ""),
                "",
            );
            let result = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .env("CLAUDE_BIN", "/bin/sh")
                .env("HOME", home)
                .env("USERPROFILE", userprofile)
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        assert_eq!(run_home("/c/Users/Other", r"C:\Users\Ada"), r"C:\Users\Ada/.claude-work");
        assert_eq!(run_home("/home/ada", "/mnt/c/Users/Ada"), "/home/ada/.claude-work");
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

    /// The app's skills folder gets its `plugin.json` before `claude`
    /// starts: written when missing or different, left alone when it's the
    /// same, and `claude` starts all the same when it can't be written.
    #[test]
    #[cfg(unix)]
    fn the_launch_writes_the_skills_manifest() {
        let base = scratch("manifest");
        let run = |skills: &str| {
            let args = ["-c", r#"printf '%s|' "$@""#, "probe", "x"];
            let cmd = command_with_prefs(
                args.map(str::to_owned).into(),
                String::new(),
                false,
                ("", "", ""),
                skills,
            );
            let out = std::process::Command::new(&cmd[0])
                .args(&cmd[1..])
                .current_dir(&base)
                .env("CLAUDE_BIN", "/bin/sh")
                .output()
                .unwrap();
            (out.status.success(), String::from_utf8(out.stdout).unwrap())
        };
        let skills = base.join("agent-skills");
        let path = skills.join(".claude-plugin/plugin.json");
        let expected = format!("{}\n", super::hal_settings::MANIFEST);
        // As the app wrote it before: the same file for the CLI.
        assert!(expected.starts_with("{\n  \"name\": \"halicarnassus\",\n  \"version\": "));
        assert!(expected.ends_with(
            "\"description\": \"Change the Halicarnassus app from inside it: create and customize \
             its plugins.\"\n}\n"
        ));
        assert_eq!(run(skills.to_str().unwrap()), (true, "x|".to_owned()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        // An older one is replaced; nothing else is left in the folder.
        std::fs::write(&path, "{}").unwrap();
        run(skills.to_str().unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(names.len(), 1);
        // None given: nothing written (not in the folder it runs in either).
        assert_eq!(run(""), (true, "x|".to_owned()));
        assert!(!base.join(".claude-plugin").exists());
        // Can't be written (a file where the folder goes): it still starts.
        let blocked = base.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join(".claude-plugin"), "").unwrap();
        assert_eq!(run(blocked.to_str().unwrap()), (true, "x|".to_owned()));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn the_launch_passes_the_generated_plugin_only_when_it_made_it() {
        let base = scratch("launch");
        let run_in = |cwd: &std::path::Path, imports: &str, bind: &str| {
            let args = ["-c", r#"printf '%s|' "$@""#, "probe", "x"];
            let cmd = command_with_prefs(
                args.map(str::to_owned).into(),
                String::new(),
                false,
                (imports, bind, "0123456789abcdef"),
                "",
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
            let cmd = with_prefs(script, vec![sub.clone()], chosen.to_owned(), false);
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
