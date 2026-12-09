//! `hal remote …` and `hal project …`: running a headless server
//! (`halicarnassus --headless`, T-m53m) from its terminal, where there's no
//! Settings to turn remote access on, pair a phone or open a project.
//!
//! Letting phones in stays the user's call: the commands that do (`on`,
//! `pair`, `forget`, `lan`, `serve`) work only on a headless instance (a windowed one has
//! Settings for it), and not for one of the app's own threads using `hal`
//! (`HAL_THREAD`). That keeps agents from doing it in passing; it isn't a
//! wall against a shell running as the user, which can do what they can
//! (their files, the data folder, this socket). `hal remote
//! pair` itself runs in the `hal` client (`src/bin/hal/remote_pair.rs`),
//! which drives `pair-offer`, `pair-wait` and `pair-answer` here: it shows
//! the QR code, then asks the person at the terminal to compare the digits.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use futures::future;
use gpui::{App, AppContext as _, AsyncApp};

use super::cli::{Reply, fail, ok};
use crate::{
    app_state,
    remote::{self, Action, Info, PairingInfo},
};

/// How long `pair-answer … allow` waits for the phone to finish pairing.
const PAIRING_FINISH: Duration = Duration::from_secs(30);
/// How long after its code was used a phone's request to pair may take to
/// come (it says its name and digits once its opening is through): more
/// than the phone's own limit for that, 15 s.
const REQUEST_AFTER_USE: Duration = Duration::from_secs(30);

/// `hal remote …`. `caller`: the app thread that ran `hal`, if any.
pub async fn remote(args: &[String], caller: Option<&str>, cx: &mut AsyncApp) -> Reply {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let sub = arg(0).unwrap_or("status");
    let allowed = may_let_in(crate::headless(), caller);
    if sub != "status"
        && let Err(err) = allowed
    {
        return fail(err);
    }
    match (sub, arg(1), arg(2)) {
        ("status", None, _) => ok(cx.update(|cx| {
            let mut info = remote::info(cx);
            // Who's asking is for whoever may answer, as in Settings.
            if allowed.is_err() {
                info.pairing = remote::redact(info.pairing);
            }
            describe(&info)
        })),
        ("on" | "off", None, _) => {
            let on = sub == "on";
            cx.update(|cx| remote::act(Action::Enable(on), cx));
            ok(if on {
                "Remote access is on. `hal remote` says how clients reach it; `hal remote pair` \
                 pairs one."
            } else {
                "Remote access is off."
            })
        }
        ("forget", Some(device), None) => cx.update(|cx| forget(device, cx)),
        ("lan", Some(state @ ("on" | "off")), None) => lan(state == "on", cx).await,
        ("serve", None, _) => serve(cx).await,
        ("pair", None, _) => fail(
            "`hal remote pair` asks you to compare digits: run it in a terminal on this \
             computer.",
        ),
        ("pair-offer", None, _) => cx.update(offer),
        ("pair-wait", None, _) => wait_for_phone(cx).await,
        ("pair-answer", Some(id), Some(answer @ ("allow" | "deny"))) => {
            answer_phone(id, answer == "allow", cx).await
        }
        _ => fail(format!(
            "Usage:\n{}",
            super::cli::usage(super::cli::HELP, "hal remote").unwrap_or_default()
        )),
    }
}

/// How long `hal remote lan on` and `hal remote serve` wait for the path
/// to come up (or fail) before saying where it got to.
const SETTLE: Duration = Duration::from_secs(30);

/// `hal remote lan on|off`: Settings' "local network" switch.
async fn lan(on: bool, cx: &mut AsyncApp) -> Reply {
    if !on {
        cx.update(|cx| remote::act(Action::EnableLan(false), cx));
        return ok("local network: off");
    }
    if !cx.update(|cx| remote::info(cx).enabled) {
        return fail(REMOTE_OFF);
    }
    cx.update(|cx| remote::act(Action::EnableLan(true), cx));
    settle(cx, |info, _| lan_settled(&info.lan)).await
}

