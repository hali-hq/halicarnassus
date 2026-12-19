//! Phone and tablet layouts for Usage allowance (`FormFactor::Phone | FormFactor::Tablet`).
//!
//! Purpose-built for touch screens rather than squeezing the desktop tab:
//! - Single column on phones (`< 600 dp`), two balanced columns on tablets and
//!   the Fold's inner screen (`>= 600 dp` or `FormFactor::Tablet`).
//! - Every interactive control meets the 44 px touch target minimum.
//! - Nothing hover-only: badge details appear inline, no tooltips or key hints.
//! - Resets are strictly read-only (`"Reset on your Mac"` with grouped counts);
//!   Refresh, Retry, Check now, fold/unfold, and provider filtering work.

use std::collections::HashSet;

use hal_sdk::{
    allowance::{self, Attempt, Balance, Bucket, Emitted, Group, OfferKind, Resets, State},
    *,
};

use super::{
    SourceKey,
    model::{
        AttemptDisplay, OfferCopy, ProviderGroup, SummaryPill, attempt_outcome,
        balance_refill_text, balance_row_labels, balance_window_passed, bucket_refill_text,
        build_summary_pills, encode_args, groups_status, level_color, normalize_provider,
        offer_default_name, origin_label, source_key, sources_status,
    },
    resets::{GroupedOffer, count_label, group_offers},
};
use crate::phone::WIDE_WIDTH;

/// Determine whether a phone/tablet view has room for the two-column layout.
pub(crate) fn is_wide_touch(view: &ViewInfo) -> bool {
    if view.width > 0. {
        f64::from(view.width) >= WIDE_WIDTH
    } else {
        view.form_factor == FormFactor::Tablet
    }
}

