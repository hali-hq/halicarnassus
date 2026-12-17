//! A desktop owns the panes for the turn it started. Keep that destination
//! across awaits, including polls of a pending plugin call.
use super::{App, AsyncApp, Effect, How, OpenArgs, registry, t};
use crate::computers::{ids, panels};
use crate::thread::{ItemKind, Sender};

pub(in crate::plugins) struct Destination {
    thread: String,
    device: String,
}

impl Destination {
    // An explicit target on a forwarded thread creation belongs to the
    // caller's desktop. There is no parent thread on this server.
    pub(in crate::plugins) fn forwarded(device: &str) -> Self {
        Self { thread: String::new(), device: device.to_owned() }
    }

    pub(in crate::plugins) async fn request(
        &self,
        args: Vec<String>,
        check: bool,
        cx: &mut AsyncApp,
    ) -> Result<String, String> {
        crate::remote::pane_request(&self.device, &self.thread, args, check, cx).await
    }
}

pub(in crate::plugins) fn destination(thread: Option<&str>, cx: &App) -> Option<Destination> {
    let id = thread?;
    let device = crate::app_state::get(cx).read(cx).thread(id, cx)?.read(cx).pane_device()?;
    Some(Destination { thread: id.to_owned(), device })
}

impl crate::thread::Thread {
    fn pane_device(&self) -> Option<String> {
        if !self.history_ready() {
            return None;
        }
        turn_device(self.history().ok()?, &self.turns).map(str::to_owned)
    }
}

fn turn_device<'a>(
    items: &'a [crate::thread::Item],
    turns: &[crate::tokens::TurnRecord],
) -> Option<&'a str> {
    for start in turns.iter().rev().filter_map(|turn| turn.user_item) {
        let item = items.iter().rfind(|item| item.id == start)?;
        if let ItemKind::User { sender, .. } = &item.kind {
            match sender {
                Some(Sender::Mobile { computer: true, device, .. }) => return Some(device),
                None | Some(Sender::Mobile { computer: false, .. }) => return None,
                Some(Sender::Thread { id, .. }) => {
                    if let Some((d, _)) = super::super::cli_thread::reply_address(id) {
                        return Some(d);
                    }
                }
                _ => continue,
            }
        }
    }
    None
}

