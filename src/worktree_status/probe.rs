//! Working out one linked worktree's merge status with `gix`, read-only:
//! nothing is written to the repository (merges stay in memory, see
//! [`open`]) and no `git` process runs. Slow (a status walk, maybe a tree
//! merge), so off the main thread.

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use gix::{ObjectId, bstr::ByteSlice as _};

use super::WorktreeStatus;

/// How far back along the default branch to look for a merge commit that
/// took a branch in, when nothing else says where the branch came from.
const MERGE_WALK: usize = 200;

/// What a worktree's working state was at a probe: the part that a change
/// to its own files, index or `HEAD` invalidates (the "dirty/head" tier).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadState {
    /// Files differ from `HEAD` (staged, unstaged, untracked, a dirty
    /// submodule).
    pub dirty: bool,
    /// The branch checked out.
    pub branch: String,
    /// Its tip; `None` before the first commit.
    pub head: Option<ObjectId>,
    /// When the index was last written, and its size: a cheap way to tell
    /// staging happened without walking the files again.
    pub index: Option<(SystemTime, u64)>,
    /// The repository's folder every worktree shares.
    pub common_dir: PathBuf,
}

/// The default branch's name and tip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    pub name: String,
    pub tip: ObjectId,
}

/// What Halicarnassus knows about how a worktree's branch came to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// The branch was made for the worktree, pointing at this commit.
    pub created_at: ObjectId,
}

/// Open the linked worktree at `root`, checked out on `branch`, for
/// probing. `None` unless `root` is still there and is exactly that: a
/// deleted worktree folder mustn't fall through to the checkout above it
/// (a worktree under `<main>/.hal/worktrees/` would find the main one).
///
/// Objects written through the repository (merge results) stay in memory.
pub fn open(root: &Path, branch: &str) -> Option<gix::Repository> {
    if !root.join(".git").is_file() {
        return None;
    }
    let checkout = crate::git::checkout(root)?;
    if checkout.root != root || !checkout.is_linked() || checkout.branch.as_deref() != Some(branch)
    {
        return None;
    }
    let repo = gix::open(root).ok()?.with_object_memory();
    let workdir = repo.workdir()?;
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    same(workdir, root).then_some(repo)
}

/// The branch checked out and its tip, without looking at any files.
pub fn head_ref(repo: &gix::Repository) -> Option<(String, Option<ObjectId>)> {
    let head = repo.head().ok()?;
    let name = head.referent_name()?.as_bstr().to_str().ok()?;
    let branch = name.strip_prefix("refs/heads/")?.to_owned();
    let tip = head.id().map(gix::Id::detach);
    Some((branch, tip))
}

/// When the worktree's index was last written, and its size.
pub fn index_stamp(repo: &gix::Repository) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(repo.index_path()).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The dirty/head tier: the branch and its tip, and whether any file
/// differs. `None` for a detached `HEAD`, or if git couldn't tell (an error
/// isn't "clean").
pub fn head_state(repo: &gix::Repository) -> Option<HeadState> {
    let (branch, head) = head_ref(repo)?;
    let index = index_stamp(repo);
    let dirty = is_dirty(repo).ok()?;
    Some(HeadState { dirty, branch, head, index, common_dir: repo.common_dir().to_owned() })
}

/// Whether anything differs from `HEAD`: staged changes (HEAD's tree against
/// the index), then unstaged and untracked ones and dirty submodules (the
/// index against the files). Stops at the first. Works before the first
/// commit too (against the empty tree).
fn is_dirty(repo: &gix::Repository) -> anyhow::Result<bool> {
    let head_tree = repo.head_tree_id_or_empty()?;
    let index = repo.index_or_empty()?;
    let mut staged = false;
    let mut pathspec = repo.pathspec(
        false,
        None::<&str>,
        false,
        &gix::index::State::new(repo.object_hash()),
        gix::worktree::stack::state::attributes::Source::IdMapping,
    )?;
    repo.tree_index_status(
        &head_tree,
        &index,
        Some(&mut pathspec),
        gix::status::tree_index::TrackRenames::Disabled,
        |_, _, _| {
            staged = true;
            Ok(std::ops::ControlFlow::Break(()))
        },
    )?;
    if staged {
        return Ok(true);
    }
    let mut changes = repo
        .status(gix::progress::Discard)?
        .untracked_files(gix::status::UntrackedFiles::Collapsed)
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .into_index_worktree_iter(Vec::new())?;
    match changes.next() {
        None => Ok(false),
        Some(Ok(_)) => Ok(true),
        Some(Err(err)) => Err(err.into()),
    }
}