/// `hal remote serve`: Settings' "Set up tailscale serve" button.
async fn serve(cx: &mut AsyncApp) -> Reply {
    let info = cx.update(|cx| remote::info(cx));
    if !info.enabled {
        return fail(REMOTE_OFF);
    }
    if !remote::uses_tailscale() {
        return fail(format!("tailscale: not used{}", note(info.tailscale.note.as_deref())));
    }
    let since = Instant::now();
    cx.update(|cx| remote::act(Action::SetupServe, cx));
    settle(cx, |info, cx| serve_settled(&info.tailscale, remote::tailscale_settled(since, cx)))
        .await
}

const REMOTE_OFF: &str = "Remote access is off: `hal remote on` turns it on first.";

/// Wait until `done` has an answer from what `hal remote` shows, or
/// [`SETTLE`] runs out.
async fn settle(
    cx: &mut AsyncApp,
    done: impl Fn(&Info, &App) -> Option<Result<String, String>>,
) -> Reply {
    let deadline = Instant::now() + SETTLE;
    loop {
        let (info, changed, answer) = cx.update(|cx| {
            let info = remote::info(cx);
            let answer = done(&info, cx);
            (info, remote::changed(cx), answer)
        });
        match answer {
            Some(Ok(text)) => return ok(text),
            Some(Err(err)) => return fail(err),
            None => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return ok(format!(
                "{}\n(still setting up: `hal remote` shows how it ends)",
                describe(&info)
            ));
        }
        let timer = cx.background_executor().timer(left);
        future::select(changed, Box::pin(timer)).await;
    }
}

/// The local-network path's outcome: listening at an address, or why not.
fn lan_settled(lan: &remote::LanInfo) -> Option<Result<String, String>> {
    match (&lan.address, lan.ready, &lan.error) {
        (Some(address), true, _) => Some(Ok(format!("local network: ready at {address}"))),
        (_, _, Some(error)) => Some(Err(format!("local network: not ready ({error})"))),
        _ => None,
    }
}

/// Tailscale's outcome once it `settled` after the action
/// ([`remote::tailscale_settled`]): ready at an address, or why not.
fn serve_settled(ts: &remote::TailscaleInfo, settled: bool) -> Option<Result<String, String>> {
    match &ts.address {
        Some(address) if ts.ready => Some(Ok(format!("tailscale: ready at {address}"))),
        _ if !settled => None,
        _ => Some(Err(format!("tailscale: not ready{}", note(ts.note.as_deref())))),
    }
}

/// The `hal call` method that turns a provider on or off, as its Settings
/// switch does.
const PROVIDER_SET_ENABLED: &str = "provider.set-enabled";

/// Whether `hal call <plugin> <method>` may run for `caller` (the app thread
/// that ran `hal`, if any): turning a provider on or off is the user's,
/// from a terminal on this computer (windowed or headless), never a
/// thread's. The user decided this on 2026-12-08 (#575).
pub(super) fn may_call(method: &str, caller: Option<&str>) -> Result<(), String> {
    if method == PROVIDER_SET_ENABLED && caller.is_some() {
        return Err("Only the user turns providers on or off: run it in a terminal on this \
                    computer, not from a thread."
            .into());
    }
    Ok(())
}

/// Whether `hal` may change who gets in here: on a `headless` instance, not
/// for one of the app's threads (`caller`).
fn may_let_in(headless: bool, caller: Option<&str>) -> Result<(), String> {
    if !headless {
        return Err("Letting devices in is done in Settings → Remote while the app has a window. \
                    `hal remote` does it for a headless server (`halicarnassus --headless`)."
            .into());
    }
    if caller.is_some() {
        return Err(
            "Only a person at this computer's terminal can let phones in, not a thread.".into()
        );
    }
    Ok(())
}

