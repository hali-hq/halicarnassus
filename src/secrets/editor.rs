//! The desktop's password box for a secret request: a card over the window
//! (drawn by the root, as approval cards are) with a masked input, opened by
//! the conversation plugin's card (`open("secret:<id>")`). A paired
//! computer's card, in its thread viewed here, opens it too ([`open_on`]):
//! the answer goes to that computer, which stores it. It keeps nothing: the
//! text goes when the card closes.

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight, Global,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Styled as _, Window, div, prelude::*,
    px,
};

use crate::ui::{
    fonts,
    icons::Icon,
    text_input::{TextInput, TextInputEvent},
    theme,
};

/// The card open now, if any.
#[derive(Default)]
pub struct Open(pub Option<Entity<Editor>>);

impl Global for Open {}

/// What the card asks for.
struct Card {
    id: String,
    thread: String,
    name: String,
    why: String,
    /// The paired computer whose thread asked, if not this one.
    server: Option<String>,
}

impl Card {
    /// Its key on [`super::CHANNEL`].
    fn key(&self) -> String {
        match &self.server {
            Some(server) => crate::computers::ids::qualify(server, &self.id),
            None => self.id.clone(),
        }
    }
}

pub struct Editor {
    request: Card,
    input: Entity<TextInput>,
    /// Why the last answer didn't go through (fixed text).
    error: Option<String>,
    /// An answer is on its way.
    busy: bool,
    /// The input took the keyboard when the card first drew.
    focused: bool,
    focus: FocusHandle,
}

/// Open the card for request `id`. Nothing happens if it's gone (answered
/// elsewhere meanwhile).
pub fn open(id: &str, cx: &mut App) {
    // A paired computer's ([`super::mirror_cards`]).
    if let Some(remote) = crate::computers::ids::remote(id) {
        return open_on(remote.server, remote.id, cx);
    }
    let Some(r) = super::request(id, cx) else { return };
    show(Card { id: r.id, thread: r.thread, name: r.name, why: r.why, server: None }, cx);
}

/// Open the card for request `id` of paired computer `server`, as its
/// threads were last heard of. Nothing happens if it's gone.
pub(crate) fn open_on(server: &str, id: &str, cx: &mut App) {
    let Some((thread, r)) = crate::computers::actions::secret_request(server, id, cx) else {
        return;
    };
    let server = Some(server.to_owned());
    show(Card { id: r.id, thread, name: r.name, why: r.why, server }, cx);
}

fn show(request: Card, cx: &mut App) {
    let editor = cx.new(|cx| {
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Paste the secret", cx);
            input.set_masked();
            input.configure("Paste the secret", &[], 4, cx);
            input
        });
        cx.subscribe(&input, |editor: &mut Editor, _, event, cx| {
            if matches!(event, TextInputEvent::Submit) {
                editor.answer(true, cx);
            }
        })
        .detach();
        Editor {
            request,
            input,
            error: None,
            busy: false,
            focused: false,
            focus: cx.focus_handle(),
        }
    });
    cx.set_global(Open(Some(editor)));
}

/// Close the card (Esc, or its request was answered), dropping its text.
pub fn close(cx: &mut App) {
    cx.set_global(Open(None));
}

/// The request with channel key `key` (its id here, `remote:<server>:<id>`
/// for a paired computer's) was answered or went: close its card if it's open.
pub fn closed(key: &str, cx: &mut App) {
    let open = cx.try_global::<Open>().and_then(|o| o.0.as_ref());
    if open.is_some_and(|e| e.read(cx).request.key() == key) {
        close(cx);
    }
}

/// The card, for the root to draw over everything.
pub fn shown(cx: &App) -> Option<Entity<Editor>> {
    cx.try_global::<Open>()?.0.clone()
}

