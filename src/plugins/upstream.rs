//! Keeping your copies of built-in plugins up to date.
//!
//! In the installed app, Customize copies a built-in plugin's source into the
//! user plugin folder, where the copy replaces the built-in. Next to it,
//! `<data>/plugin-bases/<crate>/` keeps the built-in's source as it was when
//! copied: the common ancestor for later merges.
//!
//! When the app is updated and a built-in's source no longer matches that
//! base, the new version is merged into your copy (three-way: base → yours,
//! base → new):
//! - clean, and the result builds: applied right away (the watcher then
//!   rebuilds and hot-swaps it), and the base moves to the new version;
//! - conflicts, or the merge doesn't build: your copy is left as it is and the
//!   Plugins panel offers *Merge with agent*. That writes the merge (conflict
//!   markers included) into your copy, keeps a backup of what you had, and
//!   opens a Claude thread to finish it.
//!
//! A copy that no longer loads at all (say the plugin contract changed) never
//! takes the window down: the registry only prefers a user copy while it has
//! a loaded instance, so the built-in runs in its place until it's fixed.
//!
//! User plugins build against a copy of the SDK in `<data>/sdk`, refreshed from
//! the app at launch, so they don't depend on where the app is installed.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::Context as _;

use super::{manager, toolchain::Toolchain};
use crate::store;

/// A plugin's source files: relative path → contents.
pub type Files = BTreeMap<PathBuf, Vec<u8>>;

/// A newer built-in that couldn't be merged into the user's copy on its own.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingUpdate {
    /// Files where both sides changed the same lines (relative paths).
    pub conflicts: Vec<String>,
    /// The merge was clean but doesn't build (or couldn't be checked).
    pub build_error: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// No base was recorded (a copy made before bases existed): the current
    /// built-in becomes its base.
    Adopted,
    UpToDate,
    /// The new version was merged into the user's copy.
    Applied,
    Pending(PendingUpdate),
}

// ---- Locations ---------------------------------------------------------------------

fn bases_dir() -> PathBuf {
    store::data_dir().join("plugin-bases")
}

pub fn base_dir(key: &str) -> PathBuf {
    bases_dir().join(key)
}

fn merge_target_dir() -> PathBuf {
    store::data_dir().join("plugin-merge-target")
}

fn staging_dir(key: &str) -> PathBuf {
    store::data_dir().join("plugin-merges").join(key)
}

pub fn backups_dir() -> PathBuf {
    store::data_dir().join("plugin-backups")
}

/// The SDK user plugins build against: the source tree's when running from it
/// (so SDK edits apply at once), else the copy in the data folder.
pub fn user_sdk_dir() -> Option<PathBuf> {
    if manager::running_from_source() {
        manager::sdk_dir()
    } else {
        Some(store::data_dir().join("sdk"))
    }
}

// ---- Files -------------------------------------------------------------------------

/// Not part of a plugin's source: build output, hidden files, and the lock
/// file (each copy resolves its own).
fn skipped(name: &str) -> bool {
    name == "target" || name == "Cargo.lock" || name.starts_with('.')
}

pub fn read_files(dir: &Path) -> Files {
    fn walk(root: &Path, dir: &Path, out: &mut Files) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if skipped(&name) {
                continue;
            }
            // Symlinks are left out: followed, a loop would never end, and
            // one to elsewhere would merge (and write) outside the plugin.
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                walk(root, &path, out);
            } else if kind.is_file()
                && let Ok(bytes) = std::fs::read(&path)
                && let Ok(rel) = path.strip_prefix(root)
            {
                out.insert(rel.to_owned(), bytes);
            }
        }
    }
    let mut out = Files::new();
    walk(dir, dir, &mut out);
    out
}