/// What `hal remote` prints.
fn describe(info: &Info) -> String {
    let mut lines = vec![format!("remote access: {}", if info.enabled { "on" } else { "off" })];
    let ts = &info.tailscale;
    lines.push(match (&ts.address, ts.ready) {
        (Some(address), true) => format!("tailscale: ready at {address}"),
        _ if ts.busy => "tailscale: setting up".to_owned(),
        _ => format!("tailscale: not ready{}", note(ts.note.as_deref())),
    });
    let lan = &info.lan;
    lines.push(match (&lan.address, lan.on, lan.ready) {
        (_, false, _) => "local network: off".to_owned(),
        (Some(address), true, true) => format!("local network: ready at {address}"),
        _ => format!("local network: not ready{}", note(lan.error.as_deref())),
    });
    if let Some(error) = &info.error {
        lines.push(format!("error: {error}"));
    }
    let now = crate::store::now_unix();
    if info.devices.is_empty() {
        lines.push("paired devices: none (`hal remote pair` pairs one)".to_owned());
    } else {
        lines.push("paired devices:".to_owned());
        lines.extend(info.devices.iter().map(|d| {
            let seen = match d.last_seen {
                _ if d.connected => "connected now".to_owned(),
                Some(at) => format!("last seen {} ago", span(now.saturating_sub(at))),
                None => "never connected".to_owned(),
            };
            let kind = if d.computer { "computer" } else { "phone" };
            format!("  {}  {}  {kind}  {seen}", d.name, d.id)
        }));
    }
    match &info.pairing {
        PairingInfo::Offered(o) => lines.push(format!(
            "pairing: a code is on offer for {}",
            span(o.expires_at.saturating_sub(now))
        )),
        PairingInfo::Asking { name, .. } => lines.push(format!("pairing: “{name}” is asking")),
        PairingInfo::AskingHidden => lines.push("pairing: a phone is asking".to_owned()),
        PairingInfo::None | PairingInfo::Used => {}
    }
    lines.join("\n")
}

fn note(note: Option<&str>) -> String {
    note.map(|n| format!(" ({n})")).unwrap_or_default()
}

/// `secs` as "12 s", "5 min", "3 h" or "2 days".
fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        3600..86_400 => format!("{} h", secs / 3600),
        86_400..172_800 => "1 day".to_owned(),
        _ => format!("{} days", secs / 86_400),
    }
}

/// The paired device `device` names (its id, or a name only one has): its
/// id and name.
fn find_device(device: &str, info: &Info) -> Result<(String, String), String> {
    let found: Vec<_> =
        info.devices.iter().filter(|d| d.id == device || d.name == device).collect();
    match found[..] {
        [] => Err(format!("No paired device “{device}”. `hal remote` lists them.")),
        [one] => Ok((one.id.clone(), one.name.clone())),
        _ => {
            let ids: Vec<&str> = found.iter().map(|d| d.id.as_str()).collect();
            Err(format!(
                "{} devices are called “{device}”: name one by its id ({}).",
                found.len(),
                ids.join(", ")
            ))
        }
    }
}

fn forget(device: &str, cx: &mut App) -> Reply {
    let (id, name) = match find_device(device, &remote::info(cx)) {
        Ok(found) => found,
        Err(err) => return fail(err),
    };
    if let Err(err) = remote::revoke_device(&id) {
        return fail(err);
    }
    remote::act(Action::Revoke(id), cx);
    ok(format!("Forgot “{name}”: it has to pair again to connect."))
}

/// Put a new code on offer: `link\t…`, `expires\t<unix secs>`, then the QR
/// code a row per line (`qr\t…`, `#` dark), for the client to draw.
fn offer(cx: &mut App) -> Reply {
    if let Err(err) = remote::pair(cx) {
        return fail(err);
    }
    remote::act(Action::CodeChanged { offered: true }, cx);
    let PairingInfo::Offered(offer) = remote::info(cx).pairing else {
        return fail("The code went before it could be shown: try again.");
    };
    let (Some(link), Some(qr)) = (offer.link, offer.qr) else {
        return fail("The code went before it could be shown: try again.");
    };
    let head = [format!("link\t{link}"), format!("expires\t{}", offer.expires_at)];
    let rows = qr.into_iter().map(|row| format!("qr\t{row}"));
    ok(head.into_iter().chain(rows).collect::<Vec<_>>().join("\n"))
}

