//! [`proto::Request::ThreadOp`] end to end through `answer` (#570): each
//! runs the code this computer's own sidebar runs, a fork sent twice forks
//! once, and a connection that didn't ask for it is refused.

use hal_remote_proto::{Request, Response, ThreadOp};

use super::archive::tests::Setup;
use crate::thread::ItemKind;

fn op(thread: &str, op: ThreadOp) -> Request {
    Request::ThreadOp { thread: thread.into(), op }
}

fn user(text: &str) -> ItemKind {
    ItemKind::User {
        text: text.into(),
        attachments: Vec::new(),
        sender: None,
        meta: Default::default(),
    }
}

#[test]
fn rename_and_background_run_here() {
    let s = Setup::new();
    let (id, thread) = s.thread(1);
    let renamed = s.ask(1, op(&id, ThreadOp::Rename { title: " Plans ".into() }));
    assert_eq!(renamed, Ok(Response::Done));
    let moved = s.ask(1, op(&id, ThreadOp::Background { on: true }));
    assert_eq!(moved, Ok(Response::Done));
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.title.as_deref(), Some("Plans"));
        assert!(t.background());
    });
    // No title: nothing changes, as here.
    assert_eq!(s.ask(1, op(&id, ThreadOp::Rename { title: "  ".into() })), Ok(Response::Done));
    s.app.update(|cx| assert_eq!(thread.read(cx).title.as_deref(), Some("Plans")));
}

#[test]
fn a_connection_without_the_feature_is_refused() {
    let s = Setup::new();
    let (id, thread) = s.thread(1);
    let refused = s.ask(2, op(&id, ThreadOp::Rename { title: "No".into() }));
    assert!(refused.is_err());
    s.app.update(|cx| assert_ne!(thread.read(cx).title.as_deref(), Some("No")));
}

#[test]
fn a_thread_thats_gone_says_so() {
    let s = Setup::new();
    let gone = s.ask(1, op("no-such-thread", ThreadOp::Background { on: true }));
    assert!(gone.unwrap_err().contains("no such thread"));
    let (id, _) = s.thread(1);
    // A task that ended already: nothing to stop, as on this computer.
    let task = s.ask(1, op(&id, ThreadOp::StopTask { task: "nope".into() }));
    assert_eq!(task, Ok(Response::Done));
    assert!(s.ask(1, op(&id, ThreadOp::Unknown)).is_err());
}

#[test]
fn a_fork_from_a_message_gets_the_id_asked_for_once() {
    let s = Setup::new();
    let (id, thread) = s.thread(0);
    let item = s.app.update(|cx| {
        thread.update(cx, |t, _| {
            let ix = t.push_for_test(user("first"));
            t.push_for_test(user("second"));
            t.item_ids().unwrap().nth(ix).unwrap()
        })
    });
    let fork = uuid::Uuid::new_v4().to_string();
    let ask = || op(&id, ThreadOp::Fork { at: Some(item), id: Some(fork.clone()) });
    let first = s.ask(1, ask());
    assert_eq!(first, Ok(Response::ThreadStarted { thread: fork.clone() }));
    // Its answer was lost, and it's sent again: the same fork, not a second.
    let count = |s: &Setup| s.app.update(|cx| s.state.read(cx).all_threads().count());
    let before = count(&s);
    assert_eq!(s.ask(1, ask()), Ok(Response::ThreadStarted { thread: fork.clone() }));
    assert_eq!(count(&s), before);
    // The window here stays on what it showed.
    s.app.update(|cx| {
        assert_ne!(s.state.read(cx).active_local_id(cx).as_deref(), Some(fork.as_str()));
    });
    // An id that isn't a UUID would name a file: refused.
    let bad = op(&id, ThreadOp::Fork { at: Some(item), id: Some("../x".into()) });
    assert!(s.ask(1, bad).is_err());
}

#[test]
fn items_say_where_a_fork_can_start() {
    let s = Setup::new();
    let (_, thread) = s.thread(1);
    s.app.update(|cx| {
        thread.update(cx, |t, _| {
            t.push_for_test(user("hi"));
        });
        let t = thread.read(cx);
        let history = t.history().unwrap();
        let metas: Vec<bool> = history
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let (_, meta) = super::convert::item_with_meta(
                    item,
                    ix,
                    1,
                    std::path::Path::new("/"),
                    &mut Default::default(),
                );
                meta.forkable
            })
            .collect();
        // The notice can't start one; the message can.
        assert_eq!(metas, vec![false, true]);
    });
}

/// Two test providers, forgotten when dropped: the provider list is
/// global, and other tests mustn't see them.
struct Providers(String, String);

impl Drop for Providers {
    fn drop(&mut self) {
        for id in [&self.0, &self.1] {
            crate::agent::plugins::unload_for_test(id);
            crate::agent::plugins::forget(id);
        }
    }
}

