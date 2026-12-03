//! The list's rows: the changed files as git lists them, grouped under a
//! heading per folder, or as a tree of folders that fold.
//!
//! The tree is laid out as a file explorer does: at each level the folders
//! (by name) and then the files (by name). A folder with no files of its own
//! and one folder in it shares that folder's row ("about/src"), so chains of
//! folders don't each take a row.

use std::collections::{BTreeMap, HashSet};

/// How the list is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Layout {
    /// In git's order, each file with its folder.
    Flat,
    /// A heading per folder, its files under it.
    Grouped,
    /// Folders in folders, each of which can fold.
    Tree,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    /// A folder's heading (grouped): the folder ("" for the top) and how
    /// many files it has.
    Heading { dir: String, files: usize },
    /// A folder in the tree.
    Folder(Folder),
    /// File `ix` (in the scan), `depth` folders into the tree (0 otherwise).
    File { ix: usize, depth: usize },
}

/// A folder's row in the tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Folder {
    /// From the top: what folding goes by.
    pub path: String,
    /// The name it shows: more than one folder's when a chain shares the row.
    pub label: String,
    /// How many folders it's in.
    pub depth: usize,
    /// How many files are under it, however deep.
    pub files: usize,
    pub open: bool,
}

impl Row {
    /// The tree folder's path, for a folder row.
    pub fn folder(&self) -> Option<&str> {
        match self {
            Row::Folder(folder) => Some(&folder.path),
            _ => None,
        }
    }

    /// How deep the row is in the tree.
    pub fn depth(&self) -> usize {
        match self {
            Row::Heading { .. } => 0,
            Row::Folder(Folder { depth, .. }) | Row::File { depth, .. } => *depth,
        }
    }
}

/// The rows shown for files at `paths` (from the checkout's top): every
/// file, except those in folders in `collapsed` (paths of tree folders).
pub fn rows(paths: &[&str], layout: Layout, collapsed: &HashSet<String>) -> Vec<Row> {
    match layout {
        Layout::Flat => (0..paths.len()).map(|ix| Row::File { ix, depth: 0 }).collect(),
        Layout::Grouped => {
            let mut rows = Vec::with_capacity(paths.len() * 2);
            let order = grouped_order(paths);
            for (at, &ix) in order.iter().enumerate() {
                let dir = folder_of(paths[ix]);
                if at == 0 || folder_of(paths[order[at - 1]]) != dir {
                    let files = order[at..].iter().take_while(|&&i| folder_of(paths[i]) == dir);
                    rows.push(Row::Heading { dir: dir.to_owned(), files: files.count() });
                }
                rows.push(Row::File { ix, depth: 0 });
            }
            rows
        }
        Layout::Tree => {
            let mut rows = Vec::with_capacity(paths.len() * 2);
            flatten(&tree(paths), "", 0, collapsed, &mut rows);
            rows
        }
    }
}

/// The files' indices in the order the list shows them, folded or not.
pub fn order(paths: &[&str], layout: Layout) -> Vec<usize> {
    match layout {
        Layout::Flat => (0..paths.len()).collect(),
        Layout::Grouped => grouped_order(paths),
        Layout::Tree => rows(paths, layout, &HashSet::new())
            .into_iter()
            .filter_map(|row| match row {
                Row::File { ix, .. } => Some(ix),
                _ => None,
            })
            .collect(),
    }
}

/// Whether `folder` (a tree folder's path) holds `path`, however deep.
pub fn holds(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// By folder, then by name.
fn grouped_order(paths: &[&str]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..paths.len()).collect();
    order.sort_by_key(|&ix| paths[ix].rsplit_once('/').unwrap_or(("", paths[ix])));
    order
}

/// "src/ui" for "src/ui/view.rs"; "" at the top.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// A folder of the tree, before it's laid out.
#[derive(Default)]
struct Dir<'a> {
    dirs: BTreeMap<&'a str, Dir<'a>>,
    /// Its own files: (name, index).
    files: Vec<(&'a str, usize)>,
    /// Files under it, however deep.
    count: usize,
}

fn tree<'a>(paths: &[&'a str]) -> Dir<'a> {
    let mut root = Dir::default();
    for (ix, path) in paths.iter().enumerate() {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut at = &mut root;
        at.count += 1;
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            at = at.dirs.entry(part).or_default();
            at.count += 1;
        }
        at.files.push((name, ix));
    }
    root
}