/// Where waiting for a phone to pair stands.
#[derive(Debug, PartialEq)]
enum Wait {
    /// What `pair-wait` answers.
    Done(String),
    /// Look again after this long, or sooner if something changes.
    For(Duration),
}

/// What waiting for a phone has seen so far.
#[derive(Default)]
struct Waiting {
    /// When the code on offer runs out (unix seconds), once seen.
    until: Option<u64>,
    /// Since when no code reads as on offer and no phone as asking.
    gone_since: Option<Instant>,
}

/// One look at the pairing while waiting for a phone to use its code
/// (`now_unix`, `now`: the time, both ways).
fn wait_step(
    pairing: PairingInfo,
    enabled: bool,
    seen: &mut Waiting,
    now_unix: u64,
    now: Instant,
) -> Wait {
    let mut grace = None;
    match pairing {
        PairingInfo::Asking { id, name, code, computer } => {
            let kind = if computer { "computer" } else { "phone" };
            return Wait::Done(format!("asking\t{id}\t{name}\t{code}\t{kind}"));
        }
        _ if !enabled => return Wait::Done("ended".into()),
        PairingInfo::Offered(offer) => {
            seen.until = Some(offer.expires_at);
            seen.gone_since = None;
        }
        // A phone's opening takes the code a moment before its request to
        // pair comes in; it may also have gone, or been turned away.
        PairingInfo::Used | PairingInfo::None | PairingInfo::AskingHidden => {
            if seen.until.is_none() {
                return Wait::Done("ended".into());
            }
            let since = *seen.gone_since.get_or_insert(now);
            let left = REQUEST_AFTER_USE.saturating_sub(now.saturating_duration_since(since));
            if left.is_zero() {
                return Wait::Done("ended".into());
            }
            // Taken, its expiry no longer counts: a phone that scanned it
            // in its last seconds still gets its answer.
            if matches!(pairing, PairingInfo::Used) {
                return Wait::For(left);
            }
            grace = Some(left);
        }
    }
    // The server's own deadline: at most the code's lifetime away.
    let until = seen.until.unwrap_or(now_unix);
    let mut wait = Duration::from_secs(until.saturating_sub(now_unix));
    if let Some(grace) = grace {
        wait = wait.min(grace);
    }
    if wait.is_zero() { Wait::Done("expired".into()) } else { Wait::For(wait) }
}

/// Wait for a phone to use the code on offer:
/// `asking\t<id>\t<name>\t<digits>\t<computer|phone>`
/// once one asks, else `expired`, or `ended` (none on offer, used up, or
/// remote access went off).
async fn wait_for_phone(cx: &mut AsyncApp) -> Reply {
    let mut seen = Waiting::default();
    loop {
        let (info, changed) = cx.update(|cx| (remote::info(cx), remote::changed(cx)));
        let step = wait_step(
            info.pairing,
            info.enabled,
            &mut seen,
            crate::store::now_unix(),
            Instant::now(),
        );
        let wait = match step {
            Wait::Done(answer) => return ok(answer),
            Wait::For(wait) => wait,
        };
        // Woken by any change Settings would show; the timer covers the
        // code running out (or the phone not asking), which may change
        // nothing else.
        let timer = cx.background_executor().timer(wait);
        future::select(changed, Box::pin(timer)).await;
    }
}