impl Editor {
    /// Submit (`give`) what's typed, or decline.
    fn answer(&mut self, give: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let value = give.then(|| self.input.read(cx).text().to_owned());
        if value.as_deref() == Some("") {
            self.error = Some("Paste the secret first, or decline.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let (thread, id) = (self.request.thread.clone(), self.request.id.clone());
        let done = |this: &mut Self, result: Result<(), String>, cx: &mut Context<Self>| {
            this.busy = false;
            match result {
                // Here, settling the request closed it already.
                Ok(()) => cx.defer(close),
                Err(why) => this.error = Some(why),
            }
            cx.notify();
        };
        if let Some(server) = &self.request.server {
            let this = cx.entity().downgrade();
            crate::computers::actions::answer_secret(
                server,
                thread,
                id,
                value,
                cx,
                move |r, cx| {
                    let _ = this.update(cx, |this, cx| done(this, r, cx));
                },
            );
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = super::answer(&thread, &id, value, cx).await;
            this.update(cx, |this, cx| done(this, result, cx))
        })
        .detach();
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused {
            self.focused = true;
            window.focus(&self.input.focus_handle(cx), cx);
        }
        let busy = self.busy;
        let button = |id: &'static str| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_lg()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(busy, |d| d.opacity(0.5))
        };
        let focused = self.input.focus_handle(cx).is_focused(window);
        let header = div()
            .flex_none()
            .px_5()
            .pt_5()
            .pb_3()
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .size(px(32.))
                    .rounded_lg()
                    .bg(theme::accent_soft())
                    .border_1()
                    .border_color(theme::accent().opacity(0.25))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Shield.svg().size(px(16.)).text_color(theme::accent())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::accent())
                            .child("Secret requested"),
                    )
                    .child(
                        div()
                            .font_family(fonts::mono())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(self.request.name.clone()),
                    ),
            );
        let error = self.error.clone().map(|e| {
            div()
                .flex_none()
                .flex()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(theme::danger_soft())
                .border_1()
                .border_color(theme::danger().opacity(0.35))
                .child(Icon::Alert.svg().size(px(14.)).mt(px(1.)).text_color(theme::danger()))
                .child(div().text_xs().text_color(theme::danger()).child(e))
        });
        let place =
            if self.request.server.is_some() { "the computer running it" } else { "this computer" };
        let body = div()
            .px_5()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .min_h_0()
            .child(
                div()
                    .id("secret-why")
                    .flex_shrink(1.)
                    .min_h_0()
                    .overflow_y_scroll()
                    .text_sm()
                    .text_color(theme::text_muted())
                    .child(self.request.why.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::app_bg())
                    .border_1()
                    .border_color(if focused { theme::accent() } else { theme::border_strong() })
                    .child(self.input.clone()),
            )
            .children(error)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child(
                        Icon::Info.svg().size(px(12.)).mt(px(2.)).text_color(theme::text_faint()),
                    )
                    .child(div().flex_1().min_w_0().child(format!(
                        "Kept for this project on {place}. Agents read it in their shell; it \
                         never enters the conversation."
                    ))),
            );
        let footer = div()
            .flex_none()
            .px_5()
            .py_3()
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .rounded_b(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                button("secret-decline")
                    .text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::danger_soft()).text_color(theme::danger()))
                    .child("Decline")
                    .on_click(cx.listener(|editor, _, _, cx| editor.answer(false, cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button("secret-cancel")
                            .bg(theme::surface_raised())
                            .border_1()
                            .border_color(theme::border_strong())
                            .hover(|s| s.bg(theme::surface_hover()))
                            .child("Cancel")
                            .on_click(|_, _, cx| cx.defer(close)),
                    )
                    .child(
                        button("secret-submit")
                            .bg(theme::accent())
                            .text_color(theme::app_bg())
                            .hover(|s| s.bg(theme::accent_hover()))
                            .child("Submit")
                            .on_click(cx.listener(|editor, _, _, cx| editor.answer(true, cx))),
                    ),
            );
        div()
            .id("secret-card")
            .track_focus(&self.focus)
            .w_full()
            .min_h_0()
            .rounded(px(14.))
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.defer(close);
                }
            }))
            .child(header)
            .child(body)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{App, TestAppContext};
    use hal_remote_proto as proto;

    use super::{open, shown};
    use crate::computers::{
        Remotes,
        mirror::{
            Mirror, ServerState,
            tests::{A, info, summary},
        },
    };

    const KEY: &str = "remote:0123456789abcdef:7";

    /// Server `A`'s thread `t1`, asking for `TOKEN` (request `7`) or not.
    fn heard(asking: bool, cx: &mut App) {
        let mut thread = summary("t1", "/p");
        if asking {
            thread.secret_requests = vec![proto::SecretRequest {
                id: "7".into(),
                name: "TOKEN".into(),
                why: "the deploy needs it".into(),
            }];
        }
        let changes = hal_remote_client::Changes { threads: vec![thread], ..Default::default() };
        cx.default_global::<Remotes>().mirror.apply(A, changes);
        crate::secrets::mirror_cards(A, cx);
    }

    fn cards(cx: &App) -> Vec<(String, String)> {
        crate::plugins::channels::published(crate::secrets::CHANNEL, None, cx)
            .into_iter()
            .map(|v| (v.key, v.value))
            .collect()
    }

    fn app() -> TestAppContext {
        let app = TestAppContext::single();
        app.update(|cx| {
            let mut mirror = Mirror::default();
            mirror.set_servers(vec![info(A, ServerState::Connected)]);
            cx.set_global(Remotes { mirror, ..Remotes::default() });
        });
        app
    }

    #[test]
    fn a_paired_computers_requests_show_here_and_their_box_closes_when_they_go() {
        let app = app();
        app.update(|cx| {
            heard(true, cx);
            let card = serde_json::json!({
                "thread": "remote:0123456789abcdef:t1", "name": "TOKEN", "why": "the deploy needs it",
            });
            assert_eq!(cards(cx), vec![(KEY.to_owned(), card.to_string())]);
            open(KEY, cx);
            assert!(shown(cx).is_some());
            // Answered elsewhere (the phone): the card and its box go.
            heard(false, cx);
            assert!(cards(cx).is_empty());
            assert!(shown(cx).is_none());
            // A local request with the same id doesn't close it.
            heard(true, cx);
            open(KEY, cx);
            super::closed("7", cx);
            assert!(shown(cx).is_some());
            // The computer is forgotten: the same.
            cx.global_mut::<Remotes>().mirror.set_servers(Vec::new());
            crate::secrets::mirror_cards(A, cx);
            assert!(cards(cx).is_empty());
            assert!(shown(cx).is_none());
        });
    }

    #[test]
    fn an_answer_that_cant_reach_the_computer_is_said_and_the_box_stays_usable() {
        let app = app();
        let editor = app.update(|cx| {
            heard(true, cx);
            open(KEY, cx);
            let editor = shown(cx).unwrap();
            let input = editor.read(cx).input.clone();
            input.update(cx, |i, _| i.restore("s3ntinel".into(), 8));
            editor.update(cx, |e, cx| e.answer(true, cx));
            assert!(editor.read(cx).busy);
            editor
        });
        // No link to it (offline, or gone meanwhile).
        app.run_until_parked();
        app.update(|cx| {
            let editor = editor.read(cx);
            assert!(!editor.busy);
            assert_eq!(editor.error.as_deref(), Some("The connection was lost"));
            assert!(shown(cx).is_some(), "still open, to try again or decline");
        });
    }
}
