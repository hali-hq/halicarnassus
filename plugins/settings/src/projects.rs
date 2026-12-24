//! Settings → Projects: per-project display name, icon & initials, default
//! provider, model, and reasoning effort for new parentless threads, its
//! extra folders, and when its inactive background threads are archived.

use hal_sdk::{
    interests::{self, Interest, Topic},
    models::{self, Providers},
    *,
};

use super::{auto_archive, field, note};

pub(crate) const NAME_INPUT: &str = "project-name-input";
pub(crate) const INITIALS_INPUT: &str = "project-initials-input";
pub(crate) const SYNC_FIELDS: &str = "proj-sync-fields";
pub(crate) const ICON_PICK: &str = "proj-icon:";
/// `pick-folder` token for an extra folder: this, then the project's path.
pub(crate) const FOLDER_PICK: &str = "proj-folder:";

const FALLBACK_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Default)]
pub(crate) struct ProjectsUi {
    /// Currently selected project path (empty: first open project).
    pub(crate) selected: String,
    /// Last view id we mounted in (to re-fill inputs when Settings reopens).
    view_id: Option<u64>,
    /// Project path the inputs were last synced for.
    synced_for: Option<String>,
    /// Uncommitted edits in the Display name field.
    name_typed: Option<String>,
    /// Uncommitted edits in the Initials field.
    initials_typed: Option<String>,
    /// Asking confirmation before archiving the selected project.
    confirm_archive: bool,
    /// Why the last save failed, if any.
    error: Option<String>,
}

impl ProjectsUi {
    /// Jump directly to `path` (e.g. from the sidebar's "Project settings…").
    pub(crate) fn select(&mut self, path: String) {
        self.select_with(path, Self::flush_inputs);
    }

    /// Switch selection to `path`, running `flush` against the previous project first.
    fn select_with(&mut self, path: String, flush: impl FnOnce(&mut Self)) {
        if self.selected != path {
            flush(self);
            self.selected = path;
            self.synced_for = None;
            self.confirm_archive = false;
            self.error = None;
        }
    }

    pub(crate) fn render(&mut self, view: &ViewInfo, hl: Option<&str>) -> El {
        // Only watch Threads and Models while the Projects section is on screen.
        interests::subscribe_view(
            view.id,
            &[
                Interest::all(Topic::Threads),
                Interest::all(Topic::Models),
                Interest::all(Topic::Settings),
            ],
        );
        let projects = host::projects();
        if projects.is_empty() {
            return div()
                .size_full()
                .p(18.)
                .flex_col()
                .gap(12.)
                .child(note(
                    "No projects are open yet. Open a folder to configure its display name, icon, \
                     and default provider, model and reasoning effort.",
                ))
                .child(
                    div().flex_row().child(button("Open folder…").on_click("proj-open-folder")),
                );
        }
        let project = projects.iter().find(|p| p.path == self.selected).unwrap_or(&projects[0]);
        if self.selected != project.path {
            self.selected = project.path.clone();
            self.synced_for = None;
            self.confirm_archive = false;
        }
        if self.view_id != Some(view.id)
            || self.synced_for.as_deref() != Some(project.path.as_str())
        {
            self.view_id = Some(view.id);
            self.synced_for = Some(project.path.clone());
            self.name_typed = None;
            self.initials_typed = None;
            self.error = None;
            host::set_timer(30, SYNC_FIELDS);
        }

        let all_saved = host::all_project_settings();
        let saved = host::get_project_settings(&project.path);
        let providers_list = host::providers();
        let providers =
            Providers::new(providers_list.iter().map(|p| (p.id.clone(), p.name.clone())));
        let all_models = host::models();

        let picker = render_picker(&projects, project, &all_saved);
        let header = render_header(project, &saved);
        let name_section = render_name_section(project, &saved, hl);
        let icon_section = render_icon_section(project, &saved, hl);
        let folders_section = render_folders(&host::project_folders(&project.path), hl);
        let defaults_section =
            render_defaults(&saved, &providers_list, &providers, &all_models, hl);
        let auto_archive_section = render_auto_archive(&saved, hl);
        let secrets_section = render_secrets(project, hl);
        let archive_section = render_archive(project, self.confirm_archive);

        div()
            .size_full()
            .scroll_y()
            .p(18.)
            .flex_col()
            .gap(16.)
            .child(picker)
            .child(header)
            .when_some(self.error.clone(), |d, err| {
                d.child(text(err).text_xs().text_color("danger"))
            })
            .child(name_section)
            .child(icon_section)
            .child(div().h(1.).flex_none().bg("border"))
            .child(folders_section)
            .child(div().h(1.).flex_none().bg("border"))
            .child(defaults_section)
            .child(div().h(1.).flex_none().bg("border"))
            .child(auto_archive_section)
            .child(div().h(1.).flex_none().bg("border"))
            .when_some(secrets_section, |d, s| {
                d.child(s).child(div().h(1.).flex_none().bg("border"))
            })
            .child(archive_section)
    }