/// Make `dir`'s source exactly `files`: write what differs (so unchanged files
/// keep their mtimes) and delete source files that aren't in it. Build output,
/// hidden files and Cargo.lock are left alone.
pub fn write_files(dir: &Path, files: &Files) -> std::io::Result<()> {
    for rel in read_files(dir).keys() {
        if !files.contains_key(rel) {
            std::fs::remove_file(dir.join(rel))?;
        }
    }
    for (rel, bytes) in files {
        let path = dir.join(rel);
        if std::fs::read(&path).is_ok_and(|old| old == *bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
    }
    remove_empty_dirs(dir);
    Ok(())
}

fn remove_empty_dirs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // Not through symlinks (see `read_files`).
        if entry.file_type().is_ok_and(|t| t.is_dir()) && !skipped(&name) {
            remove_empty_dirs(&path);
            let _ = std::fs::remove_dir(&path); // only succeeds when empty
        }
    }
}

// ---- Manifests -----------------------------------------------------------------------

/// A plugin crate's Cargo.toml rewritten to stand alone outside the built-in
/// workspace: the SDK by absolute path, no workspace inheritance, its own
/// release profile.
pub fn standalone_manifest(text: &str, sdk: &Path) -> String {
    let mut out = inline_workspace_fields(text, |line| {
        line.trim_start()
            .starts_with("hal-sdk")
            .then(|| format!("hal-sdk = {{ path = {:?} }}", sdk.display().to_string()))
    });
    if !out.contains("[workspace]") {
        out.push_str("\n[workspace]\n");
    }
    if !out.contains("[profile.release]") {
        out.push_str(
            "\n[profile.release]\nopt-level = \"s\"\ncodegen-units = 16\nstrip = true\npanic = \"abort\"\n",
        );
    }
    out
}

