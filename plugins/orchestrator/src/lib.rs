//! Orchestrator: roles for work bigger than one thread (a coordinator with
//! builder and reviewer threads, `docs/agents/coordination.md`).
//!
//! A role has a prompt and an ordered list of models, each on an account
//! with an effort ([`store`]). `hal thread new --role <id>` asks this
//! plugin which one a new thread gets ([`resolve`]): the first that can be
//! used and has allowance above the floor, with the reason. The host then
//! records the thread here. The user edits the roles in Settings → Roles
//! ([`ui`]); `hal call orchestrator …` reads them ([`cli`]).

mod cli;
mod prompts;
mod resolve;
mod store;
mod ui;

use hal_sdk::{
    accounts::Accounts,
    allowance::{self, Emitted},
    models::Providers,
    *,
};
use resolve::World;
use store::Roles;

const ID: &str = "hal.orchestrator";
/// The Settings section's panel.
const SETTINGS: &str = "roles";

#[derive(Default)]
pub struct Orchestrator {
    roles: Roles,
    ui: ui::Ui,
}

impl Orchestrator {
    /// What the app knows now. Shipped roles get their default models the
    /// first time the catalog has them.
    fn world(&mut self) -> World {
        let sources = channels::published(allowance::CHANNEL, None)
            .into_iter()
            .filter_map(|v| Emitted::decode(&v.plugin, &v.key, &v.value))
            .map(|e| e.source)
            .collect();
        let world = World {
            models: host::models(),
            providers: Providers::load(),
            accounts: Accounts::load_all(),
            sources,
            now: host::now(),
        };
        if resolve::fill_defaults(&mut self.roles, &world) {
            store::save(&self.roles);
        }
        world
    }
}

impl Plugin for Orchestrator {
    fn manifest(&self) -> Manifest {
        manifest(ID, "Orchestrator")
            .description(
                "Roles for coordinated work: which model each role runs on, by allowance, and \
                 its prompt",
            )
            .settings(SETTINGS, "Roles", "bot")
            .setting(
                "roles",
                "Roles",
                "orchestrator orchestrate coordinator builder reviewer challenger worker role \
                 subthread agents",
            )
            .setting("models", "Models of a role", "model order fallback account effort allowance")
            .setting(
                "floor",
                "Skip a model at or under",
                "floor threshold allowance left low quota limit",
            )
            .setting("prompt", "Role prompt", "prompt instructions system reset default")
            .build()
    }

    fn init(&mut self, _previous: Option<String>) {
        self.roles = store::load();
        self.world();
    }

    fn render(&mut self, view: &ViewInfo) -> El {
        if view.surface != SETTINGS {
            return div();
        }
        interests::subscribe_view(
            view.id,
            &[
                interests::Interest::all(interests::Topic::Models),
                interests::Interest::channels([allowance::CHANNEL, hal_sdk::accounts::CHANNEL]),
            ],
        );
        let world = self.world();
        ui::render(self, &world, view)
    }

    fn handle(&mut self, _view: Option<&ViewInfo>, event: UiEvent) {
        ui::handle(self, event);
    }

    fn call(
        &mut self,
        method: &str,
        args: Vec<String>,
        _caller: &Caller,
    ) -> Result<String, String> {
        cli::call(self, method, &args)
    }
}

export_plugin!(Orchestrator);