    // ---- Events -------------------------------------------------------------

    pub(crate) fn input_changed(&mut self, id: &str, text: &str) -> bool {
        if id == NAME_INPUT {
            self.name_typed = Some(text.to_owned());
            self.error = None;
            return true;
        }
        if id == INITIALS_INPUT {
            self.initials_typed = Some(text.to_owned());
            self.error = None;
            return true;
        }
        false
    }

    pub(crate) fn input_commit(&mut self, id: &str) -> bool {
        if id == NAME_INPUT {
            self.apply_name();
            return true;
        }
        if id == INITIALS_INPUT {
            self.apply_initials();
            return true;
        }
        false
    }

    pub(crate) fn timer(&mut self, token: &str) -> bool {
        if token != SYNC_FIELDS {
            return false;
        }
        if !self.selected.is_empty() {
            let saved = host::get_project_settings(&self.selected);
            host::set_input_text(NAME_INPUT, saved.name.as_deref().unwrap_or(""));
            host::set_input_text(INITIALS_INPUT, saved.initials.as_deref().unwrap_or(""));
            self.name_typed = None;
            self.initials_typed = None;
        }
        true
    }

    pub(crate) fn files_picked(&mut self, token: &str, paths: &[String]) -> bool {
        // Keyed by the project it was asked for, which may no longer be the
        // one shown.
        if let Some(project) = token.strip_prefix(FOLDER_PICK) {
            if let Some(folder) = paths.first() {
                let mut folders = host::project_folders(project);
                folders.push(folder.clone());
                self.error = host::set_project_folders(project, &folders).err();
            }
            return true;
        }
        let Some(project) = token.strip_prefix(ICON_PICK) else { return false };
        if let Some(image) = paths.first() {
            host::set_project_icon(project, Some(image));
        }
        true
    }

