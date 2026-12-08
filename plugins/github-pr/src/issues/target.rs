//! Which repository a call reads or writes, from the caller's folder.
//!
//! The folder is walked up to its checkout (the first `.git`, a folder in
//! the main checkout, a `gitdir:` file in a linked worktree) and from there
//! to the git common directory every worktree of the clone shares. That
//! directory holds what decides where writes go:
//!
//! - `config`'s `hal.issues-repo` (`git config hal.issues-repo owner/repo`),
//!   the one repository issue writes may go to, set by the user;
//! - `config`'s `origin` remote, which has to be that repository;
//! - `hooks/private-terms.txt`, checked before every write ([`super::terms`]).
//!
//! Nothing here asks `gh` or the pane that has focus: only the caller's own
//! checkout counts. Reads may name any repository `gh` can see.

use super::model::Repo;

/// Reads a file's bytes (`host::read_file` in the plugin, a map in tests).
pub(crate) type Read<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>, String>;

/// A checkout and the git directories behind it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Checkout {
    /// The checkout's top folder.
    pub(crate) dir: String,
    /// Its git directory (`<dir>/.git`, or `<common>/worktrees/<name>`).
    pub(crate) git_dir: String,
    /// The git directory every worktree of the clone shares.
    pub(crate) common: String,
}

impl Checkout {
    /// A linked worktree, not the clone's main checkout.
    pub(crate) fn is_worktree(&self) -> bool {
        self.git_dir != self.common
    }

    /// The branch checked out, if it's on one.
    pub(crate) fn branch(&self, read: Read<'_>) -> Option<String> {
        let head = read(&format!("{}/HEAD", self.git_dir)).ok()?;
        let head = String::from_utf8_lossy(&head);
        head.trim().strip_prefix("ref: refs/heads/").map(str::to_owned)
    }

    pub(crate) fn terms_path(&self) -> String {
        format!("{}/{}", self.common, super::terms::TERMS_FILE)
    }
}

fn parent(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches('/');
    let ix = trimmed.rfind('/')?;
    Some(if ix == 0 { "/" } else { &trimmed[..ix] })
}

/// `path` joined to `base` unless it's absolute, with `.`/`..` folded.
fn join(base: &str, path: &str) -> String {
    hal_sdk::path::clean(&hal_sdk::path::join(base, path))
}

/// The checkout holding `cwd`, if it's in one.
pub(crate) fn locate(cwd: &str, read: Read<'_>) -> Option<Checkout> {
    let mut dir = cwd.trim_end_matches('/').to_owned();
    if !hal_sdk::path::is_absolute(&dir) {
        return None;
    }
    loop {
        let git = format!("{dir}/.git");
        if read(&format!("{git}/HEAD")).is_ok() {
            return Some(Checkout { dir, git_dir: git.clone(), common: git });
        }
        if let Ok(bytes) = read(&git) {
            let text = String::from_utf8_lossy(&bytes);
            let git_dir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
            let git_dir = join(&dir, git_dir);
            let common = match read(&format!("{git_dir}/commondir")) {
                Ok(c) => join(&git_dir, String::from_utf8_lossy(&c).trim()),
                Err(_) => git_dir.clone(),
            };
            return Some(Checkout { dir, git_dir, common });
        }
        match parent(&dir) {
            Some(up) if up != dir => dir = String::from(up),
            _ => return None,
        }
    }
}

/// What a clone's shared `config` says about issues.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Config {
    /// `hal.issues-repo`.
    pub(crate) issues_repo: Option<String>,
    /// `remote.origin.url`.
    pub(crate) origin: Option<String>,
}