/// Replace `field.workspace = true` lines with the workspace's values, and drop
/// a `[lints]` table that only inherits the workspace's (a copy has no
/// workspace lints to inherit, and cargo refuses the manifest without them).
fn inline_workspace_fields(text: &str, mut replace: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::new();
    // Inside `[lints]`: whether its header has been written yet (it's held
    // back until the table turns out to hold more than `workspace = true`).
    let mut lints: Option<bool> = None;
    // The blank line before a held-back `[lints]`, taken back out so a dropped
    // table doesn't leave it behind.
    let mut gap = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        // Without a trailing `# comment`, for recognising the header and entry.
        let bare = trimmed.split('#').next().unwrap_or_default().trim_end();
        if trimmed.starts_with('[') {
            // A dropped table between two others: the next one keeps its blank line.
            if lints == Some(false) && gap {
                out.push('\n');
            }
            lints = (bare == "[lints]").then_some(false);
            if lints.is_some() {
                gap = out.ends_with("\n\n");
                if gap {
                    out.pop();
                }
                continue;
            }
        } else if let Some(written) = lints {
            if bare.is_empty() || bare.replace(' ', "") == "workspace=true" {
                continue;
            }
            if !written {
                out.push_str(if gap { "\n[lints]\n" } else { "[lints]\n" });
                lints = Some(true);
            }
        }
        if let Some(new) = replace(line) {
            out.push_str(&new);
            out.push('\n');
        } else if trimmed.ends_with(".workspace = true") {
            match trimmed.split('.').next().unwrap_or_default() {
                "edition" => out.push_str("edition = \"2024\"\n"),
                "version" => out.push_str("version = \"0.1.0\"\n"),
                "publish" => out.push_str("publish = false\n"),
                _ => {}
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Point a user plugin's manifest at `sdk` (if it uses the SDK by path and
/// points somewhere else, e.g. into an app bundle that has since moved).
pub fn repoint_sdk(manifest: &Path, sdk: &Path) -> std::io::Result<bool> {
    let text = std::fs::read_to_string(manifest)?;
    let wanted = format!("hal-sdk = {{ path = {:?} }}", sdk.display().to_string());
    let mut changed = false;
    let mut out = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("hal-sdk")
            && line.contains("path")
            && line.trim() != wanted
        {
            out.push_str(&wanted);
            changed = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if changed {
        std::fs::write(manifest, out)?;
    }
    Ok(changed)
}

/// A built-in's files as they'd look in a user copy (the manifest made
/// standalone), so they compare and merge with the copy line for line.
fn as_user_copy(mut files: Files, sdk: &Path) -> Files {
    let manifest = PathBuf::from("Cargo.toml");
    if let Some(bytes) = files.get(&manifest) {
        let text = standalone_manifest(&String::from_utf8_lossy(bytes), sdk);
        files.insert(manifest, text.into_bytes());
    }
    files
}

/// A copy of the SDK that builds on its own (no workspace fields): what user
/// plugins build against in the installed app, and project plugins always
/// (through `manager::project_build_tree`).
pub fn standalone_sdk_dir() -> PathBuf {
    store::data_dir().join("sdk")
}

/// Refresh `<data>/sdk` from the app's SDK when they differ. Unchanged files
/// keep their mtimes, so plugins only rebuild when the SDK really changed.
pub fn sync_sdk() -> anyhow::Result<()> {
    let Some(from) = manager::sdk_dir() else {
        return Ok(());
    };
    let to = standalone_sdk_dir();
    let mut files = read_files(&from);
    // The bindings generator is a dev tool for changing the contract.
    files.retain(|rel, _| !rel.starts_with("gen"));
    let manifest = PathBuf::from("Cargo.toml");
    if let Some(bytes) = files.get(&manifest) {
        let text = inline_workspace_fields(&String::from_utf8_lossy(bytes), |_| None);
        files.insert(manifest, text.into_bytes());
    }
    if read_files(&to) != files {
        std::fs::create_dir_all(&to)
            .with_context(|| format!("couldn't create {}", to.display()))?;
        write_files(&to, &files).with_context(|| format!("couldn't write {}", to.display()))?;
        log!("[plugins] refreshed the plugin SDK in {}", to.display());
    }
    Ok(())
}

// ---- Merging -------------------------------------------------------------------------

pub struct Merged {
    pub files: Files,
    pub conflicts: Vec<String>,
}

/// Three-way merge of whole source trees. Files only one side changed take
/// that side; files both changed are merged line by line, with diff3-style
/// conflict markers where the changes overlap.
pub fn merge_trees(base: &Files, ours: &Files, theirs: &Files) -> Merged {
    let paths: BTreeSet<&PathBuf> = base.keys().chain(ours.keys()).chain(theirs.keys()).collect();
    let mut files = Files::new();
    let mut conflicts = Vec::new();
    for path in paths {
        let (b, o, t) = (base.get(path), ours.get(path), theirs.get(path));
        let result = if o == t || t == b {
            o.cloned()
        } else if o == b {
            t.cloned()
        } else {
            let name = path.display().to_string();
            match (o, t) {
                (Some(o), Some(t)) => {
                    let empty = Vec::new();
                    let b = b.unwrap_or(&empty);
                    match (std::str::from_utf8(b), std::str::from_utf8(o), std::str::from_utf8(t)) {
                        (Ok(b), Ok(o), Ok(t)) => match diffy::merge(b, o, t) {
                            Ok(merged) => Some(merged.into_bytes()),
                            Err(marked) => {
                                conflicts.push(name);
                                Some(marked.into_bytes())
                            }
                        },
                        // Binary and changed on both sides: keep ours.
                        _ => {
                            conflicts.push(name);
                            Some(o.clone())
                        }
                    }
                }
                // Deleted on one side, changed on the other: keep the
                // changed version and let whoever resolves it decide.
                (None, Some(t)) => {
                    conflicts.push(name);
                    Some(t.clone())
                }
                (Some(o), None) => {
                    conflicts.push(name);
                    Some(o.clone())
                }
                (None, None) => None,
            }
        };
        if let Some(bytes) = result {
            files.insert(path.clone(), bytes);
        }
    }
    Merged { files, conflicts }
}

/// The merge for a user copy against the current built-in, or `None` when the
/// built-in hasn't changed since the copy's base.
struct Plan {
    base: Files,
    ours: Files,
    theirs_raw: Files,
    merged: Merged,
}

fn plan(key: &str, ours_dir: &Path, builtin_dir: &Path) -> Option<Plan> {
    let sdk = user_sdk_dir()?;
    let base_raw = read_files(&base_dir(key));
    let theirs_raw = read_files(builtin_dir);
    if base_raw == theirs_raw {
        return None;
    }
    let base = as_user_copy(base_raw, &sdk);
    let theirs = as_user_copy(theirs_raw.clone(), &sdk);
    let ours = read_files(ours_dir);
    let merged = merge_trees(&base, &ours, &theirs);
    Some(Plan { base, ours, theirs_raw, merged })
}

fn set_base(key: &str, files: &Files) -> std::io::Result<()> {
    let dir = base_dir(key);
    std::fs::create_dir_all(&dir)?;
    write_files(&dir, files)
}

/// Record the built-in a fresh copy was made from.
pub fn record_base(key: &str, builtin_dir: &Path) -> std::io::Result<()> {
    set_base(key, &read_files(builtin_dir))
}

/// Bring one user copy up to date with its built-in, if it can be done
/// without help. Blocking (it may run cargo).
pub fn check(
    key: &str,
    ours_dir: &Path,
    builtin_dir: &Path,
    toolchain: Option<&Toolchain>,
) -> Outcome {
    if !base_dir(key).exists() {
        return match record_base(key, builtin_dir) {
            Ok(()) => Outcome::Adopted,
            Err(err) => {
                plugin_log!(key, "[plugins] couldn't record the base of {key}: {err}");
                Outcome::UpToDate
            }
        };
    }
    let Some(plan) = plan(key, ours_dir, builtin_dir) else {
        return Outcome::UpToDate;
    };
    let staging = staging_dir(key);
    let _ = std::fs::remove_dir_all(&staging);
    if !plan.merged.conflicts.is_empty() {
        return Outcome::Pending(PendingUpdate {
            conflicts: plan.merged.conflicts,
            build_error: None,
        });
    }
    // Untouched copies just take the new version (the app built it already);
    // anything else must still build before it replaces what works.
    if plan.ours != plan.base && plan.merged.files != plan.ours {
        let Some(toolchain) = toolchain else {
            return Outcome::Pending(PendingUpdate {
                conflicts: Vec::new(),
                build_error: Some(
                    "There's no Rust toolchain to check the merged version with. Install it from \
                     the Plugins panel."
                        .into(),
                ),
            });
        };
        let built = std::fs::create_dir_all(&staging)
            .and_then(|()| write_files(&staging, &plan.merged.files))
            .map_err(|e| format!("Couldn't write the merge: {e}"))
            .and_then(|()| {
                if let Ok(lock) = std::fs::read(ours_dir.join("Cargo.lock")) {
                    let _ = std::fs::write(staging.join("Cargo.lock"), lock);
                }
                manager::run_cargo(toolchain, &staging.join("Cargo.toml"), &merge_target_dir(), &[])
            });
        let _ = std::fs::remove_dir_all(&staging);
        if let Err(err) = built {
            return Outcome::Pending(PendingUpdate {
                conflicts: Vec::new(),
                build_error: Some(err),
            });
        }
    }
    match write_files(ours_dir, &plan.merged.files).and_then(|()| set_base(key, &plan.theirs_raw)) {
        Ok(()) => Outcome::Applied,
        Err(err) => Outcome::Pending(PendingUpdate {
            conflicts: Vec::new(),
            build_error: Some(format!("Couldn't write the merged version: {err}")),
        }),
    }
}

/// What *Merge with agent* needs to brief the thread.
pub struct Handoff {
    pub conflicts: Vec<String>,
    pub backup: PathBuf,
}

/// Write the merge (conflict markers and all) into the user's copy, keeping a
/// backup of it and of the old built-in. The base moves to the new built-in,
/// so this happens once per update.
pub fn hand_off(key: &str, ours_dir: &Path, builtin_dir: &Path) -> anyhow::Result<Handoff> {
    let plan = plan(key, ours_dir, builtin_dir)
        .ok_or_else(|| anyhow::anyhow!("{key} is already up to date"))?;
    let backup = backups_dir().join(format!("{key}-{}", store::now_unix()));
    let yours = backup.join("yours");
    let old = backup.join("old-builtin");
    let write = |dir: &Path, files: &Files| {
        std::fs::create_dir_all(dir)
            .and_then(|()| write_files(dir, files))
            .with_context(|| format!("couldn't write {}", dir.display()))
    };
    write(&yours, &plan.ours)?;
    write(&old, &plan.base)?;
    write(ours_dir, &plan.merged.files)?;
    set_base(key, &plan.theirs_raw)
        .with_context(|| format!("couldn't write {}", base_dir(key).display()))?;
    Ok(Handoff { conflicts: plan.merged.conflicts, backup })
}

/// Move the base recorded for `key` into the backups folder (it no longer
/// belongs to a copy of the built-in). Returns where it went, or None if
/// there was none.
pub fn set_base_aside(key: &str) -> std::io::Result<Option<PathBuf>> {
    let base = base_dir(key);
    if !base.exists() {
        return Ok(None);
    }
    let backup = backups_dir().join(format!("{key}-{}", store::now_unix()));
    std::fs::create_dir_all(&backup)?;
    let dest = backup.join("base");
    std::fs::rename(&base, &dest)?;
    Ok(Some(dest))
}

/// Move a user copy (and its base) aside, so the built-in takes over again.
/// Returns where the copy went.
pub fn retire(key: &str, ours_dir: &Path) -> anyhow::Result<PathBuf> {
    let backup = backups_dir().join(format!("{key}-{}", store::now_unix()));
    std::fs::create_dir_all(&backup)
        .with_context(|| format!("couldn't create {}", backup.display()))?;
    let dest = backup.join("yours");
    std::fs::rename(ours_dir, &dest)
        .with_context(|| format!("couldn't move {} to {}", ours_dir.display(), dest.display()))?;
    let _ = std::fs::remove_dir_all(base_dir(key));
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(pairs: &[(&str, &str)]) -> Files {
        pairs.iter().map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec())).collect()
    }

    #[test]
    fn takes_whichever_side_changed() {
        let base = files(&[("a.rs", "1\n"), ("b.rs", "1\n"), ("gone.rs", "x\n")]);
        let ours =
            files(&[("a.rs", "ours\n"), ("b.rs", "1\n"), ("gone.rs", "x\n"), ("mine.rs", "m\n")]);
        let theirs = files(&[("a.rs", "1\n"), ("b.rs", "theirs\n"), ("new.rs", "n\n")]);
        let merged = merge_trees(&base, &ours, &theirs);
        assert!(merged.conflicts.is_empty());
        assert_eq!(
            merged.files,
            files(&[
                ("a.rs", "ours\n"),
                ("b.rs", "theirs\n"),
                ("mine.rs", "m\n"),
                ("new.rs", "n\n")
            ])
        );
    }

    #[test]
    fn merges_separate_hunks_and_marks_overlaps() {
        let base = files(&[("lib.rs", "a\nb\nc\nd\ne\nf\ng\n")]);
        let ours = files(&[("lib.rs", "A\nb\nc\nd\ne\nf\ng\n")]);
        let theirs = files(&[("lib.rs", "a\nb\nc\nd\ne\nf\nG\n")]);
        let clean = merge_trees(&base, &ours, &theirs);
        assert!(clean.conflicts.is_empty());
        assert_eq!(clean.files[&PathBuf::from("lib.rs")], b"A\nb\nc\nd\ne\nf\nG\n");

        let theirs = files(&[("lib.rs", "Z\nb\nc\nd\ne\nf\ng\n")]);
        let conflicted = merge_trees(&base, &ours, &theirs);
        assert_eq!(conflicted.conflicts, vec!["lib.rs".to_owned()]);
        let text = String::from_utf8(conflicted.files[&PathBuf::from("lib.rs")].clone()).unwrap();
        assert!(text.contains("<<<<<<<") && text.contains(">>>>>>>"));
    }

    #[test]
    fn delete_versus_edit_is_a_conflict() {
        let base = files(&[("x.rs", "1\n")]);
        let ours = files(&[("x.rs", "2\n")]);
        let theirs = files(&[]);
        let merged = merge_trees(&base, &ours, &theirs);
        assert_eq!(merged.conflicts, vec!["x.rs".to_owned()]);
        assert_eq!(merged.files, ours);
    }

    #[test]
    fn standalone_manifest_matches_eject() {
        let text = "[package]\nname = \"sidebar\"\nedition.workspace = true\nversion.workspace = true\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[dependencies]\nhal-sdk = { path = \"../sdk\" }\n";
        let out = standalone_manifest(text, Path::new("/data/sdk"));
        assert!(out.contains("edition = \"2024\""));
        assert!(out.contains("hal-sdk = { path = \"/data/sdk\" }"));
        assert!(out.contains("[workspace]") && out.contains("[profile.release]"));
        // Idempotent on the SDK line, so copies compare equal across runs.
        assert_eq!(standalone_manifest(&out, Path::new("/data/sdk")), out);
    }

    #[test]
    fn inherited_lints_are_dropped_and_own_lints_kept() {
        let text = "[package]\nname = \"x\"\n\n[lints]\nworkspace = true\n\n[dependencies]\nhal-sdk = { path = \"../sdk\" }\n";
        let out = inline_workspace_fields(text, |_| None);
        assert_eq!(
            out,
            "[package]\nname = \"x\"\n\n[dependencies]\nhal-sdk = { path = \"../sdk\" }\n"
        );
        let own = "[lints]\nworkspace = true\nrust.unsafe_code = \"deny\"\n";
        assert_eq!(
            inline_workspace_fields(own, |_| None),
            "[lints]\nrust.unsafe_code = \"deny\"\n"
        );
        // Last in the file, as in the built-ins, with comments: no blank line left behind.
        let last = "[dependencies]\nhal-sdk = { path = \"../sdk\" }\n\n[lints] # inherit\nworkspace = true # all\n";
        let out = inline_workspace_fields(last, |_| None);
        assert_eq!(out, "[dependencies]\nhal-sdk = { path = \"../sdk\" }\n");
        let built_in = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/about/Cargo.toml"),
        )
        .unwrap();
        let copy = standalone_manifest(&built_in, Path::new("/data/sdk"));
        assert!(!copy.contains("[lints]") && !copy.contains("\n\n\n"), "{copy}");
    }

    #[test]
    fn write_files_mirrors_and_keeps_build_output() {
        let dir = std::env::temp_dir().join(format!("hal-upstream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/old")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("src/old/x.rs"), "x").unwrap();
        std::fs::write(dir.join("Cargo.lock"), "lock").unwrap();
        std::fs::write(dir.join("target/out"), "bin").unwrap();
        let want = files(&[("src/lib.rs", "new"), ("Cargo.toml", "toml")]);
        write_files(&dir, &want).unwrap();
        assert_eq!(read_files(&dir), want);
        assert!(!dir.join("src/old").exists());
        assert!(dir.join("Cargo.lock").exists() && dir.join("target/out").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn read_and_write_files_leave_symlinks_alone() {
        let dir = std::env::temp_dir().join(format!("hal-upstream-links-{}", std::process::id()));
        let outside = dir.with_extension("outside");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "lib").unwrap();
        std::fs::write(outside.join("secret"), "s").unwrap();
        // A loop (src/loop → src) and links out of the plugin.
        std::os::unix::fs::symlink(dir.join("src"), dir.join("src/loop")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), dir.join("src/secret")).unwrap();
        assert_eq!(read_files(&dir), files(&[("src/lib.rs", "lib")]));
        write_files(&dir, &files(&[("src/lib.rs", "new")])).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(outside.join("secret")).unwrap(), "s");
        assert!(dir.join("out").symlink_metadata().is_ok(), "links stay");
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }
}
