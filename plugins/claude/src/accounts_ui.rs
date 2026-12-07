//! Settings → Claude Code → Accounts (docs/design/provider-accounts.md §4,
//! #464): the list, with Rename and Make default per account and Add
//! existing folder, and the way out of a held list (#466).
//!
//! Every change goes to the host (`change-accounts`), which takes it only
//! for the user's own click or key here, in this window, and carries out
//! exactly what was asked; its outcome comes back as
//! `provider.accounts-done` ([`AccountsUi::done`]). What each request names
//! comes from the element the user clicked (an action's argument) or the
//! field they typed in, never from state that may have moved since.

use hal_sdk::{json::Value, *};

use std::collections::BTreeMap;

use super::accounts::{MAIN, Registry, Row, RowState};

/// Add existing folder: off until stage 2's two-identity isolation test
/// has passed on the credential backend (docs/design/provider-accounts.md
/// §9 "Gate"). On the Mac, Claude Code keeps its login in the Keychain, and
/// whether two folders keep two logins apart there isn't proven yet. Turned
/// on only for testing, with kv `accounts-add-existing` set to `on`.
pub(super) const ADD_EXISTING_FLAG: &str = "accounts-add-existing";

use hal_sdk::agent::account_form::{self as form, field};

/// One view's Accounts form: what's open in it. Each view of the section
/// has its own, with its own fields ([`field`]), so two never mix.
#[derive(Debug, Default)]
struct Form {
    /// The account being renamed.
    renaming: Option<String>,
    /// The Add existing folder form is open.
    adding: bool,
    /// Start over is asked about.
    resetting: bool,
    /// Main's folder is being changed (while it's the only account).
    moving_main: bool,
    /// Why the last change from this view didn't happen.
    error: Option<String>,
}

/// What the Accounts sections are doing, per view (`ViewInfo::id`).
#[derive(Debug, Default)]
pub(super) struct AccountsUi {
    forms: BTreeMap<u64, Form>,
    /// What's typed in each field, by its id ([`field`]).
    texts: BTreeMap<String, String>,
    /// A change sent to the host, waiting for its outcome: the view it
    /// came from, and its op.
    pending: Option<(u64, String)>,
}

impl AccountsUi {
    /// Handle `event`, in view `view`, if it's this section's. Whether it was.
    pub(super) fn handle(&mut self, event: &UiEvent, view: Option<u64>) -> bool {
        let Some(view) = view else { return false };
        let suffix = format!("@{view}");
        let action = match event {
            UiEvent::InputChanged(state) if state.id.ends_with(&suffix) => {
                if !is_field(&state.id, &suffix) {
                    return false;
                }
                self.texts.insert(state.id.clone(), state.text.clone());
                self.form(view).error = None;
                return true;
            }
            UiEvent::InputSubmit(state) if state.id.ends_with(&suffix) => {
                let name = state.id.trim_end_matches(&suffix);
                match name {
                    form::ADD_NAME_FIELD | form::ADD_FOLDER_FIELD => self.submit_add(view),
                    form::RESET_FIELD => self.submit_reset(view),
                    form::MAIN_FOLDER_FIELD => self.submit_main(view),
                    _ => match name
                        .strip_prefix(form::RENAME_FIELD)
                        .and_then(|r| r.strip_prefix(':'))
                    {
                        Some(id) => self.submit_rename(view, id),
                        None => return false,
                    },
                }
                return true;
            }
            UiEvent::InputKey((state, key)) if key == "escape" && state.id.ends_with(&suffix) => {
                if !is_field(&state.id, &suffix) {
                    return false;
                }
                self.close(view);
                return true;
            }
            UiEvent::Action(action) => action,
            _ => return false,
        };
        let (name, arg) = action.split_once(':').unwrap_or((action.as_str(), ""));
        match name {
            // "accounts-rename:<id> <name>": the row's name, to edit.
            "accounts-rename" => {
                let Some((id, current)) = arg.split_once(' ') else { return true };
                self.close(view);
                self.form(view).renaming = Some(id.to_owned());
                self.prefill(&field(&format!("{}:{id}", form::RENAME_FIELD), view), current);
            }
            form::RENAME_SAVE => self.submit_rename(view, arg),
            form::DEFAULT => self.send(view, &["default", arg]),
            "accounts-add" => {
                self.close(view);
                self.form(view).adding = true;
                self.prefill(&field(form::ADD_NAME_FIELD, view), "");
                self.prefill(&field(form::ADD_FOLDER_FIELD, view), "");
                host::focus_input(&field(form::ADD_NAME_FIELD, view));
            }
            form::ADD_SAVE => self.submit_add(view),
            // "accounts-restore:<revision>": the list shown, at its revision.
            form::RESTORE => self.send(view, &["restore", arg]),
            // "accounts-reset:<folder>": asks first, with Main's folder to confirm.
            "accounts-reset" => {
                self.close(view);
                self.form(view).resetting = true;
                self.prefill(&field(form::RESET_FIELD, view), arg);
            }
            form::RESET_CONFIRM => self.submit_reset(view),
            // "accounts-main-folder:<folder>": Main's folder, to change.
            "accounts-main-folder" => {
                self.close(view);
                self.form(view).moving_main = true;
                self.prefill(&field(form::MAIN_FOLDER_FIELD, view), arg);
                host::focus_input(&field(form::MAIN_FOLDER_FIELD, view));
            }
            form::MAIN_FOLDER_SAVE => self.submit_main(view),
            "accounts-cancel" => self.close(view),
            _ => return false,
        }
        true
    }