/// Read the two keys from a git config file. Section and key names ignore
/// case, as git's do; a later value wins. Includes aren't followed.
pub(crate) fn parse_config(text: &str) -> Config {
    let mut out = Config::default();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(head) = line.strip_prefix('[') {
            let head = head.split(']').next().unwrap_or_default().trim();
            section = match head.split_once(char::is_whitespace) {
                Some((name, sub)) => {
                    format!("{}.{}", name.to_lowercase(), sub.trim().trim_matches('"'))
                }
                None => head.to_lowercase(),
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        // Strip a trailing comment and quotes (good enough for a repo and a URL).
        let value = value.split([' ', '\t']).next().unwrap_or_default().trim_matches('"');
        match (section.as_str(), key.trim().to_lowercase().as_str()) {
            ("hal", "issues-repo") => out.issues_repo = Some(value.to_owned()),
            ("remote.origin", "url") => out.origin = Some(value.to_owned()),
            _ => {}
        }
    }
    out
}

/// The GitHub repository a remote URL points at, if it's on github.com.
pub(crate) fn github_repo(url: &str) -> Option<Repo> {
    let url = url.trim();
    let rest = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("https://github.com/"))
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("git://github.com/"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    Repo::parse(rest)
}

/// Where a write from `cwd` goes: the configured repository, if this
/// checkout may write to it. Errors say what to fix.
pub(crate) fn write_target(cwd: &str, read: Read<'_>) -> Result<(Checkout, Repo), String> {
    let checkout = locate(cwd, read).ok_or_else(|| {
        format!(
            "{cwd} isn't in a git checkout. Issue writes go to the repository of the checkout \
             you're in."
        )
    })?;
    let config = read(&format!("{}/config", checkout.common))
        .map(|b| parse_config(&String::from_utf8_lossy(&b)))
        .map_err(|err| format!("Can't read {}/config: {err}", checkout.common))?;
    let Some(configured) = config.issues_repo.as_deref().filter(|r| !r.is_empty()) else {
        return Err(format!(
            "Issue writes are off for {}: no repository is configured for them. The user \
             turns them on with `git -C {} config hal.issues-repo <owner>/<repo>`.",
            checkout.dir, checkout.dir
        ));
    };
    let configured = Repo::parse(configured).ok_or_else(|| {
        format!("hal.issues-repo is set to “{configured}”, which isn't an owner/repo.")
    })?;
    let origin = config.origin.as_deref().and_then(github_repo);
    if origin.as_ref() != Some(&configured) {
        return Err(format!(
            "Refused: this checkout's origin remote ({}) isn't {configured}, the repository \
             configured for issue writes (hal.issues-repo). Nothing was sent.",
            config.origin.as_deref().unwrap_or("none"),
        ));
    }
    Ok((checkout, configured))
}

/// The repository a read from `cwd` goes to when none is named: the
/// checkout's configured one, else its origin's.
pub(crate) fn read_target(cwd: &str, read: Read<'_>) -> Option<Repo> {
    let checkout = locate(cwd, read)?;
    let config =
        parse_config(&String::from_utf8_lossy(&read(&format!("{}/config", checkout.common)).ok()?));
    config
        .issues_repo
        .as_deref()
        .and_then(Repo::parse)
        .or_else(|| config.origin.as_deref().and_then(github_repo))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn fs(files: &[(&str, &str)]) -> impl Fn(&str) -> Result<Vec<u8>, String> + use<> {
        let map: HashMap<String, Vec<u8>> =
            files.iter().map(|(p, t)| ((*p).to_owned(), t.as_bytes().to_vec())).collect();
        move |p: &str| map.get(p).cloned().ok_or_else(|| "missing".to_owned())
    }

    const CONFIG: &str = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = \
                          git@github.com:example-org/example-app.git\n\tfetch = \
                          +refs/heads/*:refs/remotes/origin/*\n[hal]\n\tissues-repo = \
                          example-org/example-app\n";

    fn clone(config: &str) -> impl Fn(&str) -> Result<Vec<u8>, String> + use<> {
        fs(&[
            ("/me/app/.git/HEAD", "ref: refs/heads/main\n"),
            ("/me/app/.git/config", config),
            ("/me/app/.wt/feature/.git", "gitdir: /me/app/.git/worktrees/feature\n"),
            ("/me/app/.git/worktrees/feature/commondir", "../..\n"),
            ("/me/app/.git/worktrees/feature/HEAD", "ref: refs/heads/feature\n"),
        ])
    }

    #[test]
    fn main_checkouts_and_worktrees_share_the_common_dir() {
        let read = clone(CONFIG);
        let main = locate("/me/app/src/deep", &read).unwrap();
        assert_eq!(main.dir, "/me/app");
        assert_eq!(main.common, "/me/app/.git");
        assert!(!main.is_worktree());
        assert_eq!(main.branch(&read).as_deref(), Some("main"));
        let wt = locate("/me/app/.wt/feature/plugins", &read).unwrap();
        assert_eq!(wt.dir, "/me/app/.wt/feature");
        assert_eq!(wt.git_dir, "/me/app/.git/worktrees/feature");
        assert_eq!(wt.common, "/me/app/.git");
        assert!(wt.is_worktree());
        assert_eq!(wt.branch(&read).as_deref(), Some("feature"));
        assert_eq!(wt.terms_path(), "/me/app/.git/hooks/private-terms.txt");
        assert_eq!(locate("/elsewhere", &read), None);
    }

    #[test]
    fn windows_checkouts_are_found_too() {
        let read = fs(&[
            ("C:/me/app/.git/HEAD", "ref: refs/heads/main\n"),
            ("C:/me/app/.wt/f/.git", "gitdir: C:/me/app/.git/worktrees/f\n"),
            ("C:/me/app/.git/worktrees/f/commondir", "../..\n"),
        ]);
        let main = locate("C:/me/app/src", &read).unwrap();
        assert_eq!(main.dir, "C:/me/app");
        let wt = locate("C:/me/app/.wt/f", &read).unwrap();
        assert_eq!(wt.common, "C:/me/app/.git");
        assert_eq!(locate("C:/elsewhere", &read), None);
    }

    #[test]
    fn config_keys_ignore_case_and_later_values_win() {
        let c = parse_config(
            "[HAL]\n issuesRepo = no\n Issues-Repo = \"a/b\" ; note\n[remote \"upstream\"]\n \
             url = x\n[Remote \"origin\"]\n url = https://github.com/a/b\n",
        );
        assert_eq!(c.issues_repo.as_deref(), Some("a/b"));
        assert_eq!(c.origin.as_deref(), Some("https://github.com/a/b"));
    }

    #[test]
    fn remote_urls() {
        let r = |s: &str| github_repo(s).map(|r| r.to_string());
        assert_eq!(r("git@github.com:o/r.git").as_deref(), Some("o/r"));
        assert_eq!(r("https://github.com/o/r").as_deref(), Some("o/r"));
        assert_eq!(r("https://github.com/o/r.git/").as_deref(), Some("o/r"));
        assert_eq!(r("ssh://git@github.com/o/r.git").as_deref(), Some("o/r"));
        assert_eq!(r("https://gitlab.com/o/r"), None);
        assert_eq!(r("https://github.com/o"), None);
    }

    #[test]
    fn writes_need_the_configured_repo_and_a_matching_origin() {
        let ok = write_target("/me/app/.wt/feature", &clone(CONFIG)).unwrap();
        assert_eq!(ok.1.to_string(), "example-org/example-app");
        assert!(ok.0.is_worktree());

        let unset = CONFIG.replace("[hal]\n\tissues-repo = example-org/example-app\n", "");
        let err = write_target("/me/app", &clone(&unset)).unwrap_err();
        assert!(err.contains("git -C /me/app config hal.issues-repo"), "{err}");

        let other = CONFIG.replace("example-org/example-app.git", "someone/fork.git");
        let err = write_target("/me/app", &clone(&other)).unwrap_err();
        assert!(err.contains("isn't example-org/example-app"), "{err}");

        let bad = CONFIG.replace("issues-repo = example-org/example-app", "issues-repo = nope");
        assert!(write_target("/me/app", &clone(&bad)).unwrap_err().contains("isn't an owner/repo"));

        assert!(write_target("/tmp/x", &clone(CONFIG)).unwrap_err().contains("isn't in a git"));
    }

    #[test]
    fn reads_default_to_the_configured_repo_then_origin() {
        assert_eq!(
            read_target("/me/app", &clone(CONFIG)).map(|r| r.to_string()).as_deref(),
            Some("example-org/example-app")
        );
        let origin_only = "[remote \"origin\"]\n url = https://github.com/o/r\n";
        assert_eq!(
            read_target("/me/app", &clone(origin_only)).map(|r| r.to_string()).as_deref(),
            Some("o/r")
        );
    }
}
