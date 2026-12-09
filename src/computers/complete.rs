//! The composer's `/` and `@` lists for another computer's threads: that
//! computer makes them, as for its own composer
//! ([`proto::Feature::Completion`]), and they're kept here a while.
//!
//! A host call reads what came ([`commands`], [`files`]) and says what to
//! ask for; the effect it pushes asks ([`fetch`]). Files that came are
//! announced as `files-changed` for the remote folder, as a local index
//! announces itself, so an open `@` menu reads them. An empty command list
//! is asked again on the composer's own retries, as a local one loading.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

use futures::channel::oneshot;
use gpui::{App, Global};
use hal_remote_client::Error;
use hal_remote_proto::{self as proto, Feature, Request, Response};

use super::{ids, panels::Session, sends};
use crate::plugins::runtime::t;

/// What a computer without [`Feature::Completion`] answers here.
const NOT_OFFERED: &str = "\u{0}no completion";
/// How long a list that came is used before it's asked for again (it's
/// still shown meanwhile).
const FRESH: Duration = Duration::from_secs(30);
/// The same for an empty one: the other computer may still be loading it.
const FRESH_EMPTY: Duration = Duration::from_millis(500);
/// An unanswered request is asked again after this.
const PATIENCE: Duration = Duration::from_secs(10);
/// How many file searches are kept, the newest last.
const KEPT_SEARCHES: usize = 32;

/// What to ask a computer for (an effect, as a host call can't ask).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Want {
    Commands { server: String, list: CommandList, skills: bool },
    Files { server: String, cwd: String, query: String },
}

/// Whose `/` menu: a started thread's, or a new thread's in a folder on a
/// model (none: that computer's default).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommandList {
    Thread(String),
    Draft { cwd: String, model: Option<String> },
}

#[derive(Debug)]
enum Entry<T> {
    Asked(Instant),
    Came(T, Instant),
}

impl<U> Entry<Vec<U>> {
    /// What came, and whether to ask again.
    fn read(entry: Option<&Self>) -> (Option<&Vec<U>>, bool) {
        match entry {
            None => (None, true),
            Some(Entry::Asked(at)) => (None, at.elapsed() > PATIENCE),
            Some(Entry::Came(list, at)) => {
                let fresh = if list.is_empty() { FRESH_EMPTY } else { FRESH };
                (Some(list), at.elapsed() > fresh)
            }
        }
    }
}

/// What came from each computer.
#[derive(Default)]
pub struct Lists {
    commands: HashMap<Want, Entry<Vec<proto::Command>>>,
    files: VecDeque<(Want, Entry<Vec<String>>)>,
    /// Computers that don't offer the lists, on this connection.
    old: HashSet<String>,
}

impl Global for Lists {}

impl Lists {
    fn asked(&mut self, want: &Want) {
        let at = Instant::now();
        match want {
            Want::Commands { .. } => {
                self.commands.entry(want.clone()).or_insert(Entry::Asked(at));
            }
            Want::Files { .. } => {
                if !self.files.iter().any(|(w, _)| w == want) {
                    self.files.push_back((want.clone(), Entry::Asked(at)));
                    if self.files.len() > KEPT_SEARCHES {
                        self.files.pop_front();
                    }
                }
            }
        }
    }

    /// `want`'s answer came: kept, or on a failure forgotten (asked again
    /// next time). Whether files came for a search still kept.
    fn answered(&mut self, want: &Want, result: Result<Response, Error>) -> bool {
        let server = match want {
            Want::Commands { server, .. } | Want::Files { server, .. } => server,
        };
        let at = Instant::now();
        match (want, result) {
            (Want::Commands { .. }, Ok(Response::Commands { commands })) => {
                self.commands.insert(want.clone(), Entry::Came(commands, at));
            }
            (Want::Files { .. }, Ok(Response::Files { paths })) => {
                if let Some((_, entry)) = self.files.iter_mut().find(|(w, _)| w == want) {
                    *entry = Entry::Came(paths, at);
                    return true;
                }
            }
            (_, result) => {
                if matches!(&result, Err(Error::Host { reason }) if reason == NOT_OFFERED) {
                    self.old.insert(server.clone());
                }
                self.commands.remove(want);
                self.files.retain(|(w, _)| w != want);
            }
        }
        false
    }