/// `dir`'s rows (its path is `prefix`), `depth` folders in; folders in
/// `collapsed` show without what's in them.
fn flatten(
    dir: &Dir<'_>,
    prefix: &str,
    depth: usize,
    collapsed: &HashSet<String>,
    out: &mut Vec<Row>,
) {
    for (name, sub) in &dir.dirs {
        let mut path = join(prefix, name);
        let mut label = (*name).to_owned();
        let mut sub = sub;
        // A chain of folders with nothing else in them shares one row.
        while sub.files.is_empty()
            && sub.dirs.len() == 1
            && let Some((next, deeper)) = sub.dirs.iter().next()
        {
            path = join(&path, next);
            label = join(&label, next);
            sub = deeper;
        }
        let open = !collapsed.contains(&path);
        out.push(Row::Folder(Folder { path: path.clone(), label, depth, files: sub.count, open }));
        if open {
            flatten(sub, &path, depth + 1, collapsed, out);
        }
    }
    let mut files = dir.files.clone();
    files.sort_unstable();
    out.extend(files.into_iter().map(|(_, ix)| Row::File { ix, depth }));
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: [&str; 7] = [
        "README.md",
        "plugins/Cargo.toml",
        "plugins/about/src/lib.rs",
        "docs/history/today.md",
        "plugins/about/Cargo.toml",
        "plugins/sdk/wit/hal.wit",
        "plugins/sdk/src/lib.rs",
    ];

    /// The rows as text: "  name" per depth, folders ending in "/".
    fn sketch(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Heading { dir, files } => format!("# {dir} ({files})"),
                Row::Folder(Folder { label, depth, files, open, .. }) => {
                    let mark = if *open { "" } else { " +" };
                    format!("{}{label}/ ({files}){mark}", "  ".repeat(*depth))
                }
                Row::File { ix, depth } => format!("{}{}", "  ".repeat(*depth), PATHS[*ix]),
            })
            .collect()
    }

    #[test]
    fn the_tree_puts_folders_first_and_shares_rows_along_chains() {
        let rows = rows(&PATHS, Layout::Tree, &HashSet::new());
        assert_eq!(
            sketch(&rows),
            [
                "docs/history/ (1)",
                "  docs/history/today.md",
                "plugins/ (5)",
                "  about/ (2)",
                "    src/ (1)",
                "      plugins/about/src/lib.rs",
                "    plugins/about/Cargo.toml",
                "  sdk/ (2)",
                "    src/ (1)",
                "      plugins/sdk/src/lib.rs",
                "    wit/ (1)",
                "      plugins/sdk/wit/hal.wit",
                "  plugins/Cargo.toml",
                "README.md",
            ]
        );
        assert_eq!(rows[0].folder(), Some("docs/history"));
        assert_eq!(rows[4].folder(), Some("plugins/about/src"));
    }

    #[test]
    fn a_folded_folder_hides_what_is_in_it_but_not_from_the_order() {
        let collapsed = HashSet::from(["plugins/about".to_owned(), "docs/history".to_owned()]);
        let rows = rows(&PATHS, Layout::Tree, &collapsed);
        assert_eq!(
            sketch(&rows),
            [
                "docs/history/ (1) +",
                "plugins/ (5)",
                "  about/ (2) +",
                "  sdk/ (2)",
                "    src/ (1)",
                "      plugins/sdk/src/lib.rs",
                "    wit/ (1)",
                "      plugins/sdk/wit/hal.wit",
                "  plugins/Cargo.toml",
                "README.md",
            ]
        );
        assert_eq!(order(&PATHS, Layout::Tree), [3, 2, 4, 6, 5, 1, 0]);
    }

    #[test]
    fn grouped_rows_have_a_heading_per_folder() {
        let rows = rows(&PATHS, Layout::Grouped, &HashSet::new());
        assert_eq!(
            sketch(&rows),
            [
                "#  (1)",
                "README.md",
                "# docs/history (1)",
                "docs/history/today.md",
                "# plugins (1)",
                "plugins/Cargo.toml",
                "# plugins/about (1)",
                "plugins/about/Cargo.toml",
                "# plugins/about/src (1)",
                "plugins/about/src/lib.rs",
                "# plugins/sdk/src (1)",
                "plugins/sdk/src/lib.rs",
                "# plugins/sdk/wit (1)",
                "plugins/sdk/wit/hal.wit",
            ]
        );
    }

    #[test]
    fn holds_means_inside_not_a_prefix() {
        assert!(holds("plugins", "plugins/a/b.rs"));
        assert!(!holds("plugins", "plugins-old/b.rs"));
        assert!(!holds("plugins/a", "plugins/a"));
    }
}
