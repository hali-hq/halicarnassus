//! Panels the fake Mac offers the phone (`Catalog::panels`): a Tasks-like
//! list for every project (a header, issues grouped by status, rows that
//! open an issue, a Back row), short Notes and Files cards for every
//! project, and Site checks and Git, which only the `website` project has
//! (so it has five project panels, more than the phone's tab bar shows,
//! while every other project has three). Usage, for the whole app, and
//! Activity, for a thread, are in `usage.rs`.

use hal_remote_proto::view::{Align, Color, EventKind, Justify, Length, NodeKind, Style, Weight};
use hal_remote_proto::{PanelOffer, PanelScope};

use super::views::Tree;

pub const TASKS: &str = "panel:fake/tasks";
pub const NOTES: &str = "panel:fake/notes";
pub const FILES: &str = "panel:fake/files";
pub const SITE_CHECKS: &str = "panel:fake.site/checks";
pub const GIT: &str = "panel:fake.site/git";
/// The app-wide one, shaped like Token usage.
pub const USAGE: &str = "panel:fake/usage";
/// A thread's own.
pub const ACTIVITY: &str = "panel:fake/activity";
/// A thread's own, on coordinators only.
pub const RUN: &str = "panel:fake/run";
/// The project Site checks belongs to (the seeded `website`).
pub const SITE: &str = "/Users/demo/website";

/// The panels, in the catalog's (title) order.
pub fn offers() -> Vec<PanelOffer> {
    let offer =
        |panel: &str, title: &str, project: Option<&str>, scope, icon: Option<&str>| PanelOffer {
            plugin: if project.is_some() { "fake.site" } else { "fake" }.into(),
            panel: panel.into(),
            title: title.into(),
            project: project.map(Into::into),
            scope,
            icon: icon.map(Into::into),
            extension_point: None,
            summary: None,
            order: None,
            threads: None,
        };
    let mut offers = vec![
        offer("activity", "Activity", None, PanelScope::Thread, Some("list")),
        offer("files", "Files", None, PanelScope::Project, Some("folder")),
        offer("git", "Git", Some(SITE), PanelScope::Project, Some("git-branch")),
        offer("notes", "Notes", None, PanelScope::Project, Some("file")),
        offer("run", "Run", None, PanelScope::Thread, Some("orchestra")),
        offer("checks", "Site checks", Some(SITE), PanelScope::Project, Some("check")),
        offer("tasks", "Tasks", None, PanelScope::Project, Some("circle-check")),
        offer("usage", "Token usage", None, PanelScope::App, Some("cpu")),
    ];
    // The interactive ones (T-egkd), in title order with the rest.
    offers.extend(super::tracker::offers());
    offers.sort_by(|a, b| a.title.cmp(&b.title));
    offers
}

/// Whether `show` mounts with `project` and `thread`, by the Mac's rule
/// ([`PanelOffer::mounts_with`]): `None` for none of [`offers`], `Err`
/// naming why not.
pub fn check(
    show: &str,
    project: Option<&str>,
    thread: Option<&str>,
) -> Option<Result<(), String>> {
    let offer = offers().into_iter().find(|o| o.reference() == show)?;
    Some(if offer.mounts_with(project, thread) {
        Ok(())
    } else {
        let (project, thread) = (project.unwrap_or("no project"), thread.unwrap_or("none"));
        Err(format!("“{show}” doesn't mount with {project} and thread {thread}"))
    })
}

struct Issue {
    id: &'static str,
    title: &'static str,
    status: &'static str,
    labels: &'static [&'static str],
}

