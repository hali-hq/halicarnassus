use std::collections::{BTreeMap, HashMap, HashSet};

fn get_then_insert(m: &mut HashMap<String, u32>, k: String) {
    if m.get(&k).is_none() {
        m.insert(k, 1); // lint
    }
}

fn contains_then_remove(m: &mut BTreeMap<u32, u32>, k: u32) -> Option<u32> {
    if m.contains_key(&k) {
        return m.remove(&k); // lint
    }
    None
}

fn later_statement(s: &mut HashSet<String>, k: &str) {
    let seen = s.contains(k);
    println!("{seen}");
    s.remove(k); // lint
}

// clippy's map_entry and set_contains_or_insert cover these: not ours.
fn left_to_clippy(m: &mut HashMap<u32, u32>, s: &mut HashSet<u32>, k: u32) {
    if !m.contains_key(&k) {
        m.insert(k, 1);
    }
    if !s.contains(&k) {
        s.insert(k);
    }
}

// A hit costs no allocation this way; `entry` would make the String every time.
fn borrowed_lookup(m: &mut HashMap<String, Vec<u32>>, k: &str) {
    if let Some(v) = m.get_mut(k) {
        v.push(1);
    } else {
        m.insert(k.to_owned(), vec![1]);
    }
}

struct Cache {
    map: HashMap<u32, String>,
}

impl Cache {
    fn compute(&self, k: u32) -> String {
        k.to_string()
    }

    // `self.compute` needs all of `self` while `entry` would hold `self.map`.
    fn get(&mut self, k: u32) -> String {
        if let Some(v) = self.map.get(&k) {
            return v.clone();
        }
        let v = self.compute(k);
        self.map.insert(k, v.clone());
        v
    }
}

// Emptied out, then dropped.
fn take(m: &mut HashMap<u32, Vec<u32>>, k: u32) -> Option<u32> {
    let v = m.get_mut(&k)?;
    let out = v.pop();
    if v.is_empty() {
        m.remove(&k);
    }
    out
}

fn other_key(m: &mut HashMap<u32, u32>, a: u32, b: u32) {
    if m.get(&a).is_none() {
        m.insert(b, 1);
    }
}

fn changed_between(m: &mut HashMap<u32, u32>, k: u32) {
    if m.get(&k).is_none() {
        m.clear();
        m.insert(k, 1);
    }
}

fn vec_is_not_a_map(v: &mut Vec<u32>, k: u32) {
    if !v.contains(&k) {
        v.insert(0, k);
    }
}

fn main() {
    let mut m = HashMap::new();
    get_then_insert(&mut m, String::new());
    contains_then_remove(&mut BTreeMap::new(), 1);
    later_statement(&mut HashSet::new(), "x");
    left_to_clippy(&mut HashMap::new(), &mut HashSet::new(), 1);
    borrowed_lookup(&mut HashMap::new(), "x");
    Cache { map: HashMap::new() }.get(1);
    take(&mut HashMap::new(), 1);
    other_key(&mut HashMap::new(), 1, 2);
    changed_between(&mut HashMap::new(), 1);
    vec_is_not_a_map(&mut Vec::new(), 1);
}
