//! Where a paired computer's new thread starts ([`super::thread_folder`]):
//! a new worktree only in a git repository with a main checkout.

use super::test_resources::TempProject;

#[test]
fn a_new_worktree_outside_git_is_refused_with_the_reason() {
    let project = TempProject::new();
    let cwd = project.0.display().to_string();
    let Err(err) = super::thread_folder(&cwd, None, true, &[]) else { panic!("not refused") };
    assert!(err.contains("isn't in a git repository"), "{err}");
    // Without one, the folder itself.
    let folder = super::thread_folder(&cwd, None, false, &[]).unwrap();
    assert!(folder.named.is_none() && folder.auto_main.is_none());
    assert!(super::thread_folder("relative/dir", None, true, &[]).is_err());
}