    fn form(&mut self, view: u64) -> &mut Form {
        self.forms.entry(view).or_default()
    }

    /// Put `text` in field `id`, and keep it.
    fn prefill(&mut self, id: &str, text: &str) {
        host::set_input_text(id, text);
        self.texts.insert(id.to_owned(), text.to_owned());
    }

    /// What's typed in `view`'s field `name`, trimmed.
    fn text(&self, name: &str, view: u64) -> String {
        self.texts.get(&field(name, view)).map(|t| t.trim().to_owned()).unwrap_or_default()
    }

    /// Close whatever `view`'s form has open, and forget its fields.
    fn close(&mut self, view: u64) {
        self.forms.remove(&view);
        let suffix = format!("@{view}");
        self.texts.retain(|id, _| !id.ends_with(&suffix));
    }

    fn submit_rename(&mut self, view: u64, id: &str) {
        if self.forms.get(&view).and_then(|f| f.renaming.as_deref()) != Some(id) {
            return;
        }
        let name = self.text(&format!("{}:{id}", form::RENAME_FIELD), view);
        self.send(view, &["rename", id, &name]);
    }

    fn submit_add(&mut self, view: u64) {
        if !self.forms.get(&view).is_some_and(|f| f.adding) || !add_existing_on() {
            return;
        }
        let (name, folder) =
            (self.text(form::ADD_NAME_FIELD, view), self.text(form::ADD_FOLDER_FIELD, view));
        if name.is_empty() || folder.is_empty() {
            self.form(view).error =
                Some("Give the account a name and its folder's full path.".into());
            return;
        }
        self.send(view, &["add", &name, &expand_home(&folder)]);
    }

    fn submit_reset(&mut self, view: u64) {
        if !self.forms.get(&view).is_some_and(|f| f.resetting) {
            return;
        }
        let folder = self.text(form::RESET_FIELD, view);
        if !folder.is_empty() {
            self.send(view, &["reset", &expand_home(&folder)]);
        }
    }

    fn submit_main(&mut self, view: u64) {
        if !self.forms.get(&view).is_some_and(|f| f.moving_main) {
            return;
        }
        let folder = self.text(form::MAIN_FOLDER_FIELD, view);
        if !folder.is_empty() {
            self.send(view, &["main-folder", &expand_home(&folder)]);
        }
    }

    /// Ask the host for `op`, as `view` shows it; it answers in [`Self::done`].
    fn send(&mut self, view: u64, op: &[&str]) {
        if self.pending.is_some() {
            return;
        }
        let op: Vec<String> = op.iter().map(|s| (*s).to_owned()).collect();
        match host::change_accounts(&op) {
            Ok(()) => {
                self.form(view).error = None;
                self.pending = op.first().map(|o| (view, o.clone()));
            }
            Err(err) => self.form(view).error = Some(err),
        }
    }

    /// The word on the change asked for (`[op, error]`): the host's, or,
    /// for a list handed over whole, the provider's own once it's on disk.
    pub(super) fn done(&mut self, args: &[String]) {
        let (op, error) = match args {
            [op, error] => (op.as_str(), error.as_str()),
            _ => return,
        };
        let Some((view, _)) = self.pending.take_if(|(_, waiting)| waiting == op) else { return };
        if error.is_empty() {
            self.close(view);
        } else {
            self.form(view).error = Some(error.to_owned());
        }
    }

