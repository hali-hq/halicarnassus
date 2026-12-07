//! `ByNode`: what the host keeps for a plugin's node or widget, keyed by
//! the plugin's id and then the node's. Views look these up while they
//! draw, on every frame, so the lookups take two `&str`s; a map keyed by a
//! `(String, String)` would need a new key, two allocations, for each one.

use std::collections::HashMap;

pub struct ByNode<V>(HashMap<String, HashMap<String, V>>);

impl<V> Default for ByNode<V> {
    fn default() -> Self {
        ByNode(HashMap::new())
    }
}

impl<V> ByNode<V> {
    pub fn get(&self, plugin: &str, id: &str) -> Option<&V> {
        self.0.get(plugin)?.get(id)
    }

    pub fn get_mut(&mut self, plugin: &str, id: &str) -> Option<&mut V> {
        self.0.get_mut(plugin)?.get_mut(id)
    }

    pub fn insert(&mut self, plugin: &str, id: String, value: V) {
        match self.0.get_mut(plugin) {
            Some(ids) => {
                ids.insert(id, value);
            }
            None => {
                self.0.insert(plugin.to_owned(), HashMap::from([(id, value)]));
            }
        }
    }

    pub fn take(&mut self, plugin: &str, id: &str) -> Option<V> {
        let ids = self.0.get_mut(plugin)?;
        let value = ids.remove(id);
        if ids.is_empty() {
            self.0.remove(plugin);
        }
        value
    }

    /// Keep `value` for the node, or forget what was kept (`None`).
    pub fn set(&mut self, plugin: &str, id: String, value: Option<V>) {
        match value {
            Some(value) => self.insert(plugin, id, value),
            None => {
                self.take(plugin, &id);
            }
        }
    }

    /// What's kept for `plugin`'s nodes.
    #[cfg(any(target_os = "macos", test))]
    pub fn of(&self, plugin: &str) -> impl Iterator<Item = (&String, &V)> {
        self.0.get(plugin).into_iter().flatten()
    }

    /// Keep only `plugin`'s nodes whose id `keep` says.
    pub fn retain_of(&mut self, plugin: &str, mut keep: impl FnMut(&str) -> bool) {
        let Some(ids) = self.0.get_mut(plugin) else { return };
        ids.retain(|id, _| keep(id));
        if ids.is_empty() {
            self.0.remove(plugin);
        }
    }

    /// Everything kept: (plugin, node id, value).
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String, &V)> {
        self.0
            .iter()
            .flat_map(|(plugin, ids)| ids.iter().map(move |(id, value)| (plugin, id, value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_per_node_goes_with_its_last_node() {
        let mut kept = ByNode::default();
        kept.set("hal.sidebar", "rows".into(), Some(3));
        kept.set("hal.sidebar", "footer".into(), Some(4));
        assert_eq!(kept.get("hal.sidebar", "rows"), Some(&3));
        assert_eq!(kept.get("hal.files", "rows"), None);
        assert_eq!(kept.take("hal.sidebar", "rows"), Some(3));
        kept.retain_of("hal.sidebar", |id| id != "footer");
        assert_eq!(kept.get("hal.sidebar", "footer"), None);
        assert_eq!(kept.iter().count(), 0, "its last node gone, the plugin goes");
        kept.set("hal.sidebar", "footer".into(), Some(4));
        assert_eq!(kept.of("hal.sidebar").count(), 1);
        kept.set("hal.sidebar", "footer".into(), None);
        assert!(kept.0.is_empty(), "a plugin with nothing kept is forgotten");
        kept.insert("hal.files", "a".into(), 1);
        assert_eq!(
            kept.iter().map(|(p, id, v)| (p.as_str(), id.as_str(), *v)).collect::<Vec<_>>(),
            [("hal.files", "a", 1)]
        );
    }
}