/// Top utility bar for the standalone `hal.usage/allowance` drawer entry.
/// Does not repeat the `"Allowance"` title already shown in the phone top bar.
pub(crate) fn phone_allowance_header(groups: &[ProviderGroup], now: u64, wide: bool) -> El {
    let (any_refreshing, latest_fetched) = groups_status(groups);
    let pad_x: f32 = if wide { 16. } else { 12. };

    let status = if any_refreshing {
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(spinner())
            .child(text("Refreshing…").text_size(13.).text_color("text-muted"))
    } else if let Some(at) = latest_fetched {
        text(format!("Updated {}", allowance::age(at, now))).text_size(13.).text_color("text-faint")
    } else if !groups.is_empty() {
        let n = groups.len();
        let word = if n == 1 { "provider" } else { "providers" };
        text(format!("{n} {word}")).text_size(13.).text_color("text-faint")
    } else {
        text("No sources").text_size(13.).text_color("text-faint")
    };

    div()
        .flex_none()
        .w_full()
        .min_h(52.)
        .px(pad_x)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .flex_row()
        .items_center()
        .gap(8.)
        .child(div().flex_1().min_w_0().child(status))
        .when(!groups.is_empty() && !any_refreshing, |d| {
            d.child(
                div()
                    .flex_none()
                    .min_h(44.)
                    .min_w(44.)
                    .px(14.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color("border")
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_size(13.)
                    .medium()
                    .text_color("text")
                    .on_click("allow-refresh-all")
                    .child(icon("refresh").size(14.).text_color("text-muted"))
                    .child("Refresh all"),
            )
        })
}

/// Scrollable body for phone & tablet Allowance (shared by the standalone
/// `hal.usage/allowance` panel and the Allowance mode inside Token usage).
pub(crate) fn phone_allowance_body(
    groups: &[ProviderGroup],
    unfolded: &HashSet<SourceKey>,
    provider_filter: Option<&str>,
    now: u64,
    wide: bool,
) -> El {
    let pad_x: f32 = if wide { 16. } else { 12. };

    if groups.is_empty() {
        return div().w_full().px(pad_x).py(24.).child(
            ui::empty_state("No allowance sources")
                .icon("sliders")
                .description(
                    "Enable a provider plugin or proxy plugin on the computer to see rate-limit \
                     windows here.",
                )
                .into_el(),
        );
    }

    let pills = build_summary_pills(groups, now);
    let active_filter = provider_filter
        .filter(|f| groups.iter().any(|g| g.provider == *f))
        .filter(|_| groups.len() > 1);
    let visible: Vec<&ProviderGroup> = match active_filter {
        Some(f) => groups.iter().filter(|g| g.provider == f).collect(),
        None => groups.iter().collect(),
    };

    let mut col = div().w_full().flex_col().gap(14.).px(pad_x).py(12.);

    if !pills.is_empty() {
        col = col.child(render_summary_section(&pills, active_filter, wide));
    }

    if let Some(f) = active_filter
        && let Some(g) = groups.iter().find(|g| g.provider == f)
    {
        col = col.child(render_filter_bar(&g.title));
    }

    if wide && visible.len() >= 2 {
        col = col.child(render_two_column_providers(&visible, unfolded, now));
    } else if wide && visible.len() == 1 {
        col = col.child(render_provider_section(visible[0], unfolded, now, true));
    } else {
        let mut list = div().w_full().flex_col().gap(16.);
        for group in visible {
            list = list.child(render_provider_section(group, unfolded, now, false));
        }
        col = col.child(list);
    }

    col
}

// ---- Summary section -------------------------------------------------------

fn render_summary_section(pills: &[SummaryPill], active_filter: Option<&str>, wide: bool) -> El {
    let interactive = pills.len() > 1;
    if wide && pills.len() > 1 {
        let mut grid = div().w_full().flex_col().gap(8.);
        for pair in pills.chunks(2) {
            let mut row = div().w_full().flex_row().items_start().gap(10.);
            for pill in pair {
                let selected = active_filter == Some(pill.provider.as_str());
                row = row.child(div().flex_1().min_w_0().child(render_summary_tile(
                    pill,
                    selected,
                    interactive,
                )));
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid
    } else {
        div().w_full().flex_col().gap(8.).children(pills.iter().map(|pill| {
            let selected = active_filter == Some(pill.provider.as_str());
            render_summary_tile(pill, selected, interactive)
        }))
    }
}

fn render_summary_tile(pill: &SummaryPill, selected: bool, interactive: bool) -> El {
    let (bg, border) = if selected {
        (Color::Token("accent-soft".to_owned()), Color::Token("accent".to_owned()))
    } else if pill.color == "danger" {
        (faded("danger", 0.08), faded("danger", 0.45))
    } else if pill.has_unknown_attempt || pill.color == "warning" {
        (faded("warning", 0.08), faded("warning", 0.40))
    } else {
        (Color::Token("surface".to_owned()), Color::Token("border".to_owned()))
    };
    let icon_color = if pill.urgent || pill.color == "danger" { pill.color } else { "accent" };
    let headline_color = if pill.urgent || pill.color == "danger" { pill.color } else { "text" };

    let mut top = div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(icon(&pill.icon).size(15.).text_color(icon_color).flex_none())
        .child(text(pill.title.clone()).text_size(14.).semibold().text_color("text").nowrap());

    if let Some(acct) = &pill.account {
        top = top.child(
            text(acct.clone())
                .text_size(12.)
                .text_color("text-muted")
                .truncate()
                .flex_1()
                .min_w_0(),
        );
    } else {
        top = top.child(div().flex_1());
    }

    top = top.child(
        text(pill.headline.clone()).text_size(15.).semibold().text_color(headline_color).nowrap(),
    );

    let mut tile = div()
        .w_full()
        .min_h(44.)
        .p(12.)
        .rounded(ui::MENU_RADIUS)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex_col()
        .gap(6.)
        .when(interactive, |d| d.on_click(action("allow-filter-provider", &pill.provider)))
        .child(top);

    if let Some(rem) = pill.remaining {
        #[expect(clippy::cast_possible_truncation, reason = "clamped 0..=1 progress bar fraction")]
        let frac = rem.clamp(0., 1.) as f32;
        tile = tile.child(
            div()
                .w_full()
                .h(4.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .child(div().h_full().w_frac(frac).rounded_full().bg(pill.color)),
        );
    }

    let badge = if pill.has_unknown_attempt {
        Some(ui::badge("Check reset").color("warning").bg("warning-soft").into_el())
    } else if pill.urgent && pill.has_usable_reset {
        Some(ui::badge("Reset on the computer").color("warning").bg("warning-soft").into_el())
    } else {
        None
    };

    if pill.refill.is_some() || badge.is_some() {
        let mut meta = div().w_full().flex_row().items_center().gap(8.);
        if let Some(refill) = &pill.refill {
            let label = if refill == "Refresh" {
                "Refresh to check".to_owned()
            } else {
                format!("Refills in {refill}")
            };
            meta = meta.child(
                text(label).text_size(12.).text_color("text-faint").truncate().flex_1().min_w_0(),
            );
        } else {
            meta = meta.child(div().flex_1());
        }
        if let Some(b) = badge {
            meta = meta.child(b);
        }
        tile = tile.child(meta);
    }

    tile
}

fn render_filter_bar(provider_title: &str) -> El {
    div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(
            text(format!("Filtered to {provider_title}"))
                .text_size(13.)
                .text_color("text-muted")
                .flex_1()
                .min_w_0(),
        )
        .child(
            div()
                .flex_none()
                .min_h(44.)
                .px(12.)
                .rounded(ui::CONTROL_RADIUS)
                .bg("accent-soft")
                .border_1()
                .border_color(faded("accent", 0.35))
                .flex_row()
                .items_center()
                .text_size(13.)
                .medium()
                .text_color("accent")
                .on_click("allow-clear-provider-filter")
                .child("Show all"),
        )
}

// ---- Provider sections -----------------------------------------------------

fn group_weight(group: &ProviderGroup) -> usize {
    group.live.len().saturating_mul(3) + group.not_applicable.len() + 1
}

fn render_two_column_providers(
    groups: &[&ProviderGroup],
    unfolded: &HashSet<SourceKey>,
    now: u64,
) -> El {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut left_w = 0usize;
    let mut right_w = 0usize;
    for &g in groups {
        let w = group_weight(g);
        if left_w <= right_w {
            left.push(g);
            left_w += w;
        } else {
            right.push(g);
            right_w += w;
        }
    }
    div()
        .w_full()
        .flex_row()
        .items_start()
        .gap(14.)
        .child(
            div().flex_1().min_w_0().flex_col().gap(16.).children(
                left.into_iter().map(|g| render_provider_section(g, unfolded, now, false)),
            ),
        )
        .child(
            div().flex_1().min_w_0().flex_col().gap(16.).children(
                right.into_iter().map(|g| render_provider_section(g, unfolded, now, false)),
            ),
        )
}

fn render_provider_section(
    group: &ProviderGroup,
    unfolded: &HashSet<SourceKey>,
    now: u64,
    two_col_accounts: bool,
) -> El {
    let (any_refreshing, latest_fetched) =
        sources_status(group.live.iter().chain(&group.not_applicable));
    let has_live = !group.live.is_empty();
    let multi_live = group.live.len() > 1;

    let mut title_col = div().flex_1().min_w_0().flex_col().gap(2.).child(
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(&group.icon).size(16.).text_color("accent").flex_none())
            .child(text(group.title.clone()).text_size(16.).semibold().text_color("text"))
            .when(multi_live, |d| {
                d.child(ui::badge(format!("{} accounts", group.live.len())).into_el())
            }),
    );
    if let Some(at) = latest_fetched {
        title_col = title_col.child(
            text(format!("Updated {}", allowance::age(at, now)))
                .text_size(12.)
                .text_color("text-faint"),
        );
    }

    let action_el = if any_refreshing {
        div()
            .min_h(44.)
            .px(10.)
            .flex_row()
            .items_center()
            .gap(6.)
            .child(spinner())
            .child(text("Checking…").text_size(12.).text_color("text-muted"))
    } else {
        div()
            .flex_none()
            .min_h(44.)
            .min_w(44.)
            .px(12.)
            .rounded(ui::CONTROL_RADIUS)
            .bg("surface")
            .border_1()
            .border_color("border")
            .flex_row()
            .items_center()
            .gap(6.)
            .text_size(13.)
            .medium()
            .text_color("text-muted")
            .on_click(action("allow-refresh-provider", &group.provider))
            .child(icon("refresh").size(14.))
            .child("Refresh")
    };

    let header = div().w_full().flex_row().items_center().gap(8.).child(title_col).child(action_el);

    let mut section = div().w_full().flex_col().gap(10.).child(header);

    if two_col_accounts && group.live.len() >= 2 {
        let mut grid = div().w_full().flex_col().gap(10.);
        for pair in group.live.chunks(2) {
            let mut row = div().w_full().flex_row().items_start().gap(12.);
            for item in pair {
                row = row.child(div().flex_1().min_w_0().child(render_account_card(
                    item,
                    &group.title,
                    multi_live,
                    now,
                )));
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        section = section.child(grid);
    } else {
        for item in &group.live {
            section = section.child(render_account_card(item, &group.title, multi_live, now));
        }
    }

    for item in &group.not_applicable {
        let key = source_key(item);
        let folded = has_live && !unfolded.contains(&key);
        if folded {
            section = section.child(render_folded_not_applicable(item));
        } else {
            section = section.child(render_expanded_not_applicable(item, has_live));
        }
    }

    section
}

// ---- Account card ----------------------------------------------------------

fn render_account_header(
    source: &hal_sdk::allowance::Source,
    provider_name: &str,
    multi_account: bool,
    now: u64,
) -> El {
    let origin = origin_label(&source.origin);
    let account_title = source.account.clone().unwrap_or_else(|| {
        if !origin.is_empty() { origin.clone() } else { provider_name.to_owned() }
    });
    let show_origin_badge = !origin.is_empty() && (source.account.is_some() || source.active_route);

    let title_row = div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(text(account_title).text_size(15.).semibold().text_color("text").flex_1().min_w_0())
        .when(source.state == State::Refreshing, |d| {
            d.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .child(spinner())
                    .child(text("Refreshing…").text_size(12.).text_color("text-muted")),
            )
        })
        .when(multi_account && source.state != State::Refreshing, |d| {
            d.when_some(source.fetched_at, |d, at| {
                d.child(
                    text(allowance::age(at, now)).text_size(12.).text_color("text-faint").nowrap(),
                )
            })
        });

    let mut badges: Vec<El> = Vec::new();
    if let Some(plan) = &source.plan
        && !plan.is_empty()
    {
        badges.push(ui::badge(plan.clone()).into_el());
    }
    if show_origin_badge {
        let label = if source.active_route { format!("{origin} · active route") } else { origin };
        let badge = if source.active_route {
            ui::badge(label).icon("circle-check").color("accent").bg("accent-soft")
        } else {
            ui::badge(label)
        };
        badges.push(badge.into_el());
    } else if source.active_route {
        badges.push(
            ui::badge("Active route")
                .icon("circle-check")
                .color("accent")
                .bg("accent-soft")
                .into_el(),
        );
    }
    for b in &source.badges {
        badges.push(ui::badge(b.label.clone()).into_el());
    }

    let badge_details: Vec<String> = source
        .badges
        .iter()
        .filter_map(|b| b.detail.as_ref().map(|d| format!("{}: {d}", b.label)))
        .collect();

    div()
        .w_full()
        .flex_col()
        .gap(6.)
        .child(title_row)
        .when(!badges.is_empty(), |d| {
            d.child(div().flex_row().flex_wrap().items_center().gap(6.).children(badges))
        })
        .when(!badge_details.is_empty(), |d| {
            d.child(
                text(badge_details.join(" · "))
                    .text_size(12.)
                    .line_height(1.35)
                    .text_color("text-faint"),
            )
        })
}

fn render_account_card(
    emitted: &Emitted,
    provider_name: &str,
    multi_account: bool,
    now: u64,
) -> El {
    let source = &emitted.source;
    let mut card = div()
        .w_full()
        .flex_col()
        .gap(12.)
        .p(14.)
        .rounded(ui::MENU_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(render_account_header(source, provider_name, multi_account, now));

    // Status banners: Error and Refreshing always keep cached bars below.
    match &source.state {
        State::Error(msg) => {
            card = card.child(render_error_banner(emitted, msg));
        }
        State::NeedsSetup(msg) => {
            card = card.child(render_needs_setup_banner(msg));
        }
        State::Idle if source.groups.is_empty() && source.balances.is_empty() => {
            card = card.child(render_never_fetched_row(emitted));
        }
        _ => {}
    }

    // Groups & buckets.
    let multi_groups = source.groups.len() > 1;
    let provider_id = normalize_provider(&source.provider);
    for group in &source.groups {
        if !group.buckets.is_empty() || group.subtitle.is_some() || group.description.is_some() {
            card = card.child(render_group(
                group,
                &provider_id,
                provider_name,
                multi_groups,
                source.fetched_at,
                now,
            ));
        }
    }

    // Balances (extra spend, dollar pools, credit-only).
    for bal in &source.balances {
        card = card.child(render_balance(bal, source.fetched_at, now));
    }

    // Notes.
    for note in &source.notes {
        if !note.is_empty() {
            card = card
                .child(text(note.clone()).text_size(12.).line_height(1.4).text_color("text-faint"));
        }
    }

    // Resets (strictly read-only on phone).
    if let Some(resets) = &source.resets
        && let Some(el) = render_resets(emitted, resets, now)
    {
        card = card.child(el);
    }

    card
}

fn render_error_banner(emitted: &Emitted, msg: &str) -> El {
    let text_msg = if msg.is_empty() { "Couldn't read allowance." } else { msg };
    let retry_act =
        action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    div()
        .w_full()
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("danger-soft")
        .border_1()
        .border_color(faded("danger", 0.35))
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(8.)
                .child(icon("alert").size(15.).text_color("danger").flex_none())
                .child(
                    sel_text(text_msg.to_owned())
                        .flex_1()
                        .min_w_0()
                        .text_size(13.)
                        .line_height(1.4)
                        .text_color("danger"),
                ),
        )
        .child(
            div().flex_row().child(
                div()
                    .min_h(44.)
                    .px(14.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color(faded("danger", 0.4))
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_size(13.)
                    .medium()
                    .text_color("danger")
                    .on_click(retry_act)
                    .child(icon("refresh").size(14.))
                    .child("Retry"),
            ),
        )
}

fn render_needs_setup_banner(msg: &str) -> El {
    let body = if msg.is_empty() { "Set up this provider to check its allowance." } else { msg };
    div()
        .w_full()
        .flex_row()
        .items_start()
        .gap(10.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("warning-soft")
        .border_1()
        .border_color(faded("warning", 0.35))
        .child(icon("sliders").size(16.).text_color("warning").flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(4.)
                .child(text(body.to_owned()).text_size(13.).line_height(1.4).text_color("text"))
                .child(
                    text("Set up on the computer").text_size(13.).semibold().text_color("warning"),
                ),
        )
}

fn render_never_fetched_row(emitted: &Emitted) -> El {
    let act = action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(10.)
        .child(text("Not checked yet.").flex_1().min_w_0().text_size(13.).text_color("text-muted"))
        .child(
            div()
                .flex_none()
                .min_h(44.)
                .px(14.)
                .rounded(ui::CONTROL_RADIUS)
                .bg("app-bg")
                .border_1()
                .border_color("border")
                .flex_row()
                .items_center()
                .gap(6.)
                .text_size(13.)
                .medium()
                .text_color("text")
                .on_click(act)
                .child(icon("refresh").size(14.).text_color("text-muted"))
                .child("Check now"),
        )
}

// ---- Groups, buckets & balances --------------------------------------------

fn render_group(
    group: &Group,
    provider_id: &str,
    provider_name: &str,
    multi_groups: bool,
    fetched_at: Option<u64>,
    now: u64,
) -> El {
    let matches_provider = group.label.eq_ignore_ascii_case(provider_name)
        || group.label.eq_ignore_ascii_case(provider_id);
    let show_label = multi_groups
        || group.subtitle.is_some()
        || group.description.is_some()
        || (!group.label.is_empty() && !matches_provider);

    let mut col = div().w_full().flex_col().gap(12.);
    if show_label {
        col = col.child(
            div()
                .flex_col()
                .gap(2.)
                .when(!group.label.is_empty(), |d| {
                    d.child(text(group.label.clone()).text_size(13.).semibold().text_color("text"))
                })
                .when_some(group.subtitle.clone(), |d, sub| {
                    d.child(text(sub).text_size(12.).text_color("text-faint"))
                })
                .when_some(group.description.clone(), |d, desc| {
                    d.child(text(desc).text_size(12.).line_height(1.35).text_color("text-faint"))
                }),
        );
    }
    col.children(group.buckets.iter().map(|b| render_bucket(b, fetched_at, now)))
}

fn render_bucket(bucket: &Bucket, fetched_at: Option<u64>, now: u64) -> El {
    let passed = bucket.window_passed(fetched_at, now);
    let color = level_color(bucket.remaining);
    let pct_color = if passed {
        "text-muted"
    } else if bucket.remaining < 0.25 {
        color
    } else {
        "text"
    };
    let refill = bucket_refill_text(bucket, fetched_at, now);
    let pct = allowance::percent(bucket.remaining);
    let left_label = if pct == "–" { pct } else { format!("{pct} left") };
    #[expect(clippy::cast_possible_truncation, reason = "clamped 0..=1 progress bar fraction")]
    let frac = bucket.remaining.clamp(0., 1.) as f32;

    let label = if bucket.label.is_empty() {
        bucket.window.clone().unwrap_or_else(|| "Limit".to_owned())
    } else {
        bucket.label.clone()
    };

    div()
        .w_full()
        .flex_col()
        .gap(6.)
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(label).text_size(14.).medium().text_color("text").flex_1().min_w_0())
                .child(text(left_label).text_size(14.).semibold().text_color(pct_color).nowrap()),
        )
        .child(
            div()
                .w_full()
                .h(8.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .when(passed, |d| d.opacity(0.45))
                .child(div().h_full().w_frac(frac).rounded_full().bg(color)),
        )
        .when_some(refill, |d, (r, is_passed)| {
            d.child(text(r).text_size(12.).text_color(if is_passed {
                "warning"
            } else {
                "text-faint"
            }))
        })
        .when_some(bucket.detail.clone(), |d, detail| {
            d.child(text(detail).text_size(12.).line_height(1.35).text_color("text-faint"))
        })
}

fn render_balance(bal: &Balance, fetched_at: Option<u64>, now: u64) -> El {
    let (spent_note, right_val, right_color) = balance_row_labels(bal);
    let passed = balance_window_passed(bal, fetched_at, now);
    let refill = balance_refill_text(bal, fetched_at, now);

    let mut col = div().w_full().flex_col().gap(6.).child(
        div()
            .w_full()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(
                text(bal.label.clone())
                    .text_size(14.)
                    .medium()
                    .text_color("text")
                    .flex_1()
                    .min_w_0(),
            )
            .child(text(right_val).text_size(14.).semibold().text_color(right_color).nowrap()),
    );
    if let Some(rem) = bal.remaining {
        let color = level_color(rem);
        #[expect(clippy::cast_possible_truncation, reason = "clamped 0..=1 progress bar fraction")]
        let frac = rem.clamp(0., 1.) as f32;
        col = col.child(
            div()
                .w_full()
                .h(8.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .when(passed, |d| d.opacity(0.45))
                .child(div().h_full().w_frac(frac).rounded_full().bg(color)),
        );
    }
    let mut captions: Vec<(String, &'static str)> = Vec::new();
    if let Some(spent) = spent_note {
        captions.push((spent, "text-faint"));
    }
    if let Some((r, is_passed)) = refill {
        captions.push((r, if is_passed { "warning" } else { "text-faint" }));
    }
    if !captions.is_empty() {
        let mut row = div().flex_row().flex_wrap().items_center().gap(6.);
        for (ix, (txt, color)) in captions.into_iter().enumerate() {
            if ix > 0 {
                row = row.child(text("·").text_size(12.).text_color("text-faint"));
            }
            row = row.child(text(txt).text_size(12.).text_color(color));
        }
        col = col.child(row);
    }
    if let Some(detail) = &bal.detail {
        col = col
            .child(text(detail.clone()).text_size(12.).line_height(1.35).text_color("text-faint"));
    }
    col
}

// ---- Read-only resets & attempts -------------------------------------------

fn render_resets(emitted: &Emitted, resets: &Resets, now: u64) -> Option<El> {
    if resets.offers.is_empty() && resets.attempt.is_none() && resets.understood() {
        return None;
    }

    let mut col = div().w_full().flex_col().gap(10.).pt(10.).border_t(1.).border_color("border");

    if !resets.understood() {
        col = col.child(
            text(format!(
                "Reset offers use a newer protocol (v{}): read-only until Halicarnassus is updated.",
                resets.schema_version
            ))
            .text_size(12.)
            .line_height(1.4)
            .text_color("text-faint"),
        );
    }

    if let Some(attempt) = &resets.attempt {
        col = col.child(render_attempt(emitted, attempt, now));
    }

    let mut available_raw = Vec::new();
    let mut unavailable_raw = Vec::new();
    for offer in &resets.offers {
        if resets.can_reset(offer) {
            available_raw.push(offer);
        } else {
            unavailable_raw.push(offer);
        }
    }
    let available = group_offers(&available_raw);
    let unavailable = group_offers(&unavailable_raw);

    for group in &available {
        col = col.child(render_readonly_offer(group, now));
    }
    for group in &unavailable {
        col = col.child(render_muted_offer(group, now));
    }

    Some(col)
}

fn render_readonly_offer(group: &GroupedOffer<'_>, now: u64) -> El {
    let offer = group.pick;
    let base_name = if !offer.label.is_empty() {
        offer.label.as_str()
    } else {
        offer_default_name(offer.kind, OfferCopy::Info)
    };
    let headline = match count_label(group.left, group.total) {
        Some(c) => format!("{base_name} · {c}"),
        None => base_name.to_owned(),
    };
    let mac_note = match offer.kind {
        OfferKind::External => "Open on the computer",
        OfferKind::Free => "Clear on the computer",
        OfferKind::Spend => "Reset on the computer",
    };

    let mut sub_parts = Vec::new();
    if let Some(exp) = group.earliest_expiry
        && let Some(cd) = allowance::countdown(exp, now)
    {
        sub_parts.push(format!("Expires in {cd}"));
    }
    if let Some(detail) = &offer.detail
        && !detail.is_empty()
    {
        sub_parts.push(detail.clone());
    }

    div()
        .w_full()
        .flex_col()
        .gap(4.)
        .px(12.)
        .py(10.)
        .rounded(ui::CARD_RADIUS)
        .bg("app-bg")
        .border_1()
        .border_color("border")
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(headline).text_size(13.).medium().text_color("text").flex_1().min_w_0())
                .child(text(mac_note).text_size(12.).medium().text_color("text-muted").nowrap()),
        )
        .when(!sub_parts.is_empty(), |d| {
            d.child(
                text(sub_parts.join(" · "))
                    .text_size(12.)
                    .line_height(1.35)
                    .text_color("text-faint"),
            )
        })
}

fn render_muted_offer(group: &GroupedOffer<'_>, now: u64) -> El {
    let offer = group.pick;
    let name = if !offer.label.is_empty() {
        offer.label.as_str()
    } else {
        offer_default_name(offer.kind, OfferCopy::Info)
    };
    let mut parts = vec![name.to_owned()];
    if let Some(count) = count_label(group.left, group.total) {
        parts.push(count);
    }
    if let Some(why) = &offer.why_not
        && !why.is_empty()
    {
        parts.push(why.clone());
    }
    if let Some(exp) = group.earliest_expiry
        && let Some(cd) = allowance::countdown(exp, now)
    {
        parts.push(format!("expires in {cd}"));
    }
    if let Some(detail) = &offer.detail
        && !detail.is_empty()
    {
        parts.push(detail.clone());
    }

    div()
        .w_full()
        .flex_row()
        .items_start()
        .gap(8.)
        .child(icon("info").size(13.).text_color("text-faint").flex_none())
        .child(
            text(parts.join(" · "))
                .text_size(12.)
                .line_height(1.4)
                .text_color("text-muted")
                .flex_1()
                .min_w_0(),
        )
}

fn render_attempt(emitted: &Emitted, attempt: &Attempt, now: u64) -> El {
    let when = (attempt.at > 0).then(|| allowance::age(attempt.at, now));
    let settled = |glyph: &'static str, color: &'static str, fallback: &'static str| {
        let msg = attempt.message.as_deref().filter(|m| !m.is_empty()).unwrap_or(fallback);
        div()
            .w_full()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(glyph).size(14.).text_color(color).flex_none())
            .child(text(msg.to_owned()).text_size(13.).text_color(color).flex_1().min_w_0())
            .when_some(when.clone(), |d, ago| {
                d.child(text(ago).text_size(12.).text_color("text-faint").nowrap())
            })
    };

    match attempt_outcome(attempt.state) {
        AttemptDisplay::Pending => {
            let msg = attempt
                .message
                .as_deref()
                .filter(|m| !m.is_empty())
                .unwrap_or("Reset in progress…");
            div()
                .w_full()
                .flex_row()
                .items_center()
                .gap(8.)
                .p(12.)
                .rounded(ui::CARD_RADIUS)
                .bg("accent-soft")
                .border_1()
                .border_color(faded("accent", 0.35))
                .child(spinner())
                .child(
                    text(msg.to_owned())
                        .text_size(13.)
                        .medium()
                        .text_color("text")
                        .flex_1()
                        .min_w_0(),
                )
                .when_some(when, |d, ago| {
                    d.child(text(ago).text_size(12.).text_color("text-faint").nowrap())
                })
        }
        AttemptDisplay::Unknown => render_unknown_attempt(emitted, attempt, when),
        AttemptDisplay::Settled(glyph, color, fallback) => settled(glyph, color, fallback),
    }
}

fn render_unknown_attempt(emitted: &Emitted, attempt: &Attempt, when: Option<String>) -> El {
    let refresh_act =
        action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    let detail = match &attempt.message {
        Some(m) if !m.is_empty() => {
            format!(
                "{m} Refresh here, or use Check again on the computer to retry with the same id."
            )
        }
        _ => "Don't start a new reset—it could spend another credit. Refresh here, or use Check \
              again on the computer."
            .to_owned(),
    };
    div()
        .w_full()
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("warning-soft")
        .border_1()
        .border_color(faded("warning", 0.45))
        .child(
            div()
                .w_full()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(icon("alert").size(15.).text_color("warning").flex_none())
                .child(
                    text("Reset outcome unclear")
                        .text_size(14.)
                        .semibold()
                        .text_color("warning")
                        .flex_1()
                        .min_w_0(),
                )
                .when_some(when, |d, ago| {
                    d.child(text(ago).text_size(12.).text_color("text-faint").nowrap())
                }),
        )
        .child(text(detail).text_size(13.).line_height(1.4).text_color("text"))
        .child(
            div().flex_row().child(
                div()
                    .min_h(44.)
                    .px(14.)
                    .rounded(ui::CONTROL_RADIUS)
                    .bg("surface")
                    .border_1()
                    .border_color(faded("warning", 0.45))
                    .flex_row()
                    .items_center()
                    .gap(6.)
                    .text_size(13.)
                    .medium()
                    .text_color("text")
                    .on_click(refresh_act)
                    .child(icon("refresh").size(14.))
                    .child("Refresh"),
            ),
        )
}

// ---- Not-applicable rows ---------------------------------------------------

fn render_folded_not_applicable(emitted: &Emitted) -> El {
    let origin = origin_label(&emitted.source.origin);
    let reason = match &emitted.source.state {
        State::NotApplicable(m) if !m.is_empty() => m.as_str(),
        _ => "Not applicable",
    };
    let toggle = action("allow-toggle-fold", encode_args(&[&emitted.plugin, &emitted.source.id]));

    div()
        .w_full()
        .min_h(44.)
        .px(12.)
        .py(10.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .flex_row()
        .items_center()
        .gap(8.)
        .on_click(toggle)
        .child(icon("chevron-right").size(14.).text_color("text-faint").flex_none())
        .when(!origin.is_empty(), |d| d.child(ui::badge(origin).into_el()))
        .when_some(emitted.source.account.clone(), |d, acct| {
            d.child(text(acct).text_size(13.).medium().text_color("text-muted").flex_none())
        })
        .child(
            text(reason.to_owned())
                .flex_1()
                .min_w_0()
                .text_size(13.)
                .text_color("text-faint")
                .truncate(),
        )
}

fn render_expanded_not_applicable(emitted: &Emitted, can_fold: bool) -> El {
    let source = &emitted.source;
    let origin = origin_label(&source.origin);
    let reason = match &source.state {
        State::NotApplicable(m) if !m.is_empty() => m.as_str(),
        _ => "Allowance is not applicable for this source.",
    };
    let toggle = action("allow-toggle-fold", encode_args(&[&emitted.plugin, &source.id]));
    let refresh = action("allow-refresh-source", encode_args(&[&emitted.plugin, &source.id]));

    let header = div()
        .w_full()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h(44.)
                .flex_row()
                .items_center()
                .gap(8.)
                .when(can_fold, |d| {
                    d.on_click(toggle)
                        .child(icon("chevron-down").size(14.).text_color("text-faint").flex_none())
                })
                .when(!origin.is_empty(), |d| d.child(ui::badge(origin).into_el()))
                .when_some(source.account.clone(), |d, acct| {
                    d.child(
                        text(acct)
                            .text_size(13.)
                            .medium()
                            .text_color("text-muted")
                            .truncate()
                            .flex_1()
                            .min_w_0(),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .min_h(44.)
                .px(12.)
                .rounded(ui::CONTROL_RADIUS)
                .bg("app-bg")
                .border_1()
                .border_color("border")
                .flex_row()
                .items_center()
                .gap(6.)
                .text_size(13.)
                .text_color("text-muted")
                .on_click(refresh)
                .child(icon("refresh").size(14.))
                .child("Refresh"),
        );

    div()
        .w_full()
        .flex_col()
        .gap(8.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(header)
        .child(text(reason.to_owned()).text_size(13.).line_height(1.4).text_color("text-muted"))
        .children(
            source
                .notes
                .iter()
                .filter(|n| !n.is_empty())
                .map(|n| text(n.clone()).text_size(12.).line_height(1.4).text_color("text-faint")),
        )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use hal_sdk::{
        EventKind, FormFactor, Length, Node, NodeKind, PanelScope, Plugin, Style, ViewInfo,
        allowance::{
            Attempt, AttemptState, Bucket, Emitted, Group, Offer, OfferKind, Resets, Source, State,
        },
    };

    use super::*;
    use crate::{UsagePlugin, allowance::group_by_provider};

    fn collect_texts(nodes: &[Node]) -> Vec<String> {
        nodes
            .iter()
            .filter_map(|n| match &n.kind {
                NodeKind::Text(t) => Some(t.content.clone()),
                _ => None,
            })
            .collect()
    }

    fn collect_clicks(nodes: &[Node]) -> Vec<String> {
        nodes
            .iter()
            .flat_map(|n| {
                n.on.iter().filter(|h| h.event == EventKind::Click).map(|h| h.action.clone())
            })
            .collect()
    }

    fn min_height_of(node: &Node) -> Option<f32> {
        node.style.iter().rev().find_map(|s| match s {
            Style::MinH(Length::Px(v)) | Style::H(Length::Px(v)) => Some(*v),
            _ => None,
        })
    }

    const ALLOWED_PHONE_ACTIONS: [&str; 6] = [
        "allow-refresh-all",
        "allow-refresh-provider",
        "allow-refresh-source",
        "allow-toggle-fold",
        "allow-filter-provider",
        "allow-clear-provider-filter",
    ];

    fn assert_touch_safe(nodes: &[Node]) {
        for n in nodes {
            assert!(n.hover.is_empty(), "phone tree must not emit hover styles");
            assert!(n.tooltip.is_none(), "phone tree must not emit tooltips");
            for h in &n.on {
                if h.event == EventKind::Click {
                    let act = &h.action;
                    let name = act.split_once(':').map_or(act.as_str(), |(n, _)| n);
                    assert!(
                        ALLOWED_PHONE_ACTIONS.contains(&name),
                        "phone tree emitted disallowed action `{act}`"
                    );
                    let mh = min_height_of(n).unwrap_or(0.);
                    assert!(mh >= 44., "clickable node for `{act}` has min_h {mh} < 44");
                }
            }
        }
    }

    fn sample_claude(now: u64) -> Emitted {
        Emitted {
            plugin: "hal.claude".into(),
            key: "direct".into(),
            source: Source {
                id: "direct".into(),
                provider: "claude".into(),
                account: Some("alice@work.com".into()),
                origin: "cliproxyapi".into(),
                plan: Some("Max".into()),
                active_route: true,
                fetched_at: Some(now - 120),
                state: State::Ok,
                groups: vec![Group {
                    id: "claude".into(),
                    label: "Claude".into(),
                    subtitle: None,
                    description: None,
                    buckets: vec![Bucket {
                        id: "5h".into(),
                        label: "5-hour window".into(),
                        window: Some("5h".into()),
                        window_secs: Some(18000),
                        remaining: 0.18,
                        resets_at: Some(now + 8040),
                        resets_label: None,
                        detail: None,
                        models: Vec::new(),
                    }],
                }],
                resets: Some(Resets {
                    schema_version: 1,
                    offers: vec![
                        Offer {
                            id: "r1".into(),
                            label: "Full reset".into(),
                            kind: OfferKind::Spend,
                            clears: None,
                            left: Some(1),
                            total: None,
                            expires_at: None,
                            usable_now: true,
                            why_not: None,
                            detail: None,
                        },
                        Offer {
                            id: "r2".into(),
                            label: "Full reset".into(),
                            kind: OfferKind::Spend,
                            clears: None,
                            left: Some(2),
                            total: None,
                            expires_at: None,
                            usable_now: true,
                            why_not: None,
                            detail: None,
                        },
                    ],
                    attempt: None,
                }),
                ..Source::default()
            },
        }
    }

    fn sample_codex(now: u64) -> Emitted {
        Emitted {
            plugin: "hal.codex".into(),
            key: "codex".into(),
            source: Source {
                id: "codex".into(),
                provider: "codex".into(),
                account: Some("bob@dev.io".into()),
                origin: "direct".into(),
                plan: Some("Pro".into()),
                fetched_at: Some(now - 600),
                state: State::Error("Token expired".into()),
                groups: vec![Group {
                    id: "codex".into(),
                    label: "Codex".into(),
                    subtitle: None,
                    description: None,
                    buckets: vec![Bucket {
                        id: "weekly".into(),
                        label: "Weekly".into(),
                        window: Some("7d".into()),
                        window_secs: None,
                        remaining: 0.62,
                        resets_at: Some(now + 86400),
                        resets_label: None,
                        detail: None,
                        models: Vec::new(),
                    }],
                }],
                resets: Some(Resets {
                    schema_version: 1,
                    offers: vec![],
                    attempt: Some(Attempt {
                        id: "att-1".into(),
                        offer: "r1".into(),
                        state: AttemptState::Unknown,
                        at: now - 300,
                        message: Some("Timed out waiting for server.".into()),
                    }),
                }),
                ..Source::default()
            },
        }
    }

    fn sample_emitted(now: u64) -> Vec<Emitted> {
        vec![
            sample_claude(now),
            sample_codex(now),
            Emitted {
                plugin: "hal.antigravity".into(),
                key: "ag".into(),
                source: Source {
                    id: "ag".into(),
                    provider: "antigravity".into(),
                    origin: "direct".into(),
                    state: State::NeedsSetup("Sign in with Google.".into()),
                    ..Source::default()
                },
            },
        ]
    }

    #[test]
    fn phone_body_is_touch_safe_and_readonly_for_resets() {
        let now = 1_800_000_000;
        let emitted = sample_emitted(now);
        let groups = group_by_provider(&emitted, &crate::overview::ProviderNames::default());
        let unfolded = HashSet::new();

        let header = phone_allowance_header(&groups, now, false).into_nodes();
        assert_touch_safe(&header);

        let body = phone_allowance_body(&groups, &unfolded, None, now, false).into_nodes();
        assert_touch_safe(&body);

        let texts = collect_texts(&body);
        assert!(texts.iter().any(|t| t == "Full reset · 3 left"));
        assert!(texts.iter().any(|t| t == "Reset on the computer"));
        assert!(texts.iter().any(|t| t == "Reset outcome unclear"));
        assert!(texts.iter().any(|t| t == "Set up on the computer"));
        // Cached bar remains visible beneath Error banner.
        assert!(texts.iter().any(|t| t == "Token expired"));
        assert!(texts.iter().any(|t| t == "62% left"));

        let clicks = collect_clicks(&body);
        assert!(clicks.iter().any(|c| c.starts_with("allow-refresh-provider:")));
        assert!(clicks.iter().any(|c| c.starts_with("allow-refresh-source:")));
    }

    #[test]
    fn wide_touch_uses_tablet_flag_and_width_breakpoint() {
        let base = ViewInfo {
            id: 1,
            surface: "allowance".into(),
            reference: String::new(),
            props: String::new(),
            width: 0.,
            height: 0.,
            form_factor: FormFactor::Phone,
            project: None,
            thread: None,
        };
        assert!(!is_wide_touch(&base));
        assert!(is_wide_touch(&ViewInfo { width: 700., ..base.clone() }));
        assert!(is_wide_touch(&ViewInfo { form_factor: FormFactor::Tablet, ..base.clone() }));
        assert!(!is_wide_touch(&ViewInfo { width: 390., form_factor: FormFactor::Tablet, ..base }));
    }

    #[test]
    fn manifest_declares_allowance_phone_drawer_entry() {
        let m = UsagePlugin::default().manifest();
        let entry = m
            .panels
            .iter()
            .find(|p| p.name == "allowance")
            .expect("hal.usage/allowance panel declared");
        assert_eq!(entry.title, "Allowance");
        assert_eq!(entry.phone_scope, PanelScope::App);
        assert!(entry.form_factors.contains(&FormFactor::Phone));
        assert!(!entry.desktop, "hal.usage/allowance must be phone-only");
        assert_eq!(entry.icon.as_deref(), Some("sliders"));

        let pane =
            m.panels.iter().find(|p| p.name == "pane").expect("hal.usage/pane panel declared");
        assert!(pane.desktop, "hal.usage/pane stays on desktop");
    }

    #[test]
    fn phone_action_ignores_reset_and_check_again_actions() {
        use std::rc::Rc;

        use crate::allowance::ConfirmState;

        let now = 1_800_000_000;
        let mut ext = sample_claude(now);
        ext.source.id = "ext".into();
        ext.source.resets = Some(Resets {
            schema_version: 1,
            offers: vec![Offer {
                id: "ext-1".into(),
                label: "Reset in Claude Code".into(),
                kind: OfferKind::External,
                usable_now: true,
                ..Offer::default()
            }],
            attempt: None,
        });

        let mut plugin = UsagePlugin::default();
        plugin.allowance.published =
            Some(Rc::from(vec![sample_claude(now), sample_codex(now), ext]));

        let start_arg = encode_args(&["hal.claude", "direct", "r1"]);
        let ext_arg = encode_args(&["hal.claude", "ext", "ext-1"]);
        let check_arg = encode_args(&["hal.codex", "codex"]);

        // On phone (`phone = true`), all four reset/check actions are ignored
        // despite matching live sources: no confirm, focus, notice, or host call.
        plugin.phone_action(1, &format!("allow-start-reset:{start_arg}"));
        assert!(plugin.allowance.confirm.is_none());
        assert!(plugin.allowance.focused.is_empty());
        assert!(plugin.allowance.notice.is_none());

        plugin.phone_action(1, &format!("allow-external-reset:{ext_arg}"));
        assert!(plugin.allowance.confirm.is_none());
        assert!(plugin.allowance.focused.is_empty());
        assert!(plugin.allowance.notice.is_none());

        plugin.phone_action(1, &format!("allow-check-again:{check_arg}"));
        assert!(plugin.allowance.confirm.is_none());
        assert!(plugin.allowance.focused.is_empty());
        assert!(plugin.allowance.notice.is_none());

        // Even if a confirm is open for this view, phone cannot confirm it.
        let seeded_confirm = ConfirmState {
            view_id: 1,
            plugin: "hal.claude".into(),
            source_id: "direct".into(),
            offer_id: "r1".into(),
            revision: 0,
            kind: OfferKind::Spend,
        };
        plugin.allowance.confirm = Some(seeded_confirm.clone());
        plugin.phone_action(1, "allow-confirm-reset");
        assert_eq!(plugin.allowance.confirm.as_ref(), Some(&seeded_confirm));
        assert!(plugin.allowance.notice.is_none());
    }

    #[test]
    fn tablet_body_renders_two_columns_cleanly() {
        let now = 1_800_000_000;
        let emitted = sample_emitted(now);
        let groups = group_by_provider(&emitted, &crate::overview::ProviderNames::default());
        let body = phone_allowance_body(&groups, &HashSet::new(), None, now, true).into_nodes();
        assert_touch_safe(&body);
        let texts = collect_texts(&body);
        assert!(texts.iter().any(|t| t == "Claude"));
        assert!(texts.iter().any(|t| t == "Codex"));
        assert!(texts.iter().any(|t| t == "Antigravity"));
    }

    #[test]
    fn provider_filter_narrows_sections_and_shows_clear_button() {
        let now = 1_800_000_000;
        let emitted = sample_emitted(now);
        let groups = group_by_provider(&emitted, &crate::overview::ProviderNames::default());
        let body =
            phone_allowance_body(&groups, &HashSet::new(), Some("claude"), now, false).into_nodes();
        assert_touch_safe(&body);
        let texts = collect_texts(&body);
        assert!(texts.iter().any(|t| t == "Filtered to Claude"));
        assert!(texts.iter().any(|t| t == "Show all"));
        let clicks = collect_clicks(&body);
        assert!(clicks.iter().any(|c| c == "allow-clear-provider-filter"));
    }
}