    /// A list handed over whole is on disk, or couldn't be kept: the
    /// restore, start over or Main's folder waiting on it is done.
    pub(super) fn replaced(&mut self, result: &Result<(), String>) {
        let Some(op) = self.pending.as_ref().map(|(_, op)| op.clone()) else { return };
        if matches!(op.as_str(), "restore" | "reset" | "main-folder") {
            self.done(&[op, result.clone().err().unwrap_or_default()]);
        }
    }

    /// The section in view `view`: a held list's recovery first, then the
    /// accounts.
    pub(super) fn render(&self, accounts: &Registry, highlighted: bool, view: u64) -> El {
        let home = host::home_dir();
        let main_env = host::claude_config().default_dir;
        let (saving, recovery) = shown_recovery(accounts, host::account_recovery);
        let held = recovery.is_some();
        let rows = accounts.rows();
        let manage = accounts.can_manage() && self.pending.is_none() && !saving;
        let empty = Form::default();
        let form = self.forms.get(&view).unwrap_or(&empty);
        let ctx = Ctx {
            form,
            view,
            home: &home,
            main_env: &main_env,
            busy: self.pending.is_some() || saving,
        };
        div()
            .flex_col()
            .gap(8.)
            .child(settings_heading("Accounts", highlighted))
            .child(note(
                "Each account is a Claude Code config folder with its own login. New threads \
                 start on the default; move a thread to another account from its model menu.",
            ))
            .when_some(recovery, |d, recovery| d.child(ctx.recovery(&recovery, accounts)))
            .child(
                div()
                    .flex_col()
                    .gap(6.)
                    .children(rows.iter().map(|row| ctx.row(row, rows.len(), manage))),
            )
            // The hold's card says so already.
            .when(accounts.is_unusable() && !held && !saving, |d| {
                d.child(note("Claude Code's account list can't be read right now."))
            })
            .child(note(
                "Each account has its own settings, skills, hooks and MCP servers, kept in its \
                 folder.",
            ))
            .child(ctx.add_existing(manage))
            .when(saving || self.pending.as_ref().is_some_and(|(v, _)| *v == view), |d| {
                d.child(note("Saving…"))
            })
            // An open form shows its own error; this is for the rest
            // (Make default, Restore).
            .when_some(form.error.clone().filter(|_| !ctx.inline_error(held)), |d, err| {
                d.child(error_line(err))
            })
    }
}

/// Whether a change made in Settings is being saved, and the hold card's
/// recovery, `read` from the host, if it shows. Saving is this plugin's
/// own save, or the host's up to the change's ack (`{"saving": true}`),
/// which holds the provider meanwhile: that's the save, shown as saving,
/// never a hold for the user to recover.
fn shown_recovery(
    accounts: &Registry,
    read: impl FnOnce() -> Option<String>,
) -> (bool, Option<Value>) {
    if accounts.saving() {
        return (true, None);
    }
    let Some(value) = read().and_then(|json| Value::parse(&json)) else { return (false, None) };
    if value.get("saving").and_then(Value::as_bool) == Some(true) {
        return (true, None);
    }
    (false, Some(value))
}

/// Why a change didn't happen, in red.
fn error_line(err: String) -> El {
    text(err).text_xs().text_color("danger")
}

/// Whether `id` is one of this section's fields in the view `suffix` names.
fn is_field(id: &str, suffix: &str) -> bool {
    let name = id.trim_end_matches(suffix);
    [form::ADD_NAME_FIELD, form::ADD_FOLDER_FIELD, form::RESET_FIELD, form::MAIN_FOLDER_FIELD]
        .contains(&name)
        || name.strip_prefix(form::RENAME_FIELD).is_some_and(|r| r.starts_with(':'))
}

/// What a view's section draws from.
struct Ctx<'a> {
    form: &'a Form,
    view: u64,
    home: &'a str,
    main_env: &'a str,
    busy: bool,
}