    pub(crate) fn action(&mut self, name: &str, arg: &str) -> bool {
        match name {
            "proj-open-folder" => host::open_folder(),
            "proj-select" => self.select(arg.to_owned()),
            "proj-reset-name" => {
                self.update_selected(|s| s.name = None);
                host::set_input_text(NAME_INPUT, "");
                self.name_typed = None;
            }
            "proj-reset-initials" => {
                self.update_selected(|s| s.initials = None);
                host::set_input_text(INITIALS_INPUT, "");
                self.initials_typed = None;
            }
            "proj-pick-icon" => {
                if !self.selected.is_empty() {
                    host::pick_files(&format!("{ICON_PICK}{}", self.selected), false);
                }
            }
            "proj-add-folder" => {
                if !self.selected.is_empty() {
                    let token = format!("{FOLDER_PICK}{}", self.selected);
                    host::pick_folder(&token, "Add an extra folder");
                }
            }
            "proj-remove-folder" => {
                if !self.selected.is_empty() {
                    let mut folders = host::project_folders(&self.selected);
                    folders.retain(|f| f != arg);
                    self.error = host::set_project_folders(&self.selected, &folders).err();
                }
            }
            "proj-reset-icon" => {
                if !self.selected.is_empty() {
                    host::set_project_icon(&self.selected, None);
                }
            }
            "proj-reset-all" => {
                if !self.selected.is_empty() {
                    let path = self.selected.clone();
                    host::set_project_icon(&path, None);
                    self.error = host::set_project_settings(&path, &ProjectSettings::default())
                        .and_then(|()| host::set_project_folders(&path, &[]))
                        .err();
                    host::set_input_text(NAME_INPUT, "");
                    host::set_input_text(INITIALS_INPUT, "");
                    self.name_typed = None;
                    self.initials_typed = None;
                }
            }
            "proj-provider" => {
                let all_models = host::models();
                let providers = Providers::load();
                let next = (!arg.is_empty()).then(|| arg.to_owned());
                self.update_selected(|s| {
                    s.provider.clone_from(&next);
                    match &next {
                        None => s.model = None,
                        Some(pid) => {
                            let same_provider =
                                s.model.as_deref().and_then(|m| providers.provider_id(m))
                                    == Some(pid.as_str());
                            if !same_provider {
                                s.model = None;
                            }
                            prune_incompatible_effort(s, &all_models, &providers);
                        }
                    }
                });
            }
            "proj-model" => {
                let all_models = host::models();
                let providers = Providers::load();
                let next = (!arg.is_empty()).then(|| arg.to_owned());
                self.update_selected(|s| {
                    s.model.clone_from(&next);
                    if let Some(ref m) = next
                        && let Some(pid) = providers.provider_id(m)
                    {
                        s.provider = Some(pid.to_owned());
                    }
                    prune_incompatible_effort(s, &all_models, &providers);
                });
            }
            "proj-effort" => {
                let next = (!arg.is_empty()).then(|| arg.to_owned());
                self.update_selected(|s| s.effort = next);
            }
            "proj-auto-archive" => {
                let next = if arg.is_empty() { None } else { arg.parse().ok() };
                self.update_selected(|s| s.auto_archive_hours = next);
            }
            "proj-archive" => {
                let empty = host::projects()
                    .into_iter()
                    .find(|p| p.path == self.selected)
                    .is_none_or(|p| p.threads.is_empty());
                if empty && !self.selected.is_empty() {
                    let path = std::mem::take(&mut self.selected);
                    self.synced_for = None;
                    host::remove_project(&path);
                } else {
                    self.confirm_archive = true;
                }
            }
            "proj-archive-cancel" => self.confirm_archive = false,
            "proj-archive-confirmed" => {
                self.confirm_archive = false;
                if !self.selected.is_empty() {
                    let path = std::mem::take(&mut self.selected);
                    self.synced_for = None;
                    host::remove_project(&path);
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn flush_inputs(&mut self) {
        self.apply_name();
        self.apply_initials();
    }

    fn apply_name(&mut self) {
        let Some(typed) = self.name_typed.take() else { return };
        let value = typed.trim();
        let next = (!value.is_empty()).then(|| value.to_owned());
        self.update_selected(|s| s.name = next);
    }

    fn apply_initials(&mut self) {
        let Some(typed) = self.initials_typed.take() else { return };
        let cleaned: String = typed.trim().chars().take(3).collect::<String>().to_uppercase();
        let next = (!cleaned.is_empty()).then_some(cleaned);
        self.update_selected(|s| s.initials.clone_from(&next));
        host::set_input_text(INITIALS_INPUT, next.as_deref().unwrap_or(""));
    }

    fn update_selected(&mut self, mutate: impl FnOnce(&mut ProjectSettings)) {
        if self.selected.is_empty() {
            return;
        }
        let mut settings = host::get_project_settings(&self.selected);
        mutate(&mut settings);
        self.error = host::set_project_settings(&self.selected, &settings).err();
    }
}

fn render_picker(
    projects: &[Project],
    current: &Project,
    all_saved: &[(String, ProjectSettings)],
) -> El {
    let initials_for = |path: &str| -> Option<&str> {
        all_saved.iter().find(|(p, _)| p == path).and_then(|(_, s)| s.initials.as_deref())
    };
    let has_override = |p: &Project| -> bool {
        p.icon_picked || all_saved.iter().any(|(path, s)| path == &p.path && !is_empty_settings(s))
    };
    div().flex_row().flex_wrap().gap(6.).children(projects.iter().map(|p| {
        let on = p.path == current.path;
        let custom_init = initials_for(&p.path);
        let customized = has_override(p);
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(9.)
            .py(5.)
            .rounded(8.)
            .border_1()
            .text_sm()
            .border_color(if on { "accent" } else { "border" })
            .when(on, |d| d.bg("accent-soft").text_color("text"))
            .when(!on, |d| d.text_color("text-muted"))
            .hover(|d| d.bg("surface-hover").text_color("text"))
            .on_click(action("proj-select", &p.path))
            .child(project_icon_with_initials(
                &p.name,
                custom_init,
                project_icon_image(p, custom_init),
                16.,
            ))
            .child(text(p.name.clone()).nowrap())
            .when(customized, |d| {
                d.child(div().size(5.).rounded_full().bg("accent").tooltip("Customized"))
            })
    }))
}

fn render_header(project: &Project, saved: &ProjectSettings) -> El {
    let preview_initials = saved.initials.as_deref();
    let preview_img = project_icon_image(project, preview_initials);
    let any_customized = project.icon_picked || !is_empty_settings(saved);
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .p(12.)
        .rounded(10.)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(project_icon_with_initials(&project.name, preview_initials, preview_img, 36.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(project.name.clone()).text_base().semibold().truncate())
                .child(text(tilde(&project.path)).text_xs().text_color("text-faint").truncate()),
        )
        .when(any_customized, |d| {
            d.child(
                subtle_button("Reset all", "proj-reset-all")
                    .tooltip("Reset name, icon, initials, and default model for this project"),
            )
        })
}

fn render_name_section(project: &Project, saved: &ProjectSettings, hl: Option<&str>) -> El {
    let folder = folder_basename(&project.path);
    div()
        .flex_col()
        .gap(6.)
        .child(settings_heading("Display name", hl == Some("project-name")))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(field(text_input(NAME_INPUT, &folder).max_lines(1)).flex_1().min_w_0())
                .when(saved.name.is_some(), |d| d.child(subtle_button("Reset", "proj-reset-name"))),
        )
        .child(note(
            "Shown in the sidebar, workspace tabs, and composer. Leave blank to use the folder name.",
        ))
}

fn render_icon_section(project: &Project, saved: &ProjectSettings, hl: Option<&str>) -> El {
    let auto_initials = project_initials(&project.name);
    let preview_initials = saved.initials.as_deref();
    let preview_img = project_icon_image(project, preview_initials);
    let icon_status = if project.icon_picked {
        "Custom image"
    } else if preview_initials.is_some() {
        "Custom initials"
    } else if project.icon.is_some() {
        "Repository logo"
    } else {
        "Auto initials"
    };
    div()
        .flex_col()
        .gap(8.)
        .child(settings_heading("Icon & initials", hl == Some("project-icon")))
        .child(
            div()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(10.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .child(project_icon_with_initials(
                            &project.name,
                            preview_initials,
                            preview_img,
                            32.,
                        ))
                        .child(
                            div()
                                .flex_col()
                                .gap(2.)
                                .child(text(icon_status).text_sm().text_color("text"))
                                .child(
                                    div()
                                        .flex_row()
                                        .items_center()
                                        .gap(6.)
                                        .child(subtle_button("Choose image…", "proj-pick-icon"))
                                        .when(project.icon_picked, |d| {
                                            d.child(subtle_button("Reset image", "proj-reset-icon"))
                                        }),
                                ),
                        ),
                )
                .child(div().w(1.).h(32.).bg("border"))
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .child(text("Initials").text_xs().text_color("text-muted"))
                        .child(
                            field(text_input(INITIALS_INPUT, &auto_initials).max_lines(1)).w(64.),
                        )
                        .when(saved.initials.is_some(), |d| {
                            d.child(subtle_button("Reset", "proj-reset-initials"))
                        }),
                ),
        )
        .child(note(if project.icon_picked {
            "Clear the custom image to show initials."
        } else {
            "Up to 3 characters. Overrides the repository logo and auto-derived initials."
        }))
}

fn render_defaults(
    saved: &ProjectSettings,
    providers_list: &[ProviderInfo],
    providers: &Providers,
    all_models: &[ModelInfo],
    hl: Option<&str>,
) -> El {
    let selected_provider = saved
        .provider
        .as_deref()
        .or_else(|| saved.model.as_deref().and_then(|m| providers.provider_id(m)));

    let mut provider_chips = vec![chip(
        "Global default",
        None,
        selected_provider.is_none(),
        false,
        action("proj-provider", ""),
    )];
    let facts = models::Facts::load();
    let mut listed_ids: Vec<&str> = Vec::with_capacity(providers_list.len());
    for p in providers_list {
        listed_ids.push(p.id.as_str());
        let usable = p.enabled && p.available;
        let label = if !p.enabled {
            format!("{} (off)", p.name)
        } else if !p.available {
            format!("{} (unavailable)", p.name)
        } else {
            p.name.clone()
        };
        provider_chips.push(chip(
            &label,
            Some(facts.icon(&p.id)),
            selected_provider == Some(p.id.as_str()),
            !usable,
            action("proj-provider", &p.id),
        ));
    }
    if let Some(pid) = selected_provider
        && !listed_ids.contains(&pid)
    {
        provider_chips.push(chip(
            &format!("{pid} (unavailable)"),
            Some(facts.icon(pid)),
            true,
            true,
            action("proj-provider", pid),
        ));
    }

    let unavailable_warning = selected_provider.and_then(|pid| {
        let info = providers_list.iter().find(|p| p.id == pid);
        if info.is_some_and(|p| p.enabled && p.available) {
            return None;
        }
        let name = info.map_or(pid, |p| p.name.as_str());
        Some(format!(
            "{name} is currently unavailable or disabled. New parentless threads in this \
             project will fall back to your global default or the first available provider."
        ))
    });

    div()
        .flex_col()
        .gap(12.)
        .child(settings_heading("New thread defaults", hl == Some("project-defaults")))
        .child(note(
            "Used for new parentless threads in this project, including background starts and \
             new worktrees. Explicit launch options win, and child threads inherit from their parent.",
        ))
        .child(
            div()
                .flex_col()
                .gap(6.)
                .child(text("Provider").text_xs().medium().text_color("text-muted"))
                .child(div().flex_row().flex_wrap().gap(6.).children(provider_chips)),
        )
        .when_some(unavailable_warning, |d, msg| {
            d.child(text(msg).text_xs().text_color("warning"))
        })
        .when_some(selected_provider, |d, pid| {
            d.child(render_model_section(pid, saved, all_models, providers))
        })
        .child(render_effort_section(saved, all_models, providers))
}

fn render_model_section(
    pid: &str,
    saved: &ProjectSettings,
    all_models: &[ModelInfo],
    providers: &Providers,
) -> El {
    let mut options: Vec<(String, String)> = vec![(String::new(), "Provider default".to_owned())];
    let mut seen_saved = saved.model.is_none();
    for m in models::latest(all_models, saved.model.as_deref(), providers) {
        if providers.provider_id(&m.value).unwrap_or(models::CLAUDE) != pid {
            continue;
        }
        let id = models::model_id(m, providers);
        if saved.model.as_deref() == Some(id.as_str())
            || saved.model.as_deref() == Some(m.value.as_str())
        {
            seen_saved = true;
        }
        options.push((id, m.display_name.clone()));
    }
    if !seen_saved && let Some(ref saved_model) = saved.model {
        let (_, label) = models::selected_model_name(Some(saved_model), all_models, providers);
        options.push((saved_model.clone(), label));
    }
    let current_model = saved.model.as_deref().unwrap_or("");
    div().flex_col().gap(6.).child(text("Model").text_xs().medium().text_color("text-muted")).child(
        div().flex_row().flex_wrap().gap(6.).children(options.into_iter().map(|(value, label)| {
            let on = value == current_model;
            chip(&label, None, on, false, action("proj-model", &value))
        })),
    )
}

fn render_effort_section(
    saved: &ProjectSettings,
    all_models: &[ModelInfo],
    providers: &Providers,
) -> El {
    let levels = effort_options_for(saved, all_models, providers);
    div()
        .flex_col()
        .gap(6.)
        .child(text("Reasoning effort").text_xs().medium().text_color("text-muted"))
        .child(match levels {
            EffortChoices::Unsupported => div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(note("This model does not support reasoning effort."))
                .when(saved.effort.is_some(), |d| {
                    d.child(subtle_button("Clear", action("proj-effort", "")))
                }),
            EffortChoices::Levels(levels) => {
                let current = saved.effort.as_deref().unwrap_or("");
                let mut chips = vec![chip(
                    "Global default",
                    None,
                    current.is_empty(),
                    false,
                    action("proj-effort", ""),
                )];
                for level in levels {
                    let on = current == level;
                    chips.push(chip(
                        &effort_label(&level),
                        None,
                        on,
                        false,
                        action("proj-effort", &level),
                    ));
                }
                div().flex_row().flex_wrap().gap(6.).children(chips)
            }
        })
}

/// Its extra folders, each with Remove, and Add folder….
fn render_folders(folders: &[String], hl: Option<&str>) -> El {
    let rows = folders.iter().map(|folder| {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon("folder").size(13.).text_color("text-muted").flex_none())
            .child(
                text(tilde(folder))
                    .text_sm()
                    .text_color("text")
                    .truncate()
                    .flex_1()
                    .min_w_0()
                    .tooltip(folder.clone()),
            )
            .child(subtle_button("Remove", action("proj-remove-folder", folder)))
    });
    div()
        .flex_col()
        .gap(8.)
        .child(settings_heading("Extra folders", hl == Some("project-folders")))
        .children(rows)
        .child(div().flex_row().child(subtle_button("Add folder…", "proj-add-folder")))
        .child(note(
            "Agents in this project's threads can read and edit these folders too, from their \
             next session. New worktree leaves it to the agent where to make one.",
        ))
}

/// When the project's inactive background threads are archived: as Settings → Sessions
/// says, never, or after a delay of its own.
fn render_auto_archive(saved: &ProjectSettings, hl: Option<&str>) -> El {
    let global = host::get_auto_archive();
    let inherited = if global.enabled {
        format!("Global default (after {})", auto_archive::label(global.hours))
    } else {
        "Global default (off)".to_owned()
    };
    let own = saved.auto_archive_hours;
    let mut options: Vec<(Option<u32>, String)> =
        vec![(None, inherited), (Some(0), "Never".to_owned())];
    options.extend(auto_archive::PRESETS.iter().map(|&h| (Some(h), auto_archive::label(h))));
    // One set elsewhere (by hand, or an older list) still shows as picked.
    if let Some(h) = own.filter(|h| *h > 0 && !auto_archive::PRESETS.contains(h)) {
        options.push((Some(h), auto_archive::label(h)));
    }
    div()
        .flex_col()
        .gap(12.)
        .child(settings_heading(
            "Archive inactive worker threads",
            hl == Some("project-auto-archive"),
        ))
        .child(note(
            "This project's background threads (the ones agents and schedules start, and any you \
             move to the background) are archived after this long with nothing happening in them. \
             Your other conversations stay until you archive them.",
        ))
        .child(div().flex_row().flex_wrap().gap(6.).children(options.into_iter().map(
            |(value, label)| {
                let arg = value.map(|h| h.to_string()).unwrap_or_default();
                let act = action("proj-auto-archive", &arg);
                chip(&label, None, value == own, false, act)
            },
        )))
}

/// The project's secret names, each with Delete: the Secrets panel's list,
/// mounted for this project. None while that plugin isn't loaded.
fn render_secrets(project: &Project, hl: Option<&str>) -> Option<El> {
    const SECRETS: &str = "hal.secrets";
    plugin_loaded(SECRETS).then(|| {
        let panel = Ref::panel(format!("{SECRETS}/main")).as_string();
        div()
            .flex_col()
            .gap(12.)
            .child(settings_heading("Secrets", hl == Some("project-secrets")))
            .child(note(
                "Tokens and passwords agents asked for in this project's threads. Delete one \
                 and agents ask again.",
            ))
            .child(
                mount(panel, "project-secrets", props(&[("scope", &project.path)]))
                    .h_auto()
                    .flex_none(),
            )
    })
}

fn render_archive(project: &Project, confirm_archive: bool) -> El {
    if !confirm_archive {
        return div()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(12.)
            .child(
                div()
                    .flex_1()
                    .min_w(0.)
                    .flex_col()
                    .gap(2.)
                    .child(text("Archive project").text_sm().text_color("text"))
                    .child(note(
                        "Removes the project from the sidebar and archives its threads. \
                         Saved project settings are kept if you open it again.",
                    )),
            )
            .child(subtle_button("Archive project", "proj-archive").flex_none());
    }
    let count = project.threads.len();
    let detail = if count == 0 {
        "This project has no threads and will be removed from the sidebar.".to_owned()
    } else if count == 1 {
        "Its thread will be archived (running turns will stop); restoring it brings the project back."
            .to_owned()
    } else {
        format!(
            "Its {count} threads will be archived (running turns will stop); restoring one brings the project back."
        )
    };
    div()
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(8.)
        .bg("surface")
        .border_1()
        .border_color("border-strong")
        .child(text(format!("Archive {}?", project.name)).text_sm().semibold().text_color("text"))
        .child(note(&detail))
        .child(
            div().flex_row().gap(8.).child(subtle_button("Cancel", "proj-archive-cancel")).child(
                div()
                    .px(10.)
                    .py(5.)
                    .rounded(6.)
                    .text_xs()
                    .medium()
                    .text_color("danger")
                    .border_1()
                    .border_color("danger")
                    .hover(|s| s.bg("surface-hover"))
                    .on_click("proj-archive-confirmed")
                    .child("Archive"),
            ),
        )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EffortChoices {
    /// Selected model explicitly declares no effort levels.
    Unsupported,
    /// Available effort level ids, in order.
    Levels(Vec<String>),
}

/// Effort levels offered for a project's current `(provider, model)` choice.
pub(crate) fn effort_options_for(
    saved: &ProjectSettings,
    all_models: &[ModelInfo],
    providers: &Providers,
) -> EffortChoices {
    if let Some(ref model_id_str) = saved.model
        && let Some(m) = all_models
            .iter()
            .find(|m| m.value == *model_id_str || models::model_id(m, providers) == *model_id_str)
    {
        return if m.effort_levels.is_empty() {
            EffortChoices::Unsupported
        } else {
            EffortChoices::Levels(m.effort_levels.clone())
        };
    }

    let mut levels: Vec<String> = Vec::new();
    let mut matched_any = false;
    let target_provider = saved
        .provider
        .as_deref()
        .or_else(|| saved.model.as_deref().and_then(|m| providers.provider_id(m)));

    for m in all_models {
        if let Some(pid) = target_provider
            && providers.provider_id(&m.value).unwrap_or(models::CLAUDE) != pid
        {
            continue;
        }
        matched_any = true;
        for level in &m.effort_levels {
            if !levels.contains(level) {
                levels.push(level.clone());
            }
        }
    }

    if matched_any && levels.is_empty() {
        return EffortChoices::Unsupported;
    }
    if levels.is_empty() {
        levels = FALLBACK_EFFORTS.iter().map(|l| (*l).to_owned()).collect();
    }
    EffortChoices::Levels(levels)
}

fn prune_incompatible_effort(
    saved: &mut ProjectSettings,
    all_models: &[ModelInfo],
    providers: &Providers,
) {
    let Some(ref effort) = saved.effort else { return };
    match effort_options_for(saved, all_models, providers) {
        EffortChoices::Unsupported => saved.effort = None,
        EffortChoices::Levels(levels) if !levels.contains(effort) => saved.effort = None,
        EffortChoices::Levels(_) => {}
    }
}

fn is_empty_settings(s: &ProjectSettings) -> bool {
    s.name.is_none()
        && s.initials.is_none()
        && s.provider.is_none()
        && s.model.is_none()
        && s.effort.is_none()
        && s.auto_archive_hours.is_none()
}

fn chip(label: &str, glyph: Option<&str>, on: bool, dimmed: bool, act: String) -> El {
    let mut c = ui::chip(label).selected(on).dimmed(dimmed).on_click(act);
    if let Some(g) = glyph {
        c = c.icon(g);
    }
    c.into_el()
}

fn subtle_button(label: &str, act: impl Into<String>) -> El {
    div()
        .px(10.)
        .py(5.)
        .rounded(6.)
        .border_1()
        .border_color("border")
        .text_xs()
        .text_color("text-muted")
        .hover(|s| s.bg("surface-hover").text_color("text"))
        .on_click(act.into())
        .child(label.to_owned())
}

fn effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

fn folder_basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

fn tilde(path: &str) -> String {
    let home = host::home_dir();
    match path.strip_prefix(home.trim_end_matches('/')) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(value: &str, name: &str, efforts: &[&str]) -> ModelInfo {
        ModelInfo {
            value: value.into(),
            display_name: name.into(),
            description: String::new(),
            effort_levels: efforts.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    #[test]
    fn effort_options_follow_selected_model_and_provider() {
        let providers = Providers::new([
            ("hal.claude".into(), "Claude".into()),
            ("hal.codex".into(), "Codex".into()),
            ("hal.local".into(), "Local".into()),
        ]);
        let all = vec![
            model("hal.claude:claude-opus-5-5", "Opus 5.5", &["low", "medium", "high", "max"]),
            model("hal.claude:claude-haiku-5-5", "Haiku 5.5", &[]),
            model("hal.codex:gpt-5.4", "GPT-5.4", &["low", "high", "xhigh"]),
            model("hal.local:qwen3", "Qwen 3", &["thinking", "quick"]),
        ];

        // Model with no effort support.
        let s = ProjectSettings {
            provider: Some("hal.claude".into()),
            model: Some("hal.claude:claude-haiku-5-5".into()),
            ..Default::default()
        };
        assert_eq!(effort_options_for(&s, &all, &providers), EffortChoices::Unsupported);

        // Local provider: offers thinking & quick.
        let s = ProjectSettings { provider: Some("hal.local".into()), ..Default::default() };
        assert_eq!(
            effort_options_for(&s, &all, &providers),
            EffortChoices::Levels(vec!["thinking".into(), "quick".into()])
        );

        // Codex provider: offers low, high, xhigh.
        let s = ProjectSettings { provider: Some("hal.codex".into()), ..Default::default() };
        assert_eq!(
            effort_options_for(&s, &all, &providers),
            EffortChoices::Levels(vec!["low".into(), "high".into(), "xhigh".into()])
        );

        // Global default: union across enabled models.
        let s = ProjectSettings::default();
        assert_eq!(
            effort_options_for(&s, &all, &providers),
            EffortChoices::Levels(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "max".into(),
                "xhigh".into(),
                "thinking".into(),
                "quick".into(),
            ])
        );
    }

    #[test]
    fn pruning_drops_effort_when_switching_to_incompatible_model() {
        let providers = Providers::new([
            ("hal.codex".into(), "Codex".into()),
            ("hal.claude".into(), "Claude".into()),
        ]);
        let all = vec![
            model("hal.codex:gpt-5.4", "GPT-5.4", &["low", "high", "xhigh"]),
            model("hal.claude:claude-haiku-5-5", "Haiku 5.5", &[]),
        ];
        let mut s = ProjectSettings {
            provider: Some("hal.claude".into()),
            model: Some("hal.claude:claude-haiku-5-5".into()),
            effort: Some("xhigh".into()),
            ..Default::default()
        };
        prune_incompatible_effort(&mut s, &all, &providers);
        assert_eq!(s.effort, None);

        let mut s = ProjectSettings {
            provider: Some("hal.codex".into()),
            model: Some("hal.codex:gpt-5.4".into()),
            effort: Some("high".into()),
            ..Default::default()
        };
        prune_incompatible_effort(&mut s, &all, &providers);
        assert_eq!(s.effort.as_deref(), Some("high"));
    }

    #[test]
    fn select_flushes_pending_edits_before_switching_projects() {
        let mut ui = ProjectsUi {
            selected: "/repo/a".into(),
            synced_for: Some("/repo/a".into()),
            name_typed: Some("Repo A Renamed".into()),
            initials_typed: Some("RA".into()),
            confirm_archive: true,
            error: Some("previous error".into()),
            ..ProjectsUi::default()
        };
        let mut flushed_for = None;
        let mut flushed_name = None;
        let mut flushed_initials = None;

        ui.select_with("/repo/b".into(), |this| {
            flushed_for = Some(this.selected.clone());
            flushed_name = this.name_typed.take();
            flushed_initials = this.initials_typed.take();
        });

        assert_eq!(flushed_for.as_deref(), Some("/repo/a"));
        assert_eq!(flushed_name.as_deref(), Some("Repo A Renamed"));
        assert_eq!(flushed_initials.as_deref(), Some("RA"));
        assert_eq!(ui.selected, "/repo/b");
        assert_eq!(ui.synced_for, None);
        assert!(!ui.confirm_archive);
        assert_eq!(ui.error, None);

        // Selecting the already-selected project is a no-op and does not flush or reset.
        ui.synced_for = Some("/repo/b".into());
        ui.select_with("/repo/b".into(), |_| panic!("same project should not flush"));
        assert_eq!(ui.synced_for.as_deref(), Some("/repo/b"));
    }
}