/// Each project's issues, so the project context shows.
fn issues(project: &str) -> Vec<Issue> {
    let issue = |id, title, status, labels| Issue { id, title, status, labels };
    if project == SITE {
        vec![
            issue("T-w1ab", "Landing page hero copy", "in-progress", &["copy"]),
            issue("T-w2cd", "Signup form validation", "todo", &["forms"]),
            issue("T-w3ef", "Compress the screenshots", "todo", &[]),
            issue("T-w4gh", "Pick a font pairing", "done", &["design"]),
        ]
    } else {
        vec![
            issue("T-ex6p", "Phone: plugin panel catalog", "in-progress", &["mobile", "plugins"]),
            issue("T-egkd", "Phone: interactive plugin panels", "todo", &["mobile"]),
            issue("T-osl2", "Send to phone", "todo", &[]),
            issue("T-rbdz", "iOS app", "todo", &["ios"]),
            issue("T-7ig1", "Phone plugin views: plumbing", "done", &["mobile"]),
            issue("T-f3mp", "Phone code blocks", "done", &["mobile"]),
        ]
    }
}

const STATUSES: [(&str, &str); 3] =
    [("in-progress", "In progress"), ("todo", "Todo"), ("done", "Done")];

fn token(name: &str) -> Color {
    Color::Token(name.into())
}

fn project_name(project: Option<&str>) -> &str {
    project.and_then(|p| p.rsplit('/').next()).unwrap_or("No project")
}

