//! Listing folders in a worker, off the app's main thread.
//!
//! A pane lists its root and every expanded folder with `read_folder`,
//! which stats each entry and asks git what it ignores. In a big folder
//! that's tens of milliseconds (40 ms to open a folder of 5,000 files), and
//! every expand, collapse and change lists the whole tree again. So when
//! reading files is allowed, the pane posts [`request`] to the [`Lister`]
//! worker, which runs the same [`list_dir`] and sends the tree back as
//! lines ([`encode`]); the pane only reads the names back ([`Answer`]).

use std::collections::BTreeSet;

use hal_sdk::{Worker, json::Value, worker};

use crate::{Dir, folder_gone, list_dir};

/// The worker's name.
pub const WORKER: &str = "list";

/// What a pane asks for: its tree under `root`, with these folders
/// expanded. `seq` tells its answer from older ones.
pub fn request(
    pane: &str,
    seq: u64,
    root: &str,
    expanded: &BTreeSet<String>,
    show_ignored: bool,
) -> String {
    let expanded = expanded.iter().map(|p| Value::String(p.clone())).collect();
    Value::Object(
        [
            ("pane", Value::String(pane.to_owned())),
            ("seq", Value::String(seq.to_string())),
            ("root", Value::String(root.to_owned())),
            ("expanded", Value::Array(expanded)),
            ("show-ignored", Value::Bool(show_ignored)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect(),
    )
    .to_string()
}

/// The worker: one listing per message.
#[derive(Default)]
pub struct Lister;

impl Worker for Lister {
    fn message(&mut self, _name: &str, message: String) {
        let Some(request) = Value::parse(&message) else { return };
        let field = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
        let (pane, seq, root) = (field("pane"), field("seq"), field("root"));
        let expanded: BTreeSet<String> = request
            .get("expanded")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect();
        let show_ignored = request.get("show-ignored").and_then(Value::as_bool).unwrap_or_default();
        let mut out = format!("{pane}\t{seq}\t{root}\n");
        match list_dir(root, "", &expanded, show_ignored) {
            Ok(tree) => encode(&tree, 0, &mut out),
            // Removed (a worktree cleaned up), or unreadable.
            Err(_) => out.push_str(if folder_gone(root) { "G\n" } else { "E\n" }),
        }
        worker::emit(&out);
    }
}

/// One line per entry, depth first: kind (`d` folder, `f` file), `i` if
/// git ignores it else `-`, its depth, a tab and its name.
fn encode(dir: &Dir, depth: usize, out: &mut String) {
    for (name, sub) in &dir.dirs {
        line(out, 'd', dir.ignored.contains(name), depth, name);
        encode(sub, depth + 1, out);
    }
    for name in &dir.files {
        line(out, 'f', dir.ignored.contains(name), depth, name);
    }
}

fn line(out: &mut String, kind: char, ignored: bool, depth: usize, name: &str) {
    out.push(kind);
    out.push(if ignored { 'i' } else { '-' });
    out.push_str(&depth.to_string());
    out.push('\t');
    out.push_str(&escape(name));
    out.push('\n');
}

/// Names may hold a newline or a backslash (rarely): escape both.
fn escape(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains(['\\', '\n']) {
        name.replace('\\', "\\\\").replace('\n', "\\n").into()
    } else {
        name.into()
    }
}

fn unescape(name: &str) -> String {
    if !name.contains('\\') {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, true) => match chars.next() {
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            },
            (c, false) => out.push(c),
        }
    }
    out
}

/// What the worker sent back.
pub struct Answer {
    pub pane: String,
    pub seq: u64,
    pub root: String,
    pub listed: Listed,
}

pub enum Listed {
    Tree(Dir),
    /// The root couldn't be listed.
    Failed,
    /// The root is gone from its parent folder.
    Gone,
}