fn loopback(reference: &str) -> bool {
    let Ok(url) = url::Url::parse(reference) else { return false };
    matches!(url.scheme(), "http" | "https")
        && match url.host() {
            Some(url::Host::Domain(d)) => {
                d.trim_end_matches('.') == "localhost"
                    || d.trim_end_matches('.').ends_with(".localhost")
            }
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

pub(in crate::plugins) async fn show(
    opts: &OpenArgs,
    thread: Option<&str>,
    route: Option<&Destination>,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    if let Some(route) = route {
        if !loopback(&opts.reference) {
            let mut args = opts.layout_args();
            let reference = &mut args[0];
            if let Some(link) = cx.update(|cx| registry::claimed_link(reference, cx)) {
                *reference = link;
            }
            if reference.starts_with("remote:") || reference.starts_with("thread:remote:") {
                return Err("Use a reference from this computer.".into());
            }
            if reference == "terminal:new" {
                return Err(super::AGENT_REMOTE_TERMINAL.into());
            }
            return route.request(args, false, cx).await;
        }
        if opts.targeted() {
            return Err("A localhost page can't target a pane on another computer.".into());
        }
    }
    if crate::headless() && (thread.is_some() || route.is_some()) {
        return Err("This computer has no window.".into());
    }
    let result = cx.update(|cx| super::open(opts, thread, cx))?;
    if route.is_some() {
        return Ok(format!("On the server (localhost): {result}"));
    }
    Ok(result)
}

/// Only the requesting computer's own layout can interpret a pane number.
pub(crate) fn desktop_pane(
    server: &str,
    thread: &str,
    project: Option<String>,
    args: &[String],
    check: bool,
    cx: &mut App,
) -> Result<String, String> {
    if crate::headless() {
        return Err("This computer has no window.".into());
    }
    if args.is_empty() {
        return registry::call_layout("agent-workspaces", &[server.to_owned()], cx);
    }
    let mut opts = OpenArgs::parse(args)?;
    if check {
        return super::check_target(&opts, cx).map(|()| String::new());
    }
    let context =
        panels::RemoteProps { project, thread: Some(thread.to_owned()), props: String::new() };
    opts.reference = panels::qualify_reference(server, &context, &opts.reference)
        .ok_or("Invalid pane reference.")?;
    if opts.targeted() || thread.is_empty() {
        panels::reopened(&opts.reference, cx);
        let landed = registry::place(&opts.layout_args(), cx)?;
        return Ok(format!("Opened in {landed}."));
    }
    let near = ids::qualify(server, thread);
    let landed =
        registry::open_near(&opts.reference, opts.how.map(How::flag), &near, opts.focus, cx)?;
    Ok(format!("Opened in {landed}."))
}

// Take the call's pane effects before the registry defers them. The async
// caller can then await the desktop's reply outside the GPUI update.
#[derive(Default)]
pub(super) struct Opens(pub Vec<Result<OpenArgs, String>>);
thread_local! {
    static CALL: std::cell::RefCell<Option<Opens>> = const { std::cell::RefCell::new(None) };
}
impl Opens {
    pub(super) fn during<T>(&mut self, collect: bool, f: impl FnOnce() -> T) -> T {
        if !collect {
            return f();
        }
        let outer = CALL.replace(Some(Self::default()));
        let result = f();
        if let Some(opens) = CALL.replace(outer) {
            self.0.extend(opens.0);
        }
        result
    }
}

pub(in crate::plugins) fn collect(effects: &mut Vec<Effect>) {
    CALL.with_borrow_mut(|call| {
        let Some(opens) = call else { return };
        effects.retain(|effect| {
            let (reference, how) = match effect {
                Effect::Open(r, t::Placement::Beside) => (r, Some(How::Beside)),
                Effect::Open(r, t::Placement::Replace) => (r, Some(How::Replace)),
                Effect::OpenInTab(r) => (r, Some(How::Tab)),
                Effect::Open(r, _) | Effect::OpenChoosing(r) | Effect::OpenNavigate(r) => (r, None),
                e if super::super::held::is_window(e) => {
                    opens.0.push(Err(
                        "This opens a separate window and can't appear in a remote pane.".into(),
                    ));
                    return false;
                }
                _ => return true,
            };
            opens.0.push(Ok(OpenArgs { reference: reference.clone(), how, ..OpenArgs::default() }));
            false
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{thread::Item, tokens::TurnRecord};

    #[test]
    fn turns_follow_the_first_message_even_after_a_steer_or_worker_report() {
        let user = |id, sender| Item {
            id,
            kind: ItemKind::User {
                text: String::new(),
                attachments: vec![],
                sender,
                meta: Default::default(),
            },
            at: None,
            fork_from: None,
            message: None,
            git: None,
            turn_id: None,
        };
        let mobile = |device: &str, computer| {
            Some(Sender::Mobile { computer, device: device.into(), name: String::new() })
        };
        let record = |id| TurnRecord { user_item: id, ..Default::default() };
        let mut items = vec![user(1, mobile("a", true)), user(2, mobile("b", true))];
        let mut turns = vec![record(Some(1))];
        assert_eq!(turn_device(&items, &turns), Some("a"));
        items.push(user(3, Some(Sender::Thread { id: "worker".into(), title: None })));
        turns.extend([record(Some(3)), record(Some(3)), record(None)]);
        assert_eq!(turn_device(&items, &turns), Some("a"));
        turns.push(record(Some(4)));
        items.push(user(4, mobile("phone", false)));
        assert_eq!(turn_device(&items, &turns), None);
        items[3] = user(4, None);
        assert_eq!(turn_device(&items, &turns), None);
        let device = "a".repeat(32);
        items[3] = user(
            4,
            Some(Sender::Thread {
                id: format!("reply:{device}:{}", uuid::Uuid::nil()),
                title: None,
            }),
        );
        assert_eq!(turn_device(&items, &turns), Some(device.as_str()));
    }

    #[test]
    fn desktop_rejects_non_pane_references_and_checks_the_layout_before_creation() {
        let app = registry::tests::bare_app();
        app.update(|cx| {
            let args = ["mention:x".into()];
            assert_eq!(
                desktop_pane("server", "t", None, &args, false, cx).unwrap_err(),
                "Invalid pane reference."
            );
            let args = ["thread:".into(), "--pane".into(), "pane-999".into()];
            let error = desktop_pane("server", "t", None, &args, true, cx).unwrap_err();
            assert_eq!(
                error,
                super::super::check_target(&OpenArgs::parse(&args).unwrap(), cx).unwrap_err()
            );
        });
    }

    #[test]
    fn only_loopback_web_pages_stay_on_the_server() {
        for url in
            ["http://localhost:3000", "https://[::1]/", "http://127.0.0.2", "http://demo.localhost"]
        {
            assert!(loopback(url));
        }
        for url in ["https://localhost.example.org", "file:/localhost", "panel:p/main"] {
            assert!(!loopback(url));
        }
    }

    #[test]
    fn plugin_open_effects_belong_only_to_their_call_and_its_polls() {
        let mut opens = Opens::default();
        let mut effects =
            vec![Effect::OpenInTab("file:/a".into()), Effect::Close("file:/b".into())];
        opens.during(false, || collect(&mut effects));
        assert_eq!(effects.len(), 2);
        opens.during(true, || collect(&mut effects));
        assert!(matches!(effects.as_slice(), [Effect::Close(_)]));
        let mut poll = vec![
            Effect::Open("file:/c".into(), t::Placement::Replace),
            Effect::OpenModal("p".into(), "{}".into()),
        ];
        opens.during(true, || collect(&mut poll));
        assert!(poll.is_empty());
        assert_eq!(opens.0[0].as_ref().unwrap().how, Some(How::Tab));
        assert_eq!(opens.0[1].as_ref().unwrap().how, Some(How::Replace));
        assert!(opens.0[2].is_err());
    }
}