/// The repository's default branch: the one `origin/HEAD` names, if there's
/// a local branch of that name, else a local `main`, else `master`. Never
/// whatever the main checkout happens to have checked out.
pub fn default_branch(repo: &gix::Repository) -> Option<Base> {
    let from_origin =
        repo.find_reference("refs/remotes/origin/HEAD").ok().and_then(|r| match r.target() {
            gix::refs::TargetRef::Symbolic(name) => name
                .as_bstr()
                .to_str()
                .ok()
                .and_then(|n| n.strip_prefix("refs/remotes/origin/"))
                .map(str::to_owned),
            gix::refs::TargetRef::Object(_) => None,
        });
    from_origin.into_iter().chain(["main".to_owned(), "master".to_owned()]).find_map(|name| {
        let mut r = repo.find_reference(format!("refs/heads/{name}").as_str()).ok()?;
        let tip = r.peel_to_id().ok()?.detach();
        Some(Base { name, tip })
    })
}

/// What the commits alone say about a clean branch at `head` against the
/// default branch at `base`: the same for every branch at `head`, so it can
/// be kept by commits ([`super::Integrations`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integration {
    /// `head` is in the default branch's history: whether it's fresh or
    /// merged depends on the branch ([`ancestral`]).
    Ancestral,
    /// `head` has commits of its own: whether their changes are in the
    /// default branch (`None`: couldn't tell).
    Diverged(Option<WorktreeStatus>),
}

/// The integration tier for a clean branch at `head`. `None` for unrelated
/// histories (no ancestor to compare against), or if git couldn't tell.
pub fn integration(repo: &gix::Repository, base: ObjectId, head: ObjectId) -> Option<Integration> {
    let merge_base = repo.merge_base(base, head).ok()??.detach();
    if merge_base == head {
        return Some(Integration::Ancestral);
    }
    Some(Integration::Diverged(diverged(repo, base, head, merge_base)))
}

/// `head` is in the default branch's history already: untouched since it
/// was made (fresh), or taken in by a fast-forward or a merge commit. Reads
/// `branch`'s own reflog and how it was made, so never kept by commits.
pub fn ancestral(
    repo: &gix::Repository,
    base: ObjectId,
    head: ObjectId,
    branch: &str,
    provenance: Option<Provenance>,
) -> Option<WorktreeStatus> {
    match reflog_says(repo, branch, head) {
        Some(moved) => {
            return Some(if moved { WorktreeStatus::Merged } else { WorktreeStatus::Fresh });
        }
        None if provenance.is_some_and(|p| p.created_at == head) => {
            return Some(WorktreeStatus::Fresh);
        }
        None => {}
    }
    merged_by_commit(repo, base, head).then_some(WorktreeStatus::Merged)
}

/// What the branch's reflog says: `Some(true)` if its tip ever moved (a
/// commit, an amend, a rebase), `Some(false)` if all it has is the branch
/// being made at `head`, `None` if there's no reflog to tell.
///
/// Any move counts, so a branch renamed (`git branch -m`) or reset back to
/// where it started (`git reset --hard`) without new work reads as merged.
fn reflog_says(repo: &gix::Repository, branch: &str, head: ObjectId) -> Option<bool> {
    let reference = repo.find_reference(format!("refs/heads/{branch}").as_str()).ok()?;
    let mut platform = reference.log_iter();
    let lines: Vec<_> = platform.all().ok()??.filter_map(Result::ok).collect();
    if lines.iter().any(|l| !l.previous_oid().is_null()) {
        return Some(true);
    }
    match lines.as_slice() {
        [only] if only.new_oid() == head => Some(false),
        _ => None,
    }
}

/// Whether `head` is a merged-in (non-first) parent of a merge commit among
/// the last [`MERGE_WALK`] commits along `base`'s first parents.
fn merged_by_commit(repo: &gix::Repository, base: ObjectId, head: ObjectId) -> bool {
    let mut next = Some(base);
    for _ in 0..MERGE_WALK {
        let Some(id) = next.take() else { break };
        let Ok(commit) = repo.find_commit(id) else { break };
        let mut parents = commit.parent_ids().map(gix::Id::detach);
        next = parents.next();
        if parents.any(|p| p == head) {
            return true;
        }
    }
    false
}

