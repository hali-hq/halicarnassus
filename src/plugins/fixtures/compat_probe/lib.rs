//! Built against the WIT of 2026-12-01 (before remote threads) and kept
//! compiled: the host must still load it and call it. Rebuilt 2026-12-02
//! against the WIT with `surface-info.computers` (T-tekg): changing that
//! record was decided, and plugins built before it need rebuilding. Rebuilt
//! again that day when `style` gained `line-clamp` (T-xob0), likewise, and
//! on 2026-12-04 when `surface-info` gained `listed` (`.embedded` panels),
//! and on 2026-12-08 when `thread-info` gained `unread-from` and `list-spec`
//! `report-seen` (the unread divider, #559). Rebuilt 2026-12-14 against the
//! WIT before `provider-facts` (#683) with a `providers` method, so a reader
//! of `providers` and `models` built before the new facts is checked too.
use hal_sdk::*;

#[derive(Default)]
struct Probe {
    events: u32,
}

impl Plugin for Probe {
    fn manifest(&self) -> Manifest {
        manifest("test.compat-probe", "Compat probe").build()
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        div()
    }

    fn on_host_event(&mut self, event: HostEvent) {
        let _ = event;
        self.events += 1;
    }

    fn call(&mut self, method: &str, args: Vec<String>, _caller: &Caller) -> Result<String, String> {
        match method {
            "events" => Ok(self.events.to_string()),
            "threads" => Ok(format!(
                "{} {} {:?}",
                host::projects().len(),
                host::threads().len(),
                host::active_thread()
            )),
            "providers" => Ok(format!("{} {}", host::providers().len(), host::models().len())),
            "thread" => {
                let id = args.first().cloned().unwrap_or_default();
                let info = host::thread(&id).map(|t| t.cwd);
                let items = host::thread_items(&id).len();
                Ok(format!("{info:?} {items}"))
            }
            _ => Err(format!("no method {method}")),
        }
    }
}

export_plugin!(Probe);