/// Answer the phone asking (`id`, from `pair-wait`). Allowed, wait for it to
/// finish pairing, and say whether it did.
async fn answer_phone(id: &str, allow: bool, cx: &mut AsyncApp) -> Reply {
    let (before, error_before) = cx.update(|cx| {
        let info = remote::info(cx);
        (info.devices.into_iter().map(|d| d.id).collect::<Vec<_>>(), info.error)
    });
    let answered = cx.update(|cx| {
        remote::can_answer_pairing(cx, id)?;
        remote::act(Action::AnswerPairing { request: id.to_owned(), allow }, cx);
        Ok::<_, String>(())
    });
    if let Err(err) = answered {
        return fail(err);
    }
    if !allow {
        return ok("Denied: that phone isn't paired.");
    }
    let deadline = std::time::Instant::now() + PAIRING_FINISH;
    loop {
        let (info, changed) = cx.update(|cx| (remote::info(cx), remote::changed(cx)));
        if let Some(new) = info.devices.iter().find(|d| !before.contains(&d.id)) {
            return ok(format!("Paired “{}”.", new.name));
        }
        // A new error, not one from before (a save that failed earlier).
        if let Some(error) = info.error.filter(|e| error_before.as_ref() != Some(e)) {
            return fail(error);
        }
        if matches!(info.pairing, PairingInfo::Used) {
            return fail("The phone left before it finished pairing: pair it again.");
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return fail("The phone didn't finish pairing: `hal remote` says whether it did.");
        }
        let timer = cx.background_executor().timer(left);
        future::select(changed, Box::pin(timer)).await;
    }
}

/// `hal project …`, with relative folders taken from `cwd`.
pub async fn project(args: &[String], cwd: &Path, cx: &mut AsyncApp) -> Reply {
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1), arg(2)) {
        (None | Some("list"), None, _) => ok(cx.update(list_projects)),
        (Some("add"), Some(folder), None) => match open_project(cwd.join(folder), cx).await {
            Ok(Opened::New(said) | Opened::Already(said)) => ok(said),
            Err(err) => fail(err),
        },
        (Some("remove"), Some(which), None) => {
            let given = cwd.join(which);
            cx.update(|cx| remove_project(which, &given, cx)).map_or_else(fail, ok)
        }
        _ => fail(format!(
            "Usage:\n{}",
            super::cli::usage(super::cli::HELP, "hal project").unwrap_or_default()
        )),
    }
}