    /// Up to `limit` files for search `want`, and whether to ask for it.
    /// While its answer is on its way, the newest one for the same folder,
    /// narrowed to its query, so the menu doesn't close at each key.
    fn search(&self, want: &Want, limit: usize) -> (Vec<String>, bool) {
        let entry = self.files.iter().find(|(w, _)| w == want).map(|(_, e)| e);
        let (came, again) = Entry::read(entry);
        if let Some(paths) = came {
            return (paths.iter().take(limit).cloned().collect(), again);
        }
        let Want::Files { server, cwd, query } = want else { return (Vec::new(), again) };
        let newest = self.files.iter().rev().find_map(|(w, e)| match (w, e) {
            (Want::Files { server: s, cwd: c, .. }, Entry::Came(paths, _))
                if s == server && c == cwd =>
            {
                Some(paths)
            }
            _ => None,
        });
        let mut scored: Vec<(i32, &String)> = (newest.into_iter().flatten())
            .filter_map(|p| crate::project::fuzzy_score(query, p).map(|s| (s, p)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        (scored.into_iter().take(limit).map(|(_, p)| p.clone()).collect(), again)
    }

    /// Server `server` connected again: what it said before may be stale,
    /// and it may have been updated.
    fn reconnected(&mut self, server: &str) {
        let other = |w: &Want| !matches!(w, Want::Commands { server: s, .. } | Want::Files { server: s, .. } if s == server);
        self.commands.retain(|w, _| other(w));
        self.files.retain(|(w, _)| other(w));
        self.old.remove(server);
    }
}

/// Whether `server` offers the lists, as far as this connection knows.
pub fn offered(server: &str, cx: &App) -> bool {
    cx.try_global::<Lists>().is_none_or(|l| !l.old.contains(server))
}

/// The `/` menu's commands (or skills) remote thread (or draft) `thread`
/// offers, as they last came, and what to ask for.
pub fn commands(thread: &str, skills: bool, cx: &App) -> (Vec<proto::Command>, Option<Want>) {
    let Some(remote) = ids::remote(thread) else { return (Vec::new(), None) };
    let list = if sends::is_draft(remote.id) {
        let Some(draft) = super::actions::draft(thread, cx) else { return (Vec::new(), None) };
        CommandList::Draft { cwd: draft.path, model: draft.model }
    } else {
        CommandList::Thread(remote.id.to_owned())
    };
    let want = Want::Commands { server: remote.server.to_owned(), list, skills };
    let lists = cx.try_global::<Lists>();
    let (came, again) = Entry::read(lists.and_then(|l| l.commands.get(&want)));
    (came.cloned().unwrap_or_default(), again.then_some(want))
}

/// Up to `limit` files of remote folder `cwd` that match `query`, as they
/// came, and what to ask for.
pub fn files(cwd: &str, query: &str, limit: usize, cx: &App) -> (Vec<String>, Option<Want>) {
    let Some(remote) = ids::remote(cwd) else { return (Vec::new(), None) };
    if limit == 0 {
        return (Vec::new(), None);
    }
    let want = Want::Files {
        server: remote.server.to_owned(),
        cwd: remote.id.to_owned(),
        query: query.to_owned(),
    };
    let Some(lists) = cx.try_global::<Lists>() else { return (Vec::new(), Some(want)) };
    let (paths, again) = lists.search(&want, limit);
    (paths, again.then_some(want))
}

/// Ask for `want` (unless it's asked already), off the main thread.
pub fn fetch(want: Want, cx: &mut App) {
    let lists = cx.default_global::<Lists>();
    let (server, request) = match &want {
        Want::Commands { server, list, skills } => {
            let (thread, cwd, model) = match list {
                CommandList::Thread(id) => (Some(id.clone()), None, None),
                CommandList::Draft { cwd, model } => (None, Some(cwd.clone()), model.clone()),
            };
            (server.clone(), Request::Commands { thread, cwd, model, skills: *skills })
        }
        Want::Files { server, cwd, query } => {
            let request = Request::SearchFiles {
                cwd: cwd.clone(),
                query: query.clone(),
                limit: proto::MAX_FILE_MATCHES,
            };
            (server.clone(), request)
        }
    };
    if lists.old.contains(&server) {
        return;
    }
    lists.asked(&want);
    let (tx, rx) = oneshot::channel();
    let sent = super::actions::link(
        &server,
        Box::new(move |s: &mut Session| {
            if s.ready() && !s.granted(Feature::Completion) {
                let _ = tx.send(Err(Error::Host { reason: NOT_OFFERED.to_owned() }));
                return;
            }
            s.request(request, tx, None);
        }),
        cx,
    );
    if !sent {
        let _ = cx.default_global::<Lists>().answered(&want, Err(Error::NotConnected));
        return;
    }
    cx.spawn(async move |cx| {
        let result = rx.await.unwrap_or(Err(Error::Disconnected));
        cx.update(|cx| {
            if cx.default_global::<Lists>().answered(&want, result)
                && let Want::Files { server, cwd, .. } = want
            {
                let folder = super::ids::qualify(&server, &cwd);
                crate::plugins::registry::broadcast(t::HostEvent::FilesChanged(folder), cx);
            }
        });
    })
    .detach();
}

/// Server `server` connected again.
pub fn reconnected(server: &str, cx: &mut App) {
    if cx.has_global::<Lists>() {
        cx.global_mut::<Lists>().reconnected(server);
    }
}

/// `server` turned out not to offer the lists (tests).
#[cfg(test)]
pub fn not_offered_for_test(server: &str, cx: &mut App) {
    cx.default_global::<Lists>().old.insert(server.to_owned());
}

#[cfg(test)]
#[path = "complete_tests.rs"]
mod tests;
