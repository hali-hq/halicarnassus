//! Workers: heavy work off the main thread, like a web page's Web Workers.
//!
//! Your plugin runs on the app's main thread, between frames: a call that
//! takes 20 ms costs the window frames. A worker is a second copy of your
//! plugin on a thread of its own. You [`post`] it messages; it handles them
//! one at a time, in order, and answers with [`emit`], as often as it
//! likes. Each answer reaches your plugin as a
//! [`HostEvent::WorkerMessage`](crate::HostEvent::WorkerMessage) `(worker,
//! message)`; a worker that fails sends
//! [`HostEvent::WorkerError`](crate::HostEvent::WorkerError) instead.
//!
//! Messages are strings: use [`json`](crate::json) for anything structured.
//! A worker is a separate instance, so it shares nothing with your plugin;
//! it keeps its own state between messages (a cache, an index) until it's
//! stopped. Name workers as you like; a plugin may run 8 at once.
//!
//! A worker can't see the app (threads, views, settings…). It may call
//! [`host::log`], [`host::now`], [`host::utc_offset`], [`host::home_dir`],
//! [`emit`], and, with the capabilities your plugin has when it posts,
//! [`host::read_file`], [`host::read_file_range`], [`host::read_folder`]
//! ("read-files"), [`host::process`] and [`host::process_read`] ("process").
//! Anything else stops it with a `WorkerError`. It can't ask the user for a
//! capability: make one call that needs it from your plugin first, which
//! asks. A message may take up to a minute. Don't sleep in a worker (it
//! can't be stopped while it sleeps): post it again from a timer instead.
//!
//! A failed worker's state is gone: the next message (one queued already,
//! or your next post) starts it from scratch. Its messages reach you a
//! frame's worth at a time; a worker emitting faster than that waits in
//! [`emit`].
//!
//! Workers stop when your plugin is reloaded (a new build starts its own),
//! disabled or removed, and when the app quits.
//!
//! ```ignore
//! use hal_sdk::*;
//!
//! #[derive(Default)]
//! struct Index { files: Vec<String> }
//!
//! impl Plugin for Index {
//!     // …
//!     fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
//!         if let UiEvent::Action(a) = event && a == "scan" {
//!             let _ = worker::post("scan", "/Users/me/project");
//!         }
//!     }
//!     fn on_host_event(&mut self, event: HostEvent) {
//!         match event {
//!             HostEvent::WorkerMessage((_, files)) => {
//!                 self.files = files.lines().map(str::to_owned).collect();
//!             }
//!             HostEvent::WorkerError((_, error)) => host::log(&error),
//!             _ => {}
//!         }
//!     }
//! }
//!
//! #[derive(Default)]
//! struct Scanner;
//!
//! impl Worker for Scanner {
//!     fn message(&mut self, _name: &str, folder: String) {
//!         let entries = host::read_folder(&folder).unwrap_or_default();
//!         let names: Vec<String> = entries.into_iter().map(|e| e.name).collect();
//!         worker::emit(&names.join("\n"));
//!     }
//! }
//!
//! export_plugin!(Index, worker: Scanner);
//! ```

use crate::host;

/// What runs in your plugin's workers. Register it with
/// `export_plugin!(MyPlugin, worker: MyWorker)`; one value of it is made per
/// worker, the first time it gets a message.
pub trait Worker: Default + 'static {
    /// A message your plugin posted to the worker `name` ([`post`]). Answer
    /// with [`emit`], now or in a later message.
    fn message(&mut self, name: &str, message: String);
}

/// The worker of a plugin that has none: a message to it fails, so the
/// plugin hears a [`HostEvent::WorkerError`](crate::HostEvent::WorkerError)
/// saying so.
#[derive(Default)]
pub struct NoWorker;

impl Worker for NoWorker {
    #[allow(clippy::panic, reason = "the trap is how the plugin hears of it (`WorkerError`)")]
    fn message(&mut self, name: &str, _message: String) {
        panic!(
            "worker \"{name}\" got a message, but this plugin has no worker: export one with \
             `export_plugin!(MyPlugin, worker: MyWorker)`"
        );
    }
}

/// Send `message` to your worker `name`, starting it if it isn't running.
/// Fails when 8 others are running, or the app couldn't start a thread.
pub fn post(name: &str, message: &str) -> Result<(), String> {
    host::worker_post(name, message)
}

/// Stop your worker `name`: the message it's handling is cut short, the
/// queued ones are dropped, and nothing more it emitted reaches you. The
/// next [`post`] starts it again, from scratch.
pub fn stop(name: &str) {
    host::worker_stop(name);
}

/// In a worker: send `message` to your plugin, as a
/// [`HostEvent::WorkerMessage`](crate::HostEvent::WorkerMessage). Waits
/// while 256 of the worker's messages haven't reached the plugin yet. Does
/// nothing in the plugin itself.
pub fn emit(message: &str) {
    host::worker_emit(message);
}