impl Answer {
    pub fn parse(text: &str) -> Option<Answer> {
        let (head, body) = text.split_once('\n')?;
        let mut fields = head.splitn(3, '\t');
        let pane = fields.next()?.to_owned();
        let seq = fields.next()?.parse().ok()?;
        let root = fields.next()?.to_owned();
        let listed = match body.as_bytes().first() {
            Some(b'G') => Listed::Gone,
            Some(b'E') => Listed::Failed,
            _ => Listed::Tree(decode(body)?),
        };
        Some(Answer { pane, seq, root, listed })
    }
}

/// The tree [`encode`] wrote.
fn decode(body: &str) -> Option<Dir> {
    // The folders being filled, root first; each line's depth says how
    // many of them it's inside.
    let mut stack: Vec<(String, Dir)> = vec![(String::new(), Dir::default())];
    // Not `lines()`: it would take the `\r` off a name that ends in one
    // (macOS's `Icon\r`, in every folder with a custom icon).
    for line in body.split('\n').filter(|l| !l.is_empty()) {
        let bytes = line.as_bytes();
        let (kind, ignored) = (*bytes.first()?, *bytes.get(1)? == b'i');
        let (depth, name) = line.get(2..)?.split_once('\t')?;
        let depth: usize = depth.parse().ok()?;
        while stack.len() > depth + 1 {
            let (name, dir) = stack.pop()?;
            stack.last_mut()?.1.dirs.push((name, dir));
        }
        let name = unescape(name);
        let parent = &mut stack.last_mut()?.1;
        if ignored {
            parent.ignored.insert(name.clone());
        }
        match kind {
            b'd' => stack.push((name, Dir::default())),
            _ => parent.files.push(name),
        }
    }
    while stack.len() > 1 {
        let (name, dir) = stack.pop()?;
        stack.last_mut()?.1.dirs.push((name, dir));
    }
    stack.pop().map(|(_, dir)| dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Dir {
        Dir { files: names.iter().map(|&n| n.to_owned()).collect(), ..Dir::default() }
    }

    fn tree() -> Dir {
        Dir {
            dirs: vec![
                ("src".into(), files(&["Icon\r", "lib.rs", "odd\nname\\x"])),
                ("target".into(), files(&["build.log"])),
                ("empty".into(), Dir::default()),
            ],
            files: vec!["Cargo.toml".into(), "debug.log".into()],
            ignored: ["target".to_owned(), "debug.log".to_owned()].into(),
        }
    }

    #[test]
    fn a_tree_goes_through_as_it_was() {
        let mut out = "files:p\t7\t/r\n".to_owned();
        encode(&tree(), 0, &mut out);
        let answer = Answer::parse(&out).unwrap();
        assert_eq!((answer.pane.as_str(), answer.seq, answer.root.as_str()), ("files:p", 7, "/r"));
        let Listed::Tree(back) = answer.listed else { panic!("not a tree") };
        assert!(back == tree());
    }

    #[test]
    fn a_big_folder_beside_a_closed_one_keeps_every_file() {
        let k5 = Dir { files: (1..=5000).map(|i| format!("f{i}.txt")).collect(), ..Dir::default() };
        let fbig = Dir {
            dirs: vec![("k20".into(), Dir::default()), ("k5".into(), k5)],
            ..files(&[".gitignore"])
        };
        let root = Dir {
            dirs: vec![("fbig".into(), fbig), ("other".into(), Dir::default())],
            ..Dir::default()
        };
        let mut out = "p\t1\t/tmp\n".to_owned();
        encode(&root, 0, &mut out);
        let Listed::Tree(back) = Answer::parse(&out).unwrap().listed else { panic!() };
        assert_eq!(back.dirs[0].1.dirs[1].1.files.len(), 5000);
        assert!(back == root);
    }

    #[test]
    fn failures_and_gone_folders_say_so() {
        let failed = Answer::parse("p\t1\t/r\nE\n").unwrap();
        assert!(matches!(failed.listed, Listed::Failed));
        let gone = Answer::parse("p\t2\t/r\nG\n").unwrap();
        assert!(matches!(gone.listed, Listed::Gone));
    }
}
