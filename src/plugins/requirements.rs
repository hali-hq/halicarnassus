//! Manifest prerequisites are checked off the UI thread. Only the host's fixed probes run.
use super::{
    config::{self, UiConfig},
    registry::{self, PluginRegistry},
    runtime::t,
};
use async_io::Timer;
use gpui::{App, AppContext as _, BorrowAppContext as _};
use std::{
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Setup {
    blocked: bool,
    needs_init: bool,
    ticket: Option<u64>,
    pub previous: Option<String>,
    pub error: Option<String>,
}

impl Setup {
    pub fn for_manifest(m: &t::Manifest, cx: &App) -> Self {
        let cfg = cx.global::<UiConfig>();
        let blocked = !m.requirements.is_empty()
            && (cfg.disabled.contains(&m.id)
                || cfg.verified_requirements.get(&m.id) != Some(&signature(&m.requirements)));
        Self { blocked, needs_init: blocked, ..Self::default() }
    }

    /// Tests: as if its requirements check (or its deferred `init`) failed.
    #[cfg(test)]
    pub fn set_blocked(&mut self, blocked: bool) {
        self.blocked = blocked;
    }

    pub fn ready(&self) -> bool {
        !self.blocked
    }
    pub fn checking(&self) -> bool {
        self.ticket.is_some()
    }
}

/// Only a change in the actual probes invalidates a successful check across launches.
fn signature(requirements: &[t::Requirement]) -> Vec<String> {
    requirements
        .iter()
        .map(|r| match &r.probe {
            t::RequirementProbe::Executable(name) => format!("executable:{name}"),
            t::RequirementProbe::GithubLogin => "github-login".to_owned(),
        })
        .collect()
}

fn status_changed(cx: &mut App) {
    super::interests::bump(
        super::interests::Change::topic(super::runtime::wit::hal::plugin::host::Topic::Plugins),
        cx,
    );
}

static NEXT: AtomicU64 = AtomicU64::new(1);

pub fn cancel(id: &str, cx: &mut App) {
    cx.update_global::<PluginRegistry, _>(|r, _| {
        for entry in &mut r.entries {
            if entry.id() == Some(id) {
                entry.setup.ticket = None;
            }
        }
    });
}

/// Returns false for plugins which need no checks.
pub fn check(id: &str, cx: &mut App) -> bool {
    let Some(entry) = cx.global::<PluginRegistry>().installed(id) else { return false };
    let Some(manifest) = entry.manifest.as_ref() else { return false };
    if manifest.requirements.is_empty() {
        return false;
    }
    if entry.setup.checking() {
        return true;
    }
    let requirements = manifest.requirements.clone();
    let signature = signature(&requirements);
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    let origin = entry.origin;
    cx.update_global::<PluginRegistry, _>(|r, _| {
        if let Some(e) = r.entries.iter_mut().find(|e| e.origin == origin && e.id() == Some(id)) {
            e.setup.ticket = Some(ticket);
        }
    });
    status_changed(cx);
    let id = id.to_owned();
    cx.spawn(async move |cx| {
        let result = cx.background_spawn(async move { probe(&requirements).await }).await;
        cx.update(|cx| finish(&id, ticket, signature, result, cx));
    })
    .detach();
    true
}

#[derive(Debug)]
enum Failure {
    Missing(String),
    Uncertain(String),
}

async fn probe(requirements: &[t::Requirement]) -> Result<(), Failure> {
    for r in requirements {
        let missing = || Failure::Missing(format!("{}: {}", r.title, r.instructions));
        match &r.probe {
            t::RequirementProbe::Executable(name) => {
                let path = std::env::var_os("PATH").unwrap_or_default();
                if !on_path(name, &path) {
                    return Err(missing());
                }
            }
            t::RequirementProbe::GithubLogin => {
                let mut cmd = async_process::Command::new("gh");
                // auth status also calls an offline token "invalid". A read-only API request
                // distinguishes a rejected credential from DNS, TLS and service errors.
                cmd.args(["api", "--hostname", "github.com", "--silent", "rate_limit"])
                    .current_dir("/")
                    .env("GH_PROMPT_DISABLED", "1")
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                let output = cmd.output();
                let timeout = Timer::after(Duration::from_secs(15));
                futures::pin_mut!(output, timeout);
                let futures::future::Either::Left((out, _)) =
                    futures::future::select(output, timeout).await
                else {
                    return Err(Failure::Uncertain(
                        "GitHub did not answer. Check your connection and try again.".into(),
                    ));
                };
                let out = out.map_err(|e| {
                    Failure::Uncertain(format!("Could not check GitHub sign-in: {e}"))
                })?;
                if !out.status.success() {
                    let msg = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                    if login_required(&msg) {
                        return Err(missing());
                    }
                    return Err(Failure::Uncertain(
                        "Could not verify GitHub sign-in. Check your connection and try again."
                            .into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn login_required(stderr: &str) -> bool {
    ["gh auth login", "not logged", "bad credentials", "http 401"]
        .iter()
        .any(|s| stderr.contains(s))
}

#[cfg(windows)]
fn on_path(name: &str, path: &std::ffi::OsStr) -> bool {
    crate::processes::sys::find_on_path(name, path).is_some()
}

#[cfg(unix)]
fn on_path(name: &str, path: &std::ffi::OsStr) -> bool {
    std::path::Path::new(name).file_name().is_some_and(|n| n == name)
        && std::env::split_paths(path)
            .filter(|p| p.is_absolute())
            .any(|dir| dir.join(name).metadata().is_ok_and(|m| m.is_file() && executable(&m)))
}

#[cfg(unix)]
fn executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

fn finish(
    id: &str,
    ticket: u64,
    signature: Vec<String>,
    result: Result<(), Failure>,
    cx: &mut App,
) {
    let Some(entry) = cx.global::<PluginRegistry>().installed(id) else { return };
    if entry.setup.ticket != Some(ticket) {
        return;
    }
    let was_enabled = entry.setup.ready() && !cx.global::<UiConfig>().disabled.contains(id);
    let block = result.is_err() && !(was_enabled && matches!(result, Err(Failure::Uncertain(_))));
    if block && was_enabled {
        registry::set_enabled(id, false, cx);
    }
    let error = result.err().map(|e| match e {
        Failure::Missing(s) | Failure::Uncertain(s) => s,
    });
    let init = cx.update_global::<PluginRegistry, _>(|r, _| {
        let entry = r.entries.iter_mut().find(|e| e.setup.ticket == Some(ticket))?;
        entry.setup.ticket = None;
        entry.setup.blocked = block;
        entry.setup.error.clone_from(&error);
        if !block && std::mem::take(&mut entry.setup.needs_init) {
            Some((entry.instance.clone()?, entry.setup.previous.take()))
        } else {
            None
        }
    });
    if let Some(message) = error {
        if block && cx.global::<UiConfig>().verified_requirements.contains_key(id) {
            config::update(cx, |c| {
                c.verified_requirements.remove(id);
            });
        }
        if was_enabled
            && block
            && let Err(e) = super::notifications::notify_from_hal(
                t::NotificationSpec {
                    key: format!("setup-{id}"),
                    kind: "plugin.setup".into(),
                    level: t::NotificationLevel::Warning,
                    title: format!("{id} needs setup"),
                    body: Some(format!("{message} Open Settings › Plugins to check again.")),
                    open: None,
                    actions: Vec::new(),
                    sticky: false,
                },
                cx,
            )
        {
            plugin_log!(id, "[setup] notification: {e}");
        }
        registry::broadcast(t::HostEvent::PluginsChanged, cx);
        return;
    }
    let effects = if let Some((instance, previous)) = init {
        let mut plugin = instance.borrow_mut();
        if let Err(error) = plugin.call_init(cx, previous) {
            drop(plugin);
            cx.update_global::<PluginRegistry, _>(|r, _| {
                if let Some(entry) = r.entries.iter_mut().find(|e| {
                    e.instance.as_ref().is_some_and(|p| std::rc::Rc::ptr_eq(p, &instance))
                }) {
                    entry.setup.blocked = true;
                    entry.setup.needs_init = true;
                    entry.error = Some(error);
                }
            });
            registry::plugins_changed(cx);
            return;
        }
        std::mem::take(&mut plugin.state().effects)
    } else {
        Vec::new()
    };
    let config = cx.global::<UiConfig>();
    let was_disabled = config.disabled.contains(id);
    if was_disabled || config.verified_requirements.get(id) != Some(&signature) {
        config::update(cx, |c| {
            c.disabled.remove(id);
            c.verified_requirements.insert(id.to_owned(), signature);
        });
    }
    if was_disabled {
        // Reads skipped what it published while it was off.
        super::channels::announce(id, cx);
    }
    registry::apply_effects(id, effects, cx);
    if was_enabled {
        status_changed(cx);
    } else {
        registry::plugins_changed(cx);
        super::fs::plugin_enabled(id, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sign_in_is_required_only_for_authentication_errors() {
        assert!(login_required("please run: gh auth login"));
        assert!(login_required("gh: bad credentials (http 401)"));
        assert!(!login_required("invalid tls certificate"));
        assert!(!login_required("connection refused"));
        assert!(!login_required("gh: api rate limit exceeded (http 403)"));
    }

    // Windows' lookup is `processes::sys`'s, tested there.
    #[cfg(unix)]
    #[test]
    fn executable_is_a_command_name_on_path() {
        let path = std::ffi::OsStr::new("/bin");
        assert!(on_path("sh", path));
        assert!(!on_path("/bin/sh", path));
        assert!(!on_path("../bin/sh", path));
        assert!(!on_path("hal-no-such-program-for-test", path));
    }
}
