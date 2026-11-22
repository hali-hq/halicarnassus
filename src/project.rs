//! Per-project context for the composer: a file index for `@` mentions and
//! the CLI's slash commands for `/` completion, and which of them are skills.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, BorrowAppContext as _, Global};

use crate::{
    claude::{CommandInfo, session},
    thread::ModelCatalog,
};

const MAX_FILES: usize = 30_000;
const REINDEX_AFTER: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct ProjectInfo {
    /// Paths relative to the project root, `/`-separated.
    pub files: Arc<Vec<String>>,
    pub commands: Vec<CommandInfo>,
    /// The names of the commands that are skills.
    pub skills: Vec<String>,
    indexed_at: Option<Instant>,
    indexing: bool,
    probed: bool,
}

#[derive(Default)]
pub struct Projects(pub HashMap<PathBuf, ProjectInfo>);

impl Global for Projects {}

pub fn info<'a>(path: &Path, cx: &'a App) -> Option<&'a ProjectInfo> {
    cx.try_global::<Projects>()?.0.get(path)
}

/// Make sure the project has a (fresh enough) file index and a command list.
pub fn ensure(path: &Path, cx: &mut App) {
    // Decide from a read-only look first: mutating the global notifies its
    // observers (the chat views), so only touch it when there's work to start.
    let (needs_index, needs_probe) = match info(path, cx) {
        Some(info) => (
            !info.indexing
                && info
                    .indexed_at
                    .is_none_or(|at| at.elapsed() > REINDEX_AFTER),
            !info.probed,
        ),
        None => (true, true),
    };
    if !needs_index && !needs_probe {
        return;
    }
    let info = cx
        .default_global::<Projects>()
        .0
        .entry(path.to_owned())
        .or_default();
    if needs_index {
        info.indexing = true;
    }
    if needs_probe {
        info.probed = true;
    }

    if needs_index {
        let root = path.to_owned();
        let task = cx.background_spawn(async move { index_files(&root) });
        let root = path.to_owned();
        cx.spawn(async move |cx| {
            let files = task.await;
            cx.update(|cx| {
                cx.update_global::<Projects, _>(|projects, _| {
                    let info = projects.0.entry(root).or_default();
                    info.files = Arc::new(files);
                    info.indexed_at = Some(Instant::now());
                    info.indexing = false;
                });
                cx.refresh_windows();
            });
        })
        .detach();
    }

    if needs_probe {
        let root = path.to_owned();
        let task = cx.background_spawn(async move { session::probe(&root) });
        let root = path.to_owned();
        cx.spawn(async move |cx| {
            let Ok(init) = task.await else { return };
            cx.update(|cx| {
                cx.update_global::<Projects, _>(|projects, _| {
                    let info = projects.0.entry(root).or_default();
                    info.commands = init.commands;
                    // A live session's `system/init` may have said already,
                    // and knows its plugins' skills too.
                    if info.skills.is_empty() {
                        info.skills = init.skills;
                    }
                });
                if cx
                    .try_global::<ModelCatalog>()
                    .is_none_or(|c| c.models.is_empty())
                    && !init.models.is_empty()
                {
                    cx.set_global(ModelCatalog {
                        models: init.models,
                        cli_version: init.version,
                    });
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

/// The Claude config folder changed: models and slash commands (user skills
/// and commands live there) are read again on the next `ensure`.
pub fn forget_probes(cx: &mut App) {
    if let Some(projects) = cx.try_global::<Projects>()
        && projects.0.values().any(|p| p.probed)
    {
        cx.update_global::<Projects, _>(|projects, _| {
            for info in projects.0.values_mut() {
                info.probed = false;
            }
        });
    }
    cx.set_global(ModelCatalog::default());
}

/// Update the command list from a live session's `initialize` response.
pub fn set_commands(path: &Path, commands: Vec<CommandInfo>, cx: &mut App) {
    if commands.is_empty() {
        return;
    }
    let info = cx.default_global::<Projects>().0.entry(path.to_owned()).or_default();
    info.commands = commands;
    info.probed = true;
}

/// Update which commands are skills from a live session's `system/init`.
pub fn set_skills(path: &Path, skills: Vec<String>, cx: &mut App) {
    if skills.is_empty() || info(path, cx).is_some_and(|info| info.skills == skills) {
        return;
    }
    cx.default_global::<Projects>().0.entry(path.to_owned()).or_default().skills = skills;
}

/// The project's skills as commands, in the CLI's order. A skill the command
/// list doesn't have (yet) comes with only its name.
pub fn skill_commands(info: &ProjectInfo) -> Vec<CommandInfo> {
    info.skills
        .iter()
        .map(|name| {
            info.commands.iter().find(|c| &c.name == name).cloned().unwrap_or_else(|| CommandInfo {
                name: name.clone(),
                description: String::new(),
                argument_hint: String::new(),
            })
        })
        .collect()
}

fn index_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for entry in walker.flatten() {
        if files.len() >= MAX_FILES {
            break;
        }
        if entry.file_type().is_some_and(|t| t.is_file())
            && let Ok(rel) = entry.path().strip_prefix(root)
        {
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    files.sort();
    files
}

/// Fuzzy-match `query` against `candidate`; higher is better, `None` = no match.
/// Rewards contiguous runs, matches at word/path boundaries and in the file name.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let cand: Vec<char> = candidate.chars().collect();
    let lower: Vec<char> = candidate.to_lowercase().chars().collect();
    if lower.len() != cand.len() {
        return None;
    }
    let file_start = candidate.rfind('/').map_or(0, |i| candidate[..=i].chars().count());
    let mut score = 0;
    let mut ci = 0;
    let mut prev_match: Option<usize> = None;
    for qc in query.to_lowercase().chars() {
        let found = (ci..lower.len()).find(|&i| lower[i] == qc)?;
        let boundary = found == 0
            || matches!(cand[found - 1], '/' | '_' | '-' | '.' | ' ')
            || (cand[found].is_uppercase() && cand[found - 1].is_lowercase());
        score += 1;
        if prev_match == Some(found.wrapping_sub(1)) {
            score += 5;
        }
        if boundary {
            score += 4;
        }
        if found >= file_start {
            score += 2;
        }
        prev_match = Some(found);
        ci = found + 1;
    }
    // Prefer shorter paths when otherwise equal.
    Some(score * 100 - cand.len() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_prefers_file_name_and_contiguity() {
        let a = fuzzy_score("calc", "src/calc.py").unwrap();
        let b = fuzzy_score("calc", "src/c/a/l/c.txt").unwrap();
        assert!(a > b);
        assert!(fuzzy_score("xyz", "src/calc.py").is_none());
        assert!(fuzzy_score("thread", "src/thread.rs").unwrap() > fuzzy_score("thread", "src/ui/text_input_head.rs").unwrap_or(i32::MIN));
    }
}