/// `head` has commits the default branch doesn't: is what they change in
/// the default branch anyway (a squash merge, a rebase, a cherry-pick)?
fn diverged(
    repo: &gix::Repository,
    base: ObjectId,
    head: ObjectId,
    merge_base: ObjectId,
) -> Option<WorktreeStatus> {
    let tree_of = |id: ObjectId| repo.find_commit(id).ok()?.tree_id().ok().map(gix::Id::detach);
    let (base_tree, head_tree, mb_tree) = (tree_of(base)?, tree_of(head)?, tree_of(merge_base)?);
    // Commits that change nothing (`--allow-empty`, a change and its revert)
    // are work no merge would show: not "merged".
    if head_tree == mb_tree {
        return Some(WorktreeStatus::Unmerged);
    }
    if base_tree == head_tree {
        return Some(WorktreeStatus::Merged);
    }
    if let Some(true) = same_changes(repo, mb_tree, head_tree, base_tree) {
        return Some(WorktreeStatus::Merged);
    }
    Some(merge_absorbs(repo, mb_tree, base_tree, head_tree))
}

/// Tier 1: whether every path the branch changed reads exactly the same in
/// the default branch (mode and id; gone where the branch removed it).
/// `None` when that can't be told this way (a rename, no changes).
fn same_changes(
    repo: &gix::Repository,
    mb_tree: ObjectId,
    head_tree: ObjectId,
    base_tree: ObjectId,
) -> Option<bool> {
    use gix::object::tree::diff::ChangeDetached as Change;

    let mb = repo.find_tree(mb_tree).ok()?;
    let head = repo.find_tree(head_tree).ok()?;
    let base = repo.find_tree(base_tree).ok()?;
    let options = gix::diff::Options::default().with_rewrites(None);
    let changes = repo.diff_tree_to_tree(&mb, &head, options).ok()?;
    if changes.is_empty() {
        return None;
    }
    for change in &changes {
        let (location, entry) = match change {
            Change::Addition { location, entry_mode, id, .. }
            | Change::Modification { location, entry_mode, id, .. } => {
                (location, Some((*entry_mode, *id)))
            }
            Change::Deletion { location, entry_mode, .. } => {
                // A folder's going shows as its files going too.
                if entry_mode.is_tree() {
                    continue;
                }
                (location, None)
            }
            Change::Rewrite { .. } => return None,
        };
        // A folder's coming or changing shows as its files doing so: the
        // folder itself may differ on the default branch for other reasons.
        if entry.is_some_and(|(mode, _)| mode.is_tree()) {
            continue;
        }
        let found = base
            .lookup_entry(location.split(|&b| b == b'/'))
            .ok()?
            .filter(|e| !e.mode().is_tree())
            .map(|e| (e.mode(), e.object_id()));
        if found != entry {
            return Some(false);
        }
    }
    Some(true)
}

/// Tier 2: merge the branch into the default branch, in memory. Merged if
/// that changes nothing; unmerged if it would add something, conflicts, or
/// can't be worked out safely: a custom merge driver could run a program
/// and decide anything, and renormalizing (`merge.renormalize`) runs the
/// repository's filters (git-lfs and the like) as programs, so with either
/// configured, assume unmerged.
fn merge_absorbs(
    repo: &gix::Repository,
    mb_tree: ObjectId,
    base_tree: ObjectId,
    head_tree: ObjectId,
) -> WorktreeStatus {
    let merged = (|| {
        if has_merge_drivers(repo) || renormalizes(repo) {
            return None;
        }
        let options = repo.tree_merge_options().ok()?;
        let mut outcome =
            repo.merge_trees(mb_tree, base_tree, head_tree, Default::default(), options).ok()?;
        if outcome.has_unresolved_conflicts(gix::merge::tree::TreatAsUnresolved::git()) {
            return None;
        }
        let tree = outcome.tree.write().ok()?.detach();
        Some(tree == base_tree)
    })();
    if merged == Some(true) { WorktreeStatus::Merged } else { WorktreeStatus::Unmerged }
}

/// Whether merges renormalize (`merge.renormalize`), running filters.
fn renormalizes(repo: &gix::Repository) -> bool {
    repo.config_snapshot().boolean("merge.renormalize").unwrap_or(false)
}

/// Whether the repository configures a merge driver of its own
/// (`merge.<name>.driver`) or a default one (`merge.default`).
fn has_merge_drivers(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    let config = config.plumbing();
    config.string("merge.default").is_some()
        || config.sections_by_name("merge").is_some_and(|mut sections| {
            sections.any(|s| s.header().subsection_name().is_some() && s.value("driver").is_some())
        })
}