impl Ctx<'_> {
    /// Whether the open form shows this view's error itself: a rename,
    /// Main's folder, Add (while it's on) or Start over (while held).
    fn inline_error(&self, held: bool) -> bool {
        let form = self.form;
        form.renaming.is_some()
            || form.moving_main
            || (form.adding && add_existing_on())
            || (form.resetting && held)
    }

    /// The view's error, for the open form to show.
    fn error(&self) -> Option<El> {
        self.form.error.clone().map(error_line)
    }

    /// One account: badge, name, folder and state, then Rename and Make
    /// default (or the rename field), and Change folder for Main alone.
    fn row(&self, row: &Row, count: usize, manage: bool) -> El {
        let renaming = self.form.renaming.as_deref() == Some(row.id.as_str());
        let moving = self.form.moving_main && count == 1 && row.id == MAIN;
        let folder = if row.dir.is_empty() { self.main_env } else { row.dir.as_str() };
        let rename_field = field(&format!("{}:{}", form::RENAME_FIELD, row.id), self.view);
        let name = if renaming {
            div().flex_1().min_w_0().child(input_field(
                text_input(&rename_field, "Account name").max_lines(1).intercept(&["escape"]),
            ))
        } else {
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .min_w_0()
                .child(text(row.name.clone()).text_sm().medium().truncate())
                .when(row.default && count > 1, |d| d.child(tag("Default")))
        };
        let actions = if renaming {
            save_cancel("Save", format!("{}:{}", form::RENAME_SAVE, row.id))
        } else if moving {
            div()
        } else {
            div()
                .flex_row()
                .flex_none()
                .gap(6.)
                .child(small_button(
                    "Rename",
                    manage,
                    format!("accounts-rename:{} {}", row.id, row.name),
                ))
                .when(count > 1, |d| {
                    d.child(small_button(
                        "Make default",
                        manage && !row.default,
                        format!("{}:{}", form::DEFAULT, row.id),
                    ))
                })
                .when(count == 1 && row.id == MAIN, |d| {
                    d.child(small_button(
                        "Change folder…",
                        manage,
                        format!("accounts-main-folder:{folder}"),
                    ))
                })
        };
        let card = div()
            .flex_row()
            .items_center()
            .gap(12.)
            .px(12.)
            .py(10.)
            .rounded(8.)
            .border_1()
            .border_color(if row.default && count > 1 { "accent" } else { "border" })
            .when(row.default && count > 1, |d| d.bg("accent-soft"))
            .child(badge(&row.initials, row.default && count > 1))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(2.)
                    .child(name)
                    .child(
                        text(tilde(folder, self.home))
                            .text_xs()
                            .mono()
                            .text_color("text-muted")
                            .truncate()
                            .tooltip(folder.to_owned()),
                    )
                    .child(state_line(row)),
            )
            .child(actions);
        if renaming {
            return match self.error() {
                Some(error) => div().flex_col().gap(4.).child(card).child(error),
                None => card,
            };
        }
        if !moving {
            return card;
        }
        div().flex_col().gap(6.).child(card).child(
            div()
                .flex_col()
                .gap(6.)
                .p(12.)
                .rounded(8.)
                .border_1()
                .border_color("border")
                .child(text("Main's folder").text_sm().medium())
                .child(input_field(
                    text_input(field(form::MAIN_FOLDER_FIELD, self.view), "Folder, e.g. ~/.claude")
                        .max_lines(1)
                        .intercept(&["escape"]),
                ))
                .child(note(
                    "Claude Code runs Main from this folder: its login, settings, skills, hooks \
                     and MCP servers. Threads keep their history.",
                ))
                .when_some(self.error(), El::child)
                .child(save_cancel("Save", form::MAIN_FOLDER_SAVE.to_owned())),
        )
    }

    /// Add existing folder: a button, then a name and a folder; off until
    /// the gate opens ([`ADD_EXISTING_FLAG`]).
    fn add_existing(&self, manage: bool) -> El {
        let on = add_existing_on();
        if !(self.form.adding && on) {
            return div()
                .flex_col()
                .gap(4.)
                .child(div().flex_row().child(small_button(
                    "Add existing folder…",
                    manage && on,
                    "accounts-add".to_owned(),
                )))
                .when(!on, |d| {
                    d.child(note(
                        "Adding accounts turns on once signing in to a second account is tested \
                         on this computer's login store.",
                    ))
                });
        }
        div()
            .flex_col()
            .gap(6.)
            .p(12.)
            .rounded(8.)
            .border_1()
            .border_color("border")
            .child(text("Add an existing Claude Code folder").text_sm().medium())
            .child(input_field(
                text_input(field(form::ADD_NAME_FIELD, self.view), "Name, e.g. Work")
                    .max_lines(1)
                    .intercept(&["escape"]),
            ))
            .child(input_field(
                text_input(field(form::ADD_FOLDER_FIELD, self.view), "Folder, e.g. ~/.claude-work")
                    .max_lines(1)
                    .intercept(&["escape"]),
            ))
            .child(note(
                "The folder keeps its own login, settings, skills, hooks and MCP servers. It \
                 must already exist and be no other account's.",
            ))
            .when_some(self.error(), El::child)
            .child(save_cancel("Add", form::ADD_SAVE.to_owned()))
    }

    /// A held list (#466): why, what the app last knew with Restore, and
    /// Start over with main on a folder the user confirms.
    fn recovery(&self, recovery: &Value, accounts: &Registry) -> El {
        let reason = recovery.get("reason").and_then(Value::as_str).unwrap_or_default();
        let why = match reason {
            "lost" => {
                "Claude Code's settings couldn't be read, and the app can't confirm which folder \
                 its Main account should use. Claude Code threads wait until you confirm it."
            }
            "changed" => {
                "Claude Code's account list brings back an account that was removed, or puts one \
                 on another folder, so threads that were on it could start on another login. \
                 Claude Code threads wait until you restore the list or start over."
            }
            "missing" => {
                "The app's record of Claude Code's accounts wasn't found, so it can't tell whose \
                 login its folder is. Claude Code threads wait until you start over."
            }
            _ if accounts.is_unusable() => {
                "Claude Code's account list can't be read, so the app can't tell whose login its \
                 folder is. Claude Code threads wait until you restore the list or start over."
            }
            _ => {
                "Claude Code lists fewer accounts than the app knows it had, so the app can't \
                 tell whose login its folder is. Claude Code threads wait until you restore the \
                 list or start over."
            }
        };
        let known = recovery.get("known").filter(|k| !k.is_null());
        let list = known_list(known);
        let revision = known.and_then(|k| k.get("revision")).and_then(Value::as_f64);
        let env_main =
            recovery.get("main").and_then(Value::as_str).unwrap_or(self.main_env).to_owned();
        let main_known = main_folder(&list, &env_main);
        let busy = self.busy;
        div()
            .flex_col()
            .gap(8.)
            .p(12.)
            .rounded(8.)
            .border_1()
            .border_color("warning")
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .child(icon("alert").size(14.).text_color("warning"))
                    .child(text("Claude Code's accounts are on hold").text_sm().medium()),
            )
            .child(note(why))
            .when(!list.is_empty(), |d| {
                d.child(text("What the app last knew").text_xs().text_color("text-faint")).child(
                    div().flex_col().gap(4.).children(list.iter().map(|a| {
                        // Name over folder, as in the list: both keep room
                        // at large text sizes.
                        let dir = if a.dir.is_empty() { self.main_env } else { &a.dir };
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(badge(&a.initials, false))
                            .child(
                                div()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(text(a.name.clone()).text_sm().truncate())
                                    .child(
                                        text(tilde(dir, self.home))
                                            .text_xs()
                                            .mono()
                                            .text_color("text-muted")
                                            .truncate()
                                            .tooltip(dir.to_owned()),
                                    ),
                            )
                    })),
                )
            })
            .child(if self.form.resetting {
                div()
                    .flex_col()
                    .gap(6.)
                    .child(note(
                        "Start over with only Main, on this folder. Every other account is kept as \
                         removed: its threads ask which account to go on with.",
                    ))
                    .child(input_field(
                        text_input(field(form::RESET_FIELD, self.view), "Main's folder")
                            .max_lines(1)
                            .intercept(&["escape"]),
                    ))
                    .when_some(self.error(), El::child)
                    .child(save_cancel("Start over", form::RESET_CONFIRM.to_owned()))
            } else {
                div()
                    .flex_row()
                    .gap(6.)
                    .when_some(revision.filter(|_| !list.is_empty()), |d, revision| {
                        d.child(small_button(
                            "Restore this list",
                            !busy,
                            format!("{}:{revision}", form::RESTORE),
                        ))
                    })
                    .child(small_button(
                        "Start over with Main…",
                        !busy,
                        format!("accounts-reset:{main_known}"),
                    ))
            })
    }
}

