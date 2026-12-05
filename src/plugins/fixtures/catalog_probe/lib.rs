//! Fixture for tests of which build may publish a plugin's catalog.
use hal_sdk::*;

#[derive(Default)]
struct CatalogProbe;

impl Plugin for CatalogProbe {
    fn manifest(&self) -> Manifest {
        manifest("test.catalog-probe", "Catalog probe").build()
    }

    fn render(&mut self, _view: &ViewInfo) -> El {
        div()
    }

    fn init(&mut self, _previous: Option<String>) {
        host::publish_catalog(&[CatalogEntry {
            reference: "x:new".into(),
            title: "Built-in launcher".into(),
            icon: None,
            detail: None,
            busy: false,
            status: None,
            keywords: Vec::new(),
            resolves_in_place: true,
        }]);
    }
}

export_plugin!(CatalogProbe);