/// Two providers (named after `tag`, so tests don't share them) that both
/// list a "work" account, with one model each.
fn two_providers(s: &Setup, tag: &str) -> Providers {
    let providers = Providers(format!("test.{tag}-a"), format!("test.{tag}-b"));
    let (a, b) = (providers.0.as_str(), providers.1.as_str());
    for (id, name) in [(a, "Alpha"), (b, "Beta")] {
        let info = format!(
            r#"{{"name":"{name}","available":true,"models":[{{"value":"m1","display_name":"{name} M1",
                "description":"","effort_levels":[]}}]}}"#
        );
        crate::agent::plugins::provide(id, &info).unwrap();
        crate::agent::plugins::load_for_test(id);
    }
    s.app.update(|cx| {
        let accounts = |who: &str| {
            format!(
                r#"{{"default":"main","list":[{{"id":"main","name":"{who} main"}},
                    {{"id":"work","name":"{who} work"}}]}}"#
            )
        };
        for (id, who) in [(a, "Alpha"), (b, "Beta")] {
            let json = accounts(who);
            crate::plugins::channels::publish_for_test(id, "hal.accounts/v1", "list", &json, cx);
        }
    });
    providers
}

fn summary(id: &str, cx: &gpui::App) -> hal_remote_proto::ThreadSummary {
    super::convert::thread_summary(id, &crate::agent::plugins::catalog(), cx).unwrap()
}

fn set_model(thread: &str, model: &str, account: Option<&str>) -> Request {
    Request::SetModel {
        thread: thread.into(),
        model: model.into(),
        effort: None,
        handover: false,
        account: account.map(str::to_owned),
    }
}

/// SetModel's account is the target model's provider's, set after the
/// switch; a summary names it for every provider, and Claude's old field
/// stays empty off Claude.
#[test]
fn set_model_puts_the_thread_on_the_new_providers_account() {
    let s = Setup::new();
    let providers = two_providers(&s, "remote-acct-switch");
    let (a, b) = (providers.0.as_str(), providers.1.as_str());
    let (id, thread) = s.thread(0);
    let on_a = format!("{a}:m1");
    let on_b = format!("{b}:m1");
    assert_eq!(s.ask(1, set_model(&id, &on_a, Some("work"))), Ok(Response::Done));
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.provider.as_deref(), Some(a));
        assert_eq!(t.account.as_deref(), Some("work"));
        let summary = summary(&id, cx);
        assert_eq!(summary.provider_account.map(|a| a.name).as_deref(), Some("Alpha work"));
        assert_eq!(summary.account, None, "not Claude: the old field stays out");
    });
    // The same id on the other provider: the model goes first, then its
    // own "work" (not a no-op because the id matches).
    assert_eq!(s.ask(1, set_model(&id, &on_b, Some("work"))), Ok(Response::Done));
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.provider.as_deref(), Some(b));
        assert_eq!(t.account.as_deref(), Some("work"));
        let summary = summary(&id, cx);
        assert_eq!(summary.provider_account.map(|a| a.name).as_deref(), Some("Beta work"));
    });
    // Without an account, a switch starts on the new provider's default.
    assert_eq!(s.ask(1, set_model(&id, &on_a, None)), Ok(Response::Done));
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.provider.as_deref(), Some(a));
        assert_eq!(t.account_id(cx).as_deref(), Some("main"));
    });
}

/// An account the target provider doesn't list (removed since the phone's
/// list came, or another provider's) is refused, and nothing changes.
#[test]
fn a_set_model_with_an_unknown_account_changes_nothing() {
    let s = Setup::new();
    let providers = two_providers(&s, "remote-acct-refused");
    let (a, b) = (providers.0.as_str(), providers.1.as_str());
    let (id, thread) = s.thread(0);
    assert_eq!(s.ask(1, set_model(&id, &format!("{a}:m1"), Some("work"))), Ok(Response::Done));
    s.app.update(|cx| {
        let json = r#"{"default":"main","list":[{"id":"main","name":"Beta main"}]}"#;
        crate::plugins::channels::publish_for_test(b, "hal.accounts/v1", "list", json, cx);
    });
    let refused = s.ask(1, set_model(&id, &format!("{b}:m1"), Some("work"))).unwrap_err();
    assert!(refused.contains("account `work`"), "{refused}");
    s.app.update(|cx| {
        let t = thread.read(cx);
        assert_eq!(t.provider.as_deref(), Some(a), "the model stays");
        assert_eq!(t.account.as_deref(), Some("work"), "the account stays");
    });
    // Its own account removed: the thread runs on the default, and the
    // summary says so.
    s.app.update(|cx| {
        let json = r#"{"default":"main","list":[{"id":"main","name":"Alpha main"},
            {"id":"home","name":"Alpha home"}]}"#;
        crate::plugins::channels::publish_for_test(a, "hal.accounts/v1", "list", json, cx);
        let summary = summary(&id, cx);
        assert_eq!(summary.provider_account.map(|a| a.id).as_deref(), Some("main"));
    });
}