/// One account the app last knew, as recovery shows it.
#[derive(Debug, Default, PartialEq)]
struct Known {
    id: String,
    name: String,
    initials: String,
    dir: String,
}

/// The list in recovery's `known`.
fn known_list(known: Option<&Value>) -> Vec<Known> {
    known
        .and_then(|k| k.get("list"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|a| {
                    let s =
                        |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
                    Known { id: s("id"), name: s("name"), initials: s("initials"), dir: s("dir") }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Main's folder as the app last knew it (its row, by id), else where the
/// app's environment points.
fn main_folder(list: &[Known], env_main: &str) -> String {
    list.iter()
        .find(|a| a.id == MAIN)
        .map(|a| a.dir.clone())
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| env_main.to_owned())
}

/// A primary `label` button on `act`, and Cancel.
fn save_cancel(label: &str, act: String) -> El {
    div()
        .flex_row()
        .flex_none()
        .gap(6.)
        .child(primary_button(label).on_click(act))
        .child(ghost_button("Cancel").on_click("accounts-cancel"))
}

/// Whether Add existing folder is on ([`ADD_EXISTING_FLAG`]).
fn add_existing_on() -> bool {
    host::kv_get(ADD_EXISTING_FLAG).as_deref() == Some("on")
}

/// `How it stands`: the default, the environment's sign-in, and whether
/// the app has taken it in.
fn state_line(row: &Row) -> El {
    let (dot, words) = match row.state {
        RowState::Held => ("danger", "Its folder is another account's: nothing runs on it"),
        RowState::Waiting => ("text-faint", "Waiting for the app"),
        RowState::Ready if row.env_auth => ("success", "Uses the app's environment"),
        RowState::Ready => ("success", "Ready"),
    };
    div()
        .flex_row()
        .items_center()
        .gap(6.)
        .child(div().size(6.).rounded_full().bg(dot).flex_none())
        .child(text(words).text_xs().text_color("text-muted").truncate())
}

/// A round initials badge.
/// An account's initials in a circle that grows with the text (a pill for
/// two letters at large sizes). On the default's highlighted row it stands
/// out from the row's tint: plain surface, accent edge.
fn badge(initials: &str, on_tint: bool) -> El {
    div()
        .min_w(28.)
        .min_h(28.)
        .px(6.)
        .py(2.)
        .flex_none()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(if on_tint { "surface" } else { "accent-soft" })
        .border_1()
        .border_color(if on_tint { "accent" } else { "border" })
        .nowrap()
        .text_xs()
        .medium()
        .text_color("text")
        .child(initials.to_owned())
}

fn tag(label: &str) -> El {
    div()
        .flex_none()
        .px(6.)
        .py(1.)
        .rounded(4.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .text_xs()
        .text_color("text-muted")
        .child(label.to_owned())
}

/// A small row button; faint and inert when it can't be used now.
fn small_button(label: &str, on: bool, act: String) -> El {
    button(label).text_xs().when(!on, |d| d.opacity(0.5)).when(on, |d| d.on_click(act))
}

fn note(body: &str) -> El {
    text(body).text_xs().text_color("text-muted")
}

fn input_field(input: El) -> El {
    div()
        .px(10.)
        .py(6.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .text_sm()
        .child(input)
}

/// `dir` with the home folder as `~`.
fn tilde(dir: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    // A folder the host resolved may carry macOS's `/private` where HOME
    // goes through the `/tmp` or `/var` link.
    let resolved = dir.strip_prefix("/private").filter(|d| d.starts_with(home));
    match resolved.unwrap_or(dir).strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => dir.to_owned(),
    }
}

/// A typed `~/…` as the full path.
fn expand_home(dir: &str) -> String {
    match dir.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", host::home_dir().trim_end_matches('/')),
        None if dir == "~" => host::home_dir(),
        None => dir.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_show_under_home_as_tilde() {
        assert_eq!(tilde("/Users/me/.claude-work", "/Users/me"), "~/.claude-work");
        assert_eq!(tilde("/Users/me", "/Users/me/"), "~");
        assert_eq!(tilde("/Users/meow/.claude", "/Users/me"), "/Users/meow/.claude");
        assert_eq!(tilde("/opt/claude", ""), "/opt/claude");
        assert_eq!(tilde("/private/tmp/h/.claude-work", "/tmp/h"), "~/.claude-work");
    }

    /// A change saving here shows as saving, not as the hold the host keeps
    /// meanwhile; so does one the host still saves after this plugin's
    /// commit, up to its ack. Once nothing saves, the host's hold shows.
    #[test]
    fn no_hold_card_while_a_change_saves() {
        let held = || Some(r#"{"reason":"unknown"}"#.to_owned());
        let host_saving = || Some(r#"{"saving":true}"#.to_owned());
        let (saving, card) = shown_recovery(&Registry::saving_for_test(), held);
        assert!(saving && card.is_none());
        let idle = Registry::saving_for_test().settled_for_test();
        // Committed here, not acked yet: still saving, no card.
        let (saving, card) = shown_recovery(&idle, host_saving);
        assert!(saving && card.is_none());
        let (saving, card) = shown_recovery(&idle, held);
        assert!(!saving && card.is_some());
        assert_eq!(shown_recovery(&idle, || None), (false, None));
    }

    #[test]
    fn an_outcome_for_another_op_changes_nothing() {
        let mut ui = AccountsUi::default();
        ui.form(2).renaming = Some("work".into());
        ui.pending = Some((2, "rename".into()));
        ui.done(&["default".into(), String::new()]);
        assert!(ui.pending.is_some(), "not the one it waits for");
        ui.done(&["rename".into(), "There's already an account named Job.".into()]);
        assert!(ui.pending.is_none());
        assert!(ui.forms[&2].renaming.is_some(), "left open to fix");
        assert_eq!(ui.forms[&2].error.as_deref(), Some("There's already an account named Job."));
        ui.pending = Some((2, "rename".into()));
        ui.done(&["rename".into(), String::new()]);
        assert!(!ui.forms.contains_key(&2), "closed");
    }

    /// Two views of the section keep their own forms and fields: typing in
    /// one changes nothing in the other, and closing one leaves the other.
    #[test]
    fn an_open_form_shows_its_own_error() {
        let ctx = |form: &Form, held: bool| {
            Ctx { form, view: 2, home: "/Users/me", main_env: "", busy: false }.inline_error(held)
        };
        let error = Some("There's already an account named Job.".to_owned());
        let renaming =
            Form { renaming: Some("work".into()), error: error.clone(), ..Form::default() };
        assert!(ctx(&renaming, false), "beside the row being renamed");
        let moving = Form { moving_main: true, error: error.clone(), ..Form::default() };
        assert!(ctx(&moving, false));
        // Start over shows its error only while its card is there.
        let resetting = Form { resetting: true, error: error.clone(), ..Form::default() };
        assert!(ctx(&resetting, true));
        assert!(!ctx(&resetting, false));
        // Nothing open (Make default, Restore): under the section.
        assert!(!ctx(&Form { error, ..Form::default() }, true));
    }

    #[test]
    fn each_view_has_its_own_form() {
        let mut ui = AccountsUi::default();
        ui.form(2).resetting = true;
        ui.form(5).resetting = true;
        let typed = |view: u64, text: &str| {
            UiEvent::InputChanged(InputState {
                id: field(form::RESET_FIELD, view),
                text: text.into(),
                cursor: 0,
            })
        };
        assert!(ui.handle(&typed(2, "/Users/me/.claude"), Some(2)));
        assert!(ui.handle(&typed(5, " /Users/me/.claude-other "), Some(5)));
        assert_eq!(ui.text(form::RESET_FIELD, 2), "/Users/me/.claude");
        assert_eq!(ui.text(form::RESET_FIELD, 5), "/Users/me/.claude-other");
        // Another view's field, as if typed here: not this view's.
        assert!(!ui.handle(&typed(5, "x"), Some(2)));
        assert!(!ui.handle(&typed(2, "x"), None), "no view");
        ui.close(2);
        assert!(!ui.forms.contains_key(&2) && ui.forms[&5].resetting);
        assert_eq!(ui.text(form::RESET_FIELD, 2), "");
        assert_eq!(ui.text(form::RESET_FIELD, 5), "/Users/me/.claude-other");
    }

    /// Start over offers Main's own folder, by its id, wherever its row is.
    #[test]
    fn start_over_offers_mains_own_folder() {
        let known = Value::parse(
            r#"{"list":[{"id":"work","name":"Work","initials":"W","dir":"/Users/me/.claude-work"},
                {"id":"main","name":"Main","initials":"M","dir":"/Users/me/.claude"}]}"#,
        );
        let list = known_list(known.as_ref());
        assert_eq!(main_folder(&list, "/env"), "/Users/me/.claude");
        assert_eq!(main_folder(&list[..1], "/env"), "/env", "Main removed: the environment's");
        let blank = [Known { id: MAIN.into(), ..Known::default() }];
        assert_eq!(main_folder(&blank, "/env"), "/env");
    }
}
