//! What a host can make a client hold. The channel is authenticated, but
//! the host is still another machine: a compromised or buggy one mustn't
//! be able to fill this one's memory with projects, threads or pictures.
//!
//! Each message is already capped ([`hal_remote_proto::secure::MAX_MESSAGE`]),
//! transcripts by items ([`crate::MAX_HELD_ITEMS`]) and details by bytes
//! ([`crate::MAX_DETAIL_BYTES_HELD`]). These cap what builds up across
//! messages: the project list and the thread summaries. What goes past them
//! is dropped as it arrives, not trimmed later.

use hal_remote_proto as proto;

/// The most projects kept. Past it the rest of the list is dropped.
pub const MAX_PROJECTS: usize = 1_000;
/// The most threads kept. A new one past it is dropped; ones already kept
/// still change.
pub const MAX_THREADS: usize = 20_000;
/// The longest id kept (thread ids are UUIDs; project paths are folders).
pub const MAX_ID_BYTES: usize = 4096;
/// The most one thread summary may take ([`summary_bytes`]): its texts,
/// outbox included. A bigger one is dropped.
pub const MAX_SUMMARY_BYTES: usize = 512 * 1024;
/// The most all thread summaries together may take.
pub const MAX_SUMMARIES_BYTES: usize = 64 * 1024 * 1024;
/// The most the project list may take, with its thread id lists.
pub const MAX_PROJECTS_BYTES: usize = 16 * 1024 * 1024;
/// The widest or tallest picture a client decodes.
pub const MAX_IMAGE_SIDE: u32 = 8_192;
/// The most pixels a picture a client decodes may have (a 32 MP, 128 MiB
/// RGBA bitmap).
pub const MAX_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;

/// Whether a picture of `width` × `height` may be decoded: check the size
/// its header gives before decoding it.
pub fn image_size_ok(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_IMAGE_SIDE
        && height <= MAX_IMAGE_SIDE
        && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

/// About what keeping `summary` costs: its texts, which the host chooses
/// the length of. Fixed-size fields are left out.
pub fn summary_bytes(summary: &proto::ThreadSummary) -> usize {
    let opt = |text: &Option<String>| text.as_ref().map_or(0, String::len);
    let outbox: usize =
        summary.outbox.iter().map(|out| out.text.len() + opt(&out.sender) + 32).sum();
    let efforts: usize = summary.effort_levels.iter().map(String::len).sum();
    summary.id.len()
        + opt(&summary.title)
        + summary.project.len()
        + summary.cwd.len()
        + opt(&summary.branch)
        + opt(&summary.parent)
        + opt(&summary.model)
        + opt(&summary.model_id)
        + opt(&summary.model_name)
        + opt(&summary.effort)
        + efforts
        + outbox
        + 256
}

/// Whether a thread summary may be kept at all (before counting it).
pub fn summary_ok(summary: &proto::ThreadSummary) -> bool {
    summary.id.len() <= MAX_ID_BYTES
        && summary.project.len() <= MAX_ID_BYTES
        && summary.parent.as_ref().is_none_or(|p| p.len() <= MAX_ID_BYTES)
        && summary_bytes(summary) <= MAX_SUMMARY_BYTES
}

/// The project list cut to what's kept: at most [`MAX_PROJECTS`], none with
/// an over-long path or thread id, and [`MAX_PROJECTS_BYTES`] in all. The
/// "No project" group ([`proto::Project::projectless`], last in the list) is
/// counted first, so a long list never cuts it: it stays last.
pub fn projects_kept(mut projects: Vec<proto::Project>) -> Vec<proto::Project> {
    if let Some(ix) = projects.iter().position(|p| p.projectless) {
        let group = projects.remove(ix);
        projects.insert(0, group);
    }
    let mut bytes = 0usize;
    projects.retain_mut(|project| {
        project.threads.retain(|id| id.len() <= MAX_ID_BYTES);
        project.threads.truncate(MAX_THREADS);
        let size = project.path.len()
            + project.name.len()
            + project.icon.as_ref().map_or(0, |icon| icon.0.len())
            + project.threads.iter().map(|id| id.len() + 24).sum::<usize>()
            + 64;
        let keep = project.path.len() <= MAX_ID_BYTES
            && project.name.len() <= MAX_ID_BYTES
            && bytes + size <= MAX_PROJECTS_BYTES;
        if keep {
            bytes += size;
        }
        keep
    });
    projects.truncate(MAX_PROJECTS);
    if projects.first().is_some_and(|p| p.projectless) {
        projects.rotate_left(1);
    }
    projects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_past_the_limits_are_refused() {
        assert!(image_size_ok(1, 1));
        assert!(image_size_ok(MAX_IMAGE_SIDE, 4096));
        assert!(!image_size_ok(0, 10));
        assert!(!image_size_ok(MAX_IMAGE_SIDE + 1, 1));
        assert!(!image_size_ok(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE));
    }

    #[test]
    fn the_project_list_is_cut() {
        let project = |path: String, threads: usize| proto::Project {
            path,
            name: "p".into(),
            icon: None,
            threads: (0..threads).map(|i| format!("t{i}")).collect(),
            git: None,
            projectless: false,
            orchestrate: None,
        };
        let many: Vec<_> = (0..MAX_PROJECTS + 5).map(|i| project(format!("/p{i}"), 1)).collect();
        assert_eq!(projects_kept(many).len(), MAX_PROJECTS);
        let long = vec![project("x".repeat(MAX_ID_BYTES + 1), 1), project("/ok".into(), 1)];
        let kept = projects_kept(long);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, "/ok");
        let wide = projects_kept(vec![project("/w".into(), MAX_THREADS + 10)]);
        assert_eq!(wide[0].threads.len(), MAX_THREADS);
        // Bytes: a few projects each listing many long ids.
        let big = |i: usize| proto::Project {
            threads: vec!["i".repeat(4000); 2_000],
            ..project(format!("/b{i}"), 0)
        };
        let kept = projects_kept((0..10).map(big).collect());
        assert!(kept.len() < 10, "cut by bytes, kept {}", kept.len());
        // The "No project" group, last, survives the cut and stays last.
        let group = proto::Project { projectless: true, ..project("hal:no-project".into(), 1) };
        let mut many: Vec<_> =
            (0..MAX_PROJECTS + 5).map(|i| project(format!("/p{i}"), 1)).collect();
        many.push(group);
        let kept = projects_kept(many);
        assert_eq!(kept.len(), MAX_PROJECTS);
        assert!(kept.last().is_some_and(|p| p.projectless));
        assert!(kept.iter().take(MAX_PROJECTS - 1).all(|p| !p.projectless));
        assert_eq!(kept[0].path, "/p0");
    }
}