/// The Tasks panel: the list, or the issue `open` with a Back row.
pub fn tasks(project: Option<&str>, open: Option<&str>) -> Tree {
    let mut t = Tree::default();
    let all = project.map(issues).unwrap_or_default();
    let title = t.text("Tasks", vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
    let sub = t.text(project_name(project), vec![Style::TextColor(token("text-muted"))]);
    let header = t.add(
        NodeKind::Container,
        vec![
            Style::FlexRow,
            Style::Items(Align::Center),
            Style::Justify(Justify::Between),
            Style::Px(16.0),
            Style::Py(12.0),
            Style::BorderB(1.0),
            Style::BorderColor(token("border")),
        ],
        vec![title, sub],
    );
    let mut body = vec![header];
    match open.and_then(|id| all.iter().find(|i| i.id == id)) {
        Some(issue) => {
            let chevron = t.add(
                NodeKind::Icon("chevron-left".into()),
                vec![Style::W(Length::Px(16.0)), Style::H(Length::Px(16.0))],
                vec![],
            );
            let label = t.text("All issues", vec![]);
            let back = t.add(
                NodeKind::Container,
                vec![
                    Style::FlexRow,
                    Style::Items(Align::Center),
                    Style::Gap(6.0),
                    Style::Px(16.0),
                    Style::MinH(Length::Px(44.0)),
                    Style::TextColor(token("accent")),
                ],
                vec![chevron, label],
            );
            t.on(back, EventKind::Click, "back");
            let id = t.text(issue.id, vec![Style::Mono, Style::TextColor(token("text-muted"))]);
            let heading = t.text(
                issue.title,
                vec![Style::FontWeight(Weight::Semibold), Style::TextSize(20.0)],
            );
            let status = STATUSES.iter().find(|(s, _)| *s == issue.status).map_or("", |s| s.1);
            let meta = t.text(
                &format!(
                    "{status} · {}",
                    if issue.labels.is_empty() {
                        "no labels".to_owned()
                    } else {
                        issue.labels.join(", ")
                    }
                ),
                vec![Style::TextColor(token("text-muted"))],
            );
            let detail = t.add(
                NodeKind::Container,
                vec![Style::FlexCol, Style::Gap(6.0), Style::Px(16.0), Style::Py(8.0)],
                vec![id, heading, meta],
            );
            body.extend([back, detail]);
        }
        None if all.is_empty() => {
            body.push(t.text("No tracker in this project.", vec![Style::P(16.0)]));
        }
        None => {
            for (status, name) in STATUSES {
                let rows: Vec<&Issue> = all.iter().filter(|i| i.status == status).collect();
                if rows.is_empty() {
                    continue;
                }
                let group = t.text(
                    &format!("{name} · {}", rows.len()),
                    vec![
                        Style::Px(16.0),
                        Style::Pt(12.0),
                        Style::Pb(4.0),
                        Style::TextSize(13.0),
                        Style::FontWeight(Weight::Semibold),
                        Style::TextColor(token("text-faint")),
                    ],
                );
                body.push(group);
                for issue in rows {
                    let id = t.text(
                        issue.id,
                        vec![
                            Style::Mono,
                            Style::TextSize(13.0),
                            Style::TextColor(token("text-muted")),
                        ],
                    );
                    let mut title_style = vec![Style::Grow(1.0), Style::Truncate];
                    if status == "done" {
                        title_style.push(Style::Strikethrough);
                        title_style.push(Style::TextColor(token("text-muted")));
                    }
                    let title = t.text(issue.title, title_style);
                    let row = t.add(
                        NodeKind::Container,
                        vec![
                            Style::FlexRow,
                            Style::Items(Align::Center),
                            Style::Gap(10.0),
                            Style::Px(16.0),
                            Style::MinH(Length::Px(44.0)),
                        ],
                        vec![id, title],
                    );
                    t.on(row, EventKind::Click, &format!("open:{}", issue.id));
                    body.push(row);
                }
            }
        }
    }
    t.add(NodeKind::Container, vec![Style::FlexCol, Style::W(Length::Fraction(1.0))], body);
    t
}

/// Links the Notes panel claims (`Catalog::links`): tapped on the phone,
/// they open it full screen with props `{"link": …}`.
pub const NOTE_LINKS: &str = "https://example.com/notes/*";

/// The Notes panel: one card, with the link it was opened for (props
/// `link`), and two rows that open a note's web page: in this panel (the
/// phone's link offer) and in the browser (`open-url`).
pub fn notes(project: Option<&str>, link: Option<&str>) -> Tree {
    let body = match link {
        Some(link) => format!("Opened for {link}, in {}.", project_name(project)),
        None => format!("Scratch notes for {}.", project_name(project)),
    };
    let mut t = card("Notes", &body);
    let root = t.nodes.len() as u32 - 1;
    for (label, action) in
        [("Open note 7 here", "notes:open"), ("Open note 7 in the browser", "notes:browser")]
    {
        let row =
            t.text(label, vec![Style::MinH(Length::Px(44.0)), Style::TextColor(token("accent"))]);
        t.on(row, EventKind::Click, action);
        t.nodes[root as usize].children.push(row);
    }
    t
}

/// The Files panel: one card.
pub fn files(project: Option<&str>) -> Tree {
    card("Files", &format!("The files in {}, one day. Nothing to tap here.", project_name(project)))
}

/// The Git panel (the website project's own): one card.
pub fn git() -> Tree {
    card("Git", "main is 2 commits ahead of origin. Nothing to tap here.")
}

/// A titled card with a line of muted text.
pub fn card(title: &str, body: &str) -> Tree {
    let mut t = Tree::default();
    let title = t.text(title, vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
    let text = t.text(body, vec![Style::TextColor(token("text-muted"))]);
    t.add(
        NodeKind::Container,
        vec![
            Style::FlexCol,
            Style::Gap(8.0),
            Style::M(16.0),
            Style::P(16.0),
            Style::Rounded(8.0),
            Style::Bg(token("surface-raised")),
        ],
        vec![title, text],
    );
    t
}

/// Site checks (the website project's own panel): three results.
pub fn site_checks() -> Tree {
    let mut t = Tree::default();
    let title =
        t.text("Site checks", vec![Style::FontWeight(Weight::Semibold), Style::TextSize(17.0)]);
    let mut rows = vec![title];
    for (name, ok) in [("Links", true), ("Lighthouse", true), ("Spelling", false)] {
        let mark = t.add(
            NodeKind::Icon(if ok { "check" } else { "x" }.into()),
            vec![
                Style::W(Length::Px(16.0)),
                Style::H(Length::Px(16.0)),
                Style::TextColor(token(if ok { "success" } else { "danger" })),
            ],
            vec![],
        );
        let label = t.text(name, vec![]);
        rows.push(t.add(
            NodeKind::Container,
            vec![
                Style::FlexRow,
                Style::Items(Align::Center),
                Style::Gap(8.0),
                Style::MinH(Length::Px(44.0)),
            ],
            vec![mark, label],
        ));
    }
    t.add(NodeKind::Container, vec![Style::FlexCol, Style::P(16.0)], rows);
    t
}
