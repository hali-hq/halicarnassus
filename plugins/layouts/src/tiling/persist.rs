//! Saving and loading the tree.

use super::*;

impl Persist for Tile {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        match self {
            Tile::Pane(p) => {
                map.insert("pane".into(), p.id.to_json());
                map.insert("show".into(), p.show.to_json());
                if !p.back.is_empty() {
                    map.insert("back".into(), p.back.to_json());
                }
                if !p.forward.is_empty() {
                    map.insert("forward".into(), p.forward.to_json());
                }
                if let Some(name) = &p.name {
                    name.save(&mut map);
                }
                if !p.tabs.is_empty() {
                    let tabs = p.tabs.iter().map(|t| {
                        let mut tab = std::collections::BTreeMap::new();
                        tab.insert("show".into(), t.show.to_json());
                        if !t.back.is_empty() {
                            tab.insert("back".into(), t.back.to_json());
                        }
                        if !t.forward.is_empty() {
                            tab.insert("forward".into(), t.forward.to_json());
                        }
                        if let Some(name) = &t.name {
                            name.save(&mut tab);
                        }
                        Value::Object(tab)
                    });
                    map.insert("tabs".into(), Value::Array(tabs.collect()));
                    map.insert("tab".into(), p.at.to_json());
                }
            }
            Tile::Split { id, axis, sizes, children } => {
                map.insert("split".into(), id.to_json());
                let axis = if *axis == Axis::Horizontal { "horizontal" } else { "vertical" };
                map.insert("axis".into(), Value::String(axis.into()));
                map.insert("sizes".into(), sizes.to_json());
                map.insert("children".into(), children.to_json());
            }
        }
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        if let Some(id) = value.get("pane").and_then(u32::from_json) {
            let show = match (
                value.get("show").and_then(String::from_json),
                value.get("panel").and_then(String::from_json),
                value.get("conversation"),
            ) {
                (Some(show), _, _) => show,
                // Saved before panes held references.
                (None, Some(panel), _) => format!("panel:{panel}"),
                (None, None, Some(thread)) => {
                    format!("thread:{}", Option::<String>::from_json(thread)?.unwrap_or_default())
                }
                (None, None, None) => return None,
            };
            let show = upgraded(show);
            let history = |v: &Value, key: &str| {
                let saved = v.get(key).and_then(Vec::<String>::from_json).unwrap_or_default();
                saved.into_iter().map(upgraded).collect()
            };
            // Named since tabs can be renamed.
            let name = TabName::load;
            // Its other tabs (saved since panes have tabs).
            let tabs: Vec<Tab> = value
                .get("tabs")
                .and_then(Value::as_array)
                .map(|tabs| {
                    tabs.iter()
                        .filter_map(|t| {
                            let show = upgraded(t.get("show").and_then(String::from_json)?);
                            Some(Tab {
                                show,
                                back: history(t, "back"),
                                forward: history(t, "forward"),
                                name: name(t),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let at = value.get("tab").and_then(usize::from_json).unwrap_or(0).min(tabs.len());
            return Some(Tile::Pane(Pane {
                id,
                show,
                back: history(value, "back"),
                forward: history(value, "forward"),
                name: name(value),
                tabs,
                at,
            }));
        }
        let id = value.get("split").and_then(u32::from_json)?;
        let axis = match value.get("axis")?.as_str()? {
            "horizontal" => Axis::Horizontal,
            "vertical" => Axis::Vertical,
            _ => return None,
        };
        let saved = value.get("children")?.as_array()?;
        let saved_sizes = value
            .get("sizes")
            .and_then(Vec::<f32>::from_json)
            .filter(|s| s.len() == saved.len())
            .unwrap_or_default();
        // A tile this build can't read (hand-edited, or from a newer one) is
        // left out; its siblings, and the rest of the tree, stay.
        let mut children = Vec::with_capacity(saved.len());
        let mut sizes = Vec::with_capacity(saved.len());
        for (ix, child) in saved.iter().enumerate() {
            if let Some(tile) = Tile::from_json(child) {
                children.push(tile);
                sizes.extend(saved_sizes.get(ix));
            }
        }
        if children.is_empty() {
            return None;
        }
        let sizes = if sizes.len() == children.len() {
            normalized(&sizes)
        } else {
            vec![1. / children.len() as f32; children.len()]
        };
        let mut tile = Tile::Split { id, axis, sizes, children };
        tile.simplify();
        Some(tile)
    }
}

/// A saved reference to something this build shows another way.
fn upgraded(show: String) -> String {
    if show == OLD_TERMINAL_PANEL {
        TERMINAL.to_owned()
    } else if show.starts_with(OLD_TASKS_PANELS) {
        ISSUES.to_owned()
    } else {
        show
    }
}

impl TabName {
    /// Into a tab's (or pane's) saved map: `name`, and `named`, the
    /// reference it names.
    fn save(&self, map: &mut std::collections::BTreeMap<String, Value>) {
        map.insert("name".into(), self.text.to_json());
        map.insert("named".into(), self.of.to_json());
    }

    fn load(value: &Value) -> Option<TabName> {
        Some(TabName {
            text: value.get("name").and_then(String::from_json)?,
            of: value.get("named").and_then(String::from_json)?,
        })
    }
}

impl Persist for Anchor {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        map.insert("neighbour".into(), self.neighbour.to_json());
        let axis = if self.axis == Axis::Horizontal { "horizontal" } else { "vertical" };
        map.insert("axis".into(), Value::String(axis.into()));
        map.insert("before".into(), self.before.to_json());
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let neighbour = value.get("neighbour").and_then(u32::from_json)?;
        let axis = match value.get("axis")?.as_str()? {
            "horizontal" => Axis::Horizontal,
            "vertical" => Axis::Vertical,
            _ => return None,
        };
        let before = value.get("before").and_then(bool::from_json)?;
        Some(Anchor { neighbour, axis, before })
    }
}

impl Persist for MinimisedPane {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        map.insert("pane".into(), Tile::Pane(self.pane.clone()).to_json());
        if let Some(anchor) = self.anchor {
            map.insert("anchor".into(), anchor.to_json());
        }
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let Tile::Pane(pane) = Tile::from_json(value.get("pane")?)? else {
            return None;
        };
        if pane.holds_sidebar() {
            return None;
        }
        let anchor = value.get("anchor").and_then(Anchor::from_json);
        Some(MinimisedPane { pane, before: None, after: None, anchor })
    }
}

impl Persist for Tiling {
    fn to_json(&self) -> Value {
        let mut map = std::collections::BTreeMap::new();
        map.insert("root".into(), self.root.to_json());
        map.insert("focused".into(), self.focused.to_json());
        map.insert("recent".into(), self.recent.to_json());
        map.insert("sidebar_share".into(), self.sidebar_share.to_json());
        if self.focus_mode {
            map.insert("focus_mode".into(), true.to_json());
        }
        if !self.kept.is_empty() {
            map.insert("kept".into(), self.kept.to_json());
        }
        if !self.minimised.is_empty() {
            map.insert("minimised".into(), self.minimised.to_json());
        }
        // Kept so a closed pane's id isn't given to a new one after a restart:
        // plugins key a pane's state by its slot (`pane-<id>`).
        map.insert("next_id".into(), self.next_id.to_json());
        Value::Object(map)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let root = Tile::from_json(value.get("root")?)?;
        // Ids must be unique; a hand-edited or corrupt tree falls back to the default.
        let mut ids = Vec::new();
        root.pane_ids(&mut ids);
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() != count {
            return None;
        }
        let mut seen: BTreeSet<u32> = ids.into_iter().collect();
        let minimised: Vec<MinimisedPane> = value
            .get("minimised")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(MinimisedPane::from_json)
                    .filter(|m| seen.insert(m.pane.id))
                    .collect()
            })
            .unwrap_or_default();
        let max_id = minimised.iter().map(|m| m.pane.id).fold(root.max_id(), u32::max);
        let focused = value.get("focused").and_then(u32::from_json).unwrap_or(0);
        Some(Tiling {
            next_id: value.get("next_id").and_then(u32::from_json).unwrap_or(0).max(max_id + 1),
            // The workspace sets it (`rebase`); trees from before workspaces start at 0.
            base: 0,
            project: None,
            focused,
            recent: value
                .get("recent")
                .and_then(Vec::<u32>::from_json)
                .unwrap_or_else(|| vec![focused]),
            root,
            menu: None,
            tab_menu: None,
            tab_list: None,
            confirm_close: None,
            unsaved: None,
            query: None,
            pick_scope: None,
            pick_typed: scopes::TypedTab::default(),
            pick_device: None,
            picked: 0,
            awaiting_thread: None,
            split_for_thread: None,
            ghost: None,
            ghost_shows: String::new(),
            incoming: None,
            moving: None,
            stepped: None,
            sidebar_share: value.get("sidebar_share").and_then(f32::from_json),
            focus_mode: value.get("focus_mode").and_then(bool::from_json).unwrap_or(false),
            kept: value.get("kept").and_then(BTreeSet::from_json).unwrap_or_default(),
            minimised,
            added: None,
            resize: None,
            elsewhere: Vec::new(),
            history: History::default(),
            drag: None,
            ref_hover: None,
        })
    }
}