pub(super) fn list_projects(cx: &mut App) -> String {
    let state = app_state::get(cx).read(cx);
    if state.projects.is_empty() {
        return "No projects yet: `hal project add <folder>` opens one.".into();
    }
    state
        .projects
        .iter()
        .map(|p| {
            let n = p.threads.len();
            format!("{}  {}  {n} thread{}", p.name, p.path.display(), if n == 1 { "" } else { "s" })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What [`open_project`] did, in words.
pub(crate) enum Opened {
    New(String),
    /// It was a project already.
    Already(String),
}

/// Open folder `path` as a project, as `hal project add` and a paired
/// computer's Open folder (`Request::AddProject`) do. Resolved off the
/// main thread; `AppState::add_project` itself looks for a worktree's
/// main checkout, as opening a folder does.
pub(crate) async fn open_project(path: PathBuf, cx: &mut AsyncApp) -> Result<Opened, String> {
    let path = cx
        .background_spawn(async move {
            let path =
                dunce::canonicalize(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            if path.is_dir() {
                Ok(path)
            } else {
                Err(format!("{} isn't a folder.", path.display()))
            }
        })
        .await?;
    let shown = path.display().to_string();
    let added = cx.update(|cx| start_adding(&path, cx))?;
    let Some(added) = added else {
        return Ok(Opened::Already(format!("{shown} is a project already.")));
    };
    // Cancelled only if the app quits first. Nothing else to wait for then.
    added.await.map_err(|futures::channel::oneshot::Canceled| {
        format!("Couldn't open {shown}: the app is closing.")
    })?;
    let own = cx.update(|cx| app_state::get(cx).read(cx).projects.iter().any(|p| p.path == path));
    Ok(Opened::New(if own {
        format!("Opened {shown} as a project.")
    } else {
        format!("Opened {shown}, in its repository's project (`hal project` lists it).")
    }))
}

/// Start opening `path` as a project: `None` if it is one already, else
/// what hears once its thread is there.
fn start_adding(
    path: &Path,
    cx: &mut App,
) -> Result<Option<futures::channel::oneshot::Receiver<()>>, String> {
    if crate::scratch::is_inside(path) {
        return Err(format!(
            "{} is a folder the app made for a conversation with no project: it can't be a \
             project.",
            path.display()
        ));
    }
    let state = app_state::get(cx);
    if state.read(cx).projects.iter().any(|p| p.path == path) {
        return Ok(None);
    }
    Ok(Some(state.update(cx, |s, cx| s.add_project(path.to_path_buf(), Vec::new(), cx))))
}

/// Close the project named `which` (its folder name) or at `given` (its
/// folder, resolved against the caller's).
pub(crate) fn remove_project(which: &str, given: &Path, cx: &mut App) -> Result<String, String> {
    let state = app_state::get(cx);
    let found: Vec<PathBuf> = state
        .read(cx)
        .projects
        .iter()
        .filter(|p| p.path == given || p.name.as_ref() == which)
        .map(|p| p.path.clone())
        .collect();
    let path = match &found[..] {
        [] => return Err(format!("No project “{which}”. `hal project` lists them.")),
        [one] => one.clone(),
        _ => {
            let paths: Vec<String> = found.iter().map(|p| p.display().to_string()).collect();
            return Err(format!(
                "{} projects are called “{which}”: name one by its folder ({}).",
                found.len(),
                paths.join(", ")
            ));
        }
    };
    state.update(cx, |s, cx| s.remove_project(&path, cx))?;
    Ok(format!("Closed {}; its threads are archived.", path.display()))
}

/// `hal computers …`: the computers this one is a client of. Listing is
/// for anyone. Pairing and the rest are Settings → Remote's (pairing
/// trusts another computer), except on a test instance started with
/// `HAL_DEV_COMPUTERS=1`, where they let tests pair without the UI:
///
/// - `add <file>`: pair with the link in `<file>` (read here, so the link
///   is never in the command, its output or the log);
/// - `confirm <id> <digits> yes|no`, `cancel|forget|retry <id>`,
///   `rename <id> <name…>`.
pub async fn computers(args: &[String], cx: &mut AsyncApp) -> Reply {
    use crate::computers::Action;
    let dev = std::env::var_os("HAL_DEV_COMPUTERS").is_some();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let action = match (arg(0), arg(1)) {
        (None | Some("list"), None) => {
            return ok(cx.update(|cx| describe_computers(&crate::computers::list(cx), dev)));
        }
        _ if !dev => {
            return fail("Pair, rename and forget computers in Settings → Remote.");
        }
        (Some("add"), Some(file)) => {
            let file = PathBuf::from(file);
            let read = cx.background_spawn(async move { std::fs::read_to_string(file) }).await;
            match read {
                Ok(link) => Action::Add(link.trim().to_owned()),
                Err(err) => return fail(format!("Couldn't read the link's file: {err}")),
            }
        }
        (Some("confirm"), Some(id)) => match (arg(2), arg(3)) {
            (Some(digits), Some(answer @ ("yes" | "no"))) => Action::Confirm {
                server: id.to_owned(),
                digits: digits.to_owned(),
                matches: answer == "yes",
            },
            _ => return fail("Usage: hal computers confirm <id> <digits> yes|no"),
        },
        (Some("cancel"), Some(id)) => Action::Cancel(id.to_owned()),
        (Some("forget"), Some(id)) => Action::Forget(id.to_owned()),
        (Some("retry"), Some(id)) => Action::Retry(id.to_owned()),
        (Some("rename"), Some(id)) if args.len() > 2 => {
            Action::Rename { server: id.to_owned(), name: args[2..].join(" "), initials: None }
        }
        _ => {
            return fail(
                "Usage: hal computers [add <file> | confirm <id> <digits> yes|no | cancel|forget|retry <id> | rename <id> <name>]",
            );
        }
    };
    match cx.update(|cx| crate::computers::act(action, cx)) {
        Ok(id) => ok(id),
        Err(err) => fail(err),
    }
}

/// What `hal computers` prints: a line per computer. `digits`: show a
/// pairing's digits (a test instance only).
fn describe_computers(list: &[crate::computers::Listed], digits: bool) -> String {
    use crate::computers::State;
    if list.is_empty() {
        return "No computers: pair one in Settings → Remote.".to_owned();
    }
    let lines = list.iter().map(|c| {
        let state = match &c.state {
            State::Loading | State::Connecting => "connecting".to_owned(),
            State::Comparing { digits: d, confirmed: false } if digits && !d.is_empty() => {
                format!("pairing: compare {d}")
            }
            State::Comparing { confirmed: false, .. } => "pairing: compare the digits".to_owned(),
            State::Comparing { confirmed: true, .. } => {
                "pairing: waiting for the other computer".to_owned()
            }
            State::Connected => "connected".to_owned(),
            State::Offline { note, retrying, unknown } => format!(
                "offline{}{}{}",
                if *retrying { ", retrying" } else { "" },
                if *unknown { ", not recognised" } else { "" },
                note_text(Some(note)),
            ),
            State::Unpaired { note } => format!("unpaired{}", note_text(Some(note))),
        };
        let kind = if c.pairing { " (pairing)" } else { "" };
        let problem = c.problem.as_deref().map(|p| format!("  ({p})")).unwrap_or_default();
        format!(
            "{}  {}{kind}  {state}  {} projects, {} threads{problem}",
            c.id, c.name, c.projects, c.threads
        )
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn note_text(note: Option<&str>) -> String {
    note.filter(|n| !n.is_empty()).map(|n| format!(": {n}")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_picks_a_unit() {
        assert_eq!(span(5), "5 s");
        assert_eq!(span(125), "2 min");
        assert_eq!(span(7200), "2 h");
        assert_eq!(span(86_400), "1 day");
        assert_eq!(span(3 * 86_400), "3 days");
    }

    #[test]
    fn a_provider_goes_on_or_off_from_a_terminal_only() {
        // A terminal, windowed or headless: `may_call` doesn't look at which.
        assert!(may_call(PROVIDER_SET_ENABLED, None).is_ok());
        let refused = may_call(PROVIDER_SET_ENABLED, Some("t1")).unwrap_err();
        assert!(refused.contains("terminal"), "{refused}");
        // Other methods stay open to threads.
        assert!(may_call("refresh", Some("t1")).is_ok());
        assert!(may_call("provider.detect", Some("t1")).is_ok());
    }

    #[test]
    fn letting_in_takes_a_headless_instance_and_no_thread() {
        assert!(may_let_in(true, None).is_ok());
        assert!(may_let_in(true, Some("t1")).is_err());
        assert!(may_let_in(false, None).is_err());
    }

    fn lan(ready: bool, address: Option<&str>, error: Option<&str>) -> remote::LanInfo {
        remote::LanInfo {
            on: true,
            ready,
            address: address.map(str::to_owned),
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn lan_on_waits_for_an_address_or_an_error() {
        assert_eq!(lan_settled(&lan(false, None, None)), None);
        // Listening, but its address is still being looked for.
        assert_eq!(lan_settled(&lan(true, None, None)), None);
        assert_eq!(
            lan_settled(&lan(true, Some("192.168.1.5:47612"), None)),
            Some(Ok("local network: ready at 192.168.1.5:47612".into()))
        );
        // Without Bonjour the address still works.
        assert!(matches!(
            lan_settled(&lan(true, Some("192.168.1.5:47612"), Some("no Bonjour"))),
            Some(Ok(_))
        ));
        assert_eq!(
            lan_settled(&lan(false, None, Some("port 47612 is taken"))),
            Some(Err("local network: not ready (port 47612 is taken)".into()))
        );
    }

    fn tailscale(ready: bool, busy: bool, note: Option<&str>) -> remote::TailscaleInfo {
        remote::TailscaleInfo {
            ready,
            address: ready.then(|| "mac.example.ts.net:8443".to_owned()),
            busy,
            note: note.map(str::to_owned),
        }
    }

    #[test]
    fn serve_waits_for_the_look_it_asked_for() {
        let missing = Some("Tailscale isn't installed");
        // The note from before the action isn't the answer yet, nor is
        // "not busy" once `serve` is set up but not yet checked.
        assert_eq!(serve_settled(&tailscale(false, false, missing), false), None);
        assert_eq!(
            serve_settled(&tailscale(false, false, missing), true),
            Some(Err("tailscale: not ready (Tailscale isn't installed)".into()))
        );
        assert_eq!(
            serve_settled(&tailscale(true, false, None), false),
            Some(Ok("tailscale: ready at mac.example.ts.net:8443".into()))
        );
    }

    fn offered(expires_at: u64) -> PairingInfo {
        PairingInfo::Offered(remote::Offer { link: None, qr: None, expires_at })
    }

    const T: u64 = 1_000_000;

    #[test]
    fn waits_until_the_servers_deadline() {
        let (mut seen, now) = (Waiting::default(), Instant::now());
        assert_eq!(
            wait_step(offered(T + 600), true, &mut seen, T, now),
            Wait::For(Duration::from_secs(600))
        );
        assert_eq!(
            wait_step(offered(T + 600), true, &mut seen, T + 600, now),
            Wait::Done("expired".into())
        );
    }

    #[test]
    fn a_phone_asking_ends_the_wait() {
        let mut seen = Waiting::default();
        let asking = PairingInfo::Asking {
            id: "a".into(),
            name: "Pixel".into(),
            code: "123 456".into(),
            computer: false,
        };
        assert_eq!(
            wait_step(asking, true, &mut seen, T, Instant::now()),
            Wait::Done("asking\ta\tPixel\t123 456\tphone".into())
        );
    }

    #[test]
    fn a_used_code_waits_a_while_for_the_request() {
        let (mut seen, now) = (Waiting::default(), Instant::now());
        wait_step(offered(T + 600), true, &mut seen, T, now);
        // Taken: the request is on its way.
        assert_eq!(
            wait_step(PairingInfo::Used, true, &mut seen, T, now),
            Wait::For(REQUEST_AFTER_USE)
        );
        let later = now + Duration::from_secs(10);
        assert_eq!(
            wait_step(PairingInfo::None, true, &mut seen, T + 10, later),
            Wait::For(REQUEST_AFTER_USE - Duration::from_secs(10))
        );
        // It never came.
        let too_late = now + REQUEST_AFTER_USE;
        assert_eq!(
            wait_step(PairingInfo::Used, true, &mut seen, T + 30, too_late),
            Wait::Done("ended".into())
        );
    }

    #[test]
    fn a_code_used_as_it_runs_out_still_waits_for_the_request() {
        let (mut seen, now) = (Waiting::default(), Instant::now());
        wait_step(offered(T + 2), true, &mut seen, T, now);
        let later = now + Duration::from_secs(3);
        assert_eq!(
            wait_step(PairingInfo::Used, true, &mut seen, T + 3, later),
            Wait::For(REQUEST_AFTER_USE)
        );
        // Not taken, it has run out.
        assert_eq!(
            wait_step(
                PairingInfo::None,
                true,
                &mut Waiting { until: Some(T + 2), gone_since: None },
                T + 3,
                later
            ),
            Wait::Done("expired".into())
        );
    }

    #[test]
    fn nothing_on_offer_or_remote_access_off_ends_it() {
        let now = Instant::now();
        assert_eq!(
            wait_step(PairingInfo::None, true, &mut Waiting::default(), T, now),
            Wait::Done("ended".into())
        );
        assert_eq!(
            wait_step(offered(T + 600), false, &mut Waiting::default(), T, now),
            Wait::Done("ended".into())
        );
    }

    #[test]
    fn help_covers_every_command() {
        for command in [
            "hal remote",
            "hal remote pair",
            "hal remote lan",
            "hal remote serve",
            "hal grant",
            "hal project add",
            "hal project remove",
        ] {
            assert!(
                super::super::cli::usage(super::super::cli::HELP, command).is_some(),
                "{command}"
            );
        }
    }
}
