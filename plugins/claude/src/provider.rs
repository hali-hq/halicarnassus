//! Discovery, project completions and command environment for Claude Code.

use super::*;
use hal_sdk::agent::{CommandInfo, Model};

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

pub(super) fn claude_command(args: Vec<String>) -> Vec<String> {
    command_with_prefs(
        args,
        host::kv_get("config-dir").unwrap_or_default(),
        host::kv_get("cache-1h").as_deref() == Some("on"),
    )
}

fn command_with_prefs(args: Vec<String>, chosen: String, cache_1h: bool) -> Vec<String> {
    let script = format!(
        r#"unset CLAUDECODE CLAUDE_CODE_ENTRYPOINT
bin=$({LOCATE}) || {{ echo 'Claude Code CLI not found.' >&2; exit 127; }}
case "$1" in
  "") ;;
  "~/.claude"|"$HOME/.claude") unset CLAUDE_CONFIG_DIR ;;
  "~/"*) export CLAUDE_CONFIG_DIR="$HOME/${{1#\~/}}" ;;
  *) export CLAUDE_CONFIG_DIR="$1" ;;
esac
if [ "$2" = on ]; then export ENABLE_PROMPT_CACHING_1H=1; else unset ENABLE_PROMPT_CACHING_1H; fi
shift 2
exec "$bin" "$@""#
    );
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
    probes: BTreeMap<String, Probe>,
    next: u64,
    /// A probe for the model list has ended (or couldn't start) since the
    /// config last changed: an empty catalog after that isn't "loading".
    probed: bool,
}

struct Probe {
    cwd: Option<String>,
    lines: process::Lines,
    commands: Option<Vec<CommandInfo>>,
    skills: Option<Vec<String>>,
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

    fn publish(&self) {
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
            off: !self.enabled,
            echoes: true,
            fast_model,
            models,
            note: self.discovery.version.clone().unwrap_or_default(),
            imports_skills: false,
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

    pub(super) fn config_changed(&mut self) {
        for id in std::mem::take(&mut self.discovery.probes).into_keys() {
            process::kill(&id);
        }
        // Another folder: another account, whose allowance isn't read yet.
        self.stop_usage();
        self.usage = None;
        self.usage_error = None;
        self.usage_account = Some(host::claude_config().current);
        self.publish_allowance();
        self.discovery.catalog.clear();
        self.discovery.version = None;
        self.discovery.probed = false;
        host::kv_set("models", None);
        host::kv_set("version", None);
        self.publish();
        if self.enabled
            && self.discovery.installed == Some(true)
            && let Err(err) = self.probe(None)
        {
            host::log(&err);
        }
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

    pub(super) fn probe(&mut self, cwd: Option<String>) -> Result<(), String> {
        if !self.enabled || self.discovery.probes.values().any(|p| p.cwd == cwd) {
            return Ok(());
        }
        let id = format!("{PROBE}{}", self.discovery.next);
        self.discovery.next += 1;
        let cmd = claude_command(
            ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]
                .map(str::to_owned)
                .into(),
        );
        if let Err(err) = Spawn::new(cmd).cwd(cwd.as_deref().unwrap_or("/tmp")).start(&id) {
            if cwd.is_none() {
                self.probe_ended();
            }
            return Err(err);
        }
        self.discovery.probes.insert(
            id.clone(),
            Probe { cwd, lines: process::Lines::from_offset(&id, 0), commands: None, skills: None },
        );
        host::set_timer(20_000, &id);
        for (request, subtype) in [("probe", "initialize"), ("probe-skills", "reload_skills")] {
            write(
                &id,
                &protocol::control_request(
                    request,
                    object([("subtype", Value::String(subtype.into()))]),
                ),
            )?;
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
        for line in probe.lines.read() {
            for event in protocol::parse_events(&line) {
                match event {
                    Event::Initialized { models, commands, version } => {
                        probe.commands = Some(commands);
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
        let done = probe.commands.is_some() && (probe.cwd.is_none() || probe.skills.is_some());
        if let Some((models, version)) = catalog {
            self.remember_catalog(models, version);
        }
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
        if let (Some(cwd), Some(commands)) = (probe.cwd, probe.commands) {
            let commands = commands
                .into_iter()
                .map(|c| SlashCommand {
                    name: c.name,
                    description: c.description,
                    argument_hint: c.argument_hint,
                })
                .collect::<Vec<_>>();
            if let Err(e) =
                host::agent_project_commands(&cwd, &commands, &probe.skills.unwrap_or_default())
            {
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
                    && let Err(err) = self.probe(None)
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
    use super::command_with_prefs;

    #[test]
    fn launch_passes_config_and_arguments_literally() {
        let run = |chosen: &str, cache: bool| {
            let args = [
                "-c",
                r#"printf '%s|%s|%s' "${CLAUDE_CONFIG_DIR-unset}" "${ENABLE_PROMPT_CACHING_1H-unset}" "$1""#,
                "probe",
                "$HOME/test ; x",
            ];
            let cmd = command_with_prefs(args.map(str::to_owned).into(), chosen.into(), cache);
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
        assert_eq!(run("~/.claude", false), "unset|unset|$HOME/test ; x");
        assert_eq!(run("~/other dir", true), "/test home/other dir|1|$HOME/test ; x");
        assert_eq!(run("", true), "/old|1|$HOME/test ; x");
    }
}
