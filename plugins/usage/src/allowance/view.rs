//! Desktop, phone, Settings card, and session-meter view builders for
//! `hal.allowance/v1`.

use std::collections::HashSet;

use hal_sdk::{
    allowance::{self, Balance, Bucket, Emitted, Group, Source, State},
    *,
};

use super::{
    ConfirmState, SourceKey,
    model::{
        ProviderGroup, SessionMeter, SummaryPill, balance_row_labels, balance_window_passed,
        bucket_refill_text, encode_args, level_color, normalize_provider, origin_label, source_key,
        source_node_id, sources_status,
    },
    resets::render_resets,
};
use crate::pane::{ModeTab, mode_tabs};

/// Dynamic keybinding labels for the Allowance tab, built from `keys_of` /
/// `key_label` so rebinding any key updates tooltips, hints, and inline badges.
#[derive(Default)]
pub(crate) struct AllowanceKeys {
    pub nav_down: String,
    pub nav_up: String,
    pub arrow_down: String,
    pub arrow_up: String,
    pub refresh: String,
    pub refresh_all: String,
    pub reset: String,
    pub cooldown: String,
    pub check_again: String,
    pub toggle: String,
    pub confirm: String,
    pub cancel: String,
    pub overview: String,
}

/// Context passed into shared account rendering helpers.
pub(crate) struct RenderCtx<'a> {
    pub pane_key: &'a str,
    pub now: u64,
    pub phone: bool,
    pub in_settings: bool,
    pub focused: Option<&'a SourceKey>,
    pub confirm: Option<&'a ConfirmState>,
    pub unfolded: &'a HashSet<SourceKey>,
    pub notice: Option<(&'a SourceKey, &'a str)>,
    pub keys: &'a AllowanceKeys,
}

/// Render the one-line Allowance row for `hal.usage/summary` (conversation
/// drawer Session section).
pub(crate) fn session_row_el(meter: SessionMeter) -> El {
    let mut content = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .min_w_0()
        .px(6.)
        .py(3.)
        .ml(-6.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .cursor_pointer()
        .hover(|s| s.bg("surface-hover"))
        .tooltip(meter.tooltip)
        .on_click("open-allowance")
        .when(meter.stale, |d| d.opacity(0.62));

    if let Some(rem) = meter.remaining {
        let frac = f32::from(rem) / 100.;
        content = content.child(
            div()
                .flex_none()
                .w(36.)
                .h(5.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .child(div().h_full().w_frac(frac).rounded_full().bg(meter.color)),
        );
    }

    let pct_color = if meter.remaining.is_some_and(|r| r < 25) || meter.color == "danger" {
        meter.color
    } else if meter.stale {
        "text-muted"
    } else {
        "text"
    };

    content = content.child(text(meter.headline).medium().text_color(pct_color).nowrap());

    let mut meta = Vec::new();
    if let Some(win) = meter.window_label {
        meta.push(win);
    }
    if let Some(acct) = meter.account {
        meta.push(acct);
    }
    if let Some(refill) = meter.refill {
        meta.push(refill);
    }
    if !meta.is_empty() {
        content = content.child(
            text(format!("· {}", meta.join(" · ")))
                .text_color("text-faint")
                .truncate()
                .min_w_0()
                .flex_1(),
        );
    }

    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .child(div().w(56.).flex_none().text_color("text-faint").child("Allowance"))
        .child(div().flex_1().min_w_0().child(content))
}

pub(crate) fn allowance_header(
    refreshing: bool,
    updated: Option<String>,
    has_sources: bool,
    keys: &AllowanceKeys,
) -> El {
    let tip = if keys.refresh_all.is_empty() {
        "Refresh all allowance sources".to_owned()
    } else {
        format!("Refresh all allowance sources ({})", keys.refresh_all)
    };
    div()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(8.)
        .py(6.)
        .border_b(1.)
        .border_color("border")
        .child(mode_tabs(ModeTab::Allowance))
        .child(div().flex_1())
        .when_some(updated, |d, ago| {
            d.child(text(format!("Updated {ago}")).text_xs().text_color("text-faint"))
        })
        .when(refreshing, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .child(spinner())
                    .child(text("Refreshing…").text_xs().text_color("text-muted")),
            )
        })
        .when(has_sources, |d| {
            d.child(
                div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .px(8.)
                    .py(3.)
                    .rounded(ui::MENU_ITEM_RADIUS)
                    .border_1()
                    .border_color("border")
                    .text_xs()
                    .text_color("text-muted")
                    .hover(|s| s.bg("surface-hover").text_color("text"))
                    .cursor_pointer()
                    .tooltip(tip)
                    .on_click("allow-refresh-all")
                    .child(icon("refresh").size(12.))
                    .child("Refresh all"),
            )
        })
}

pub(crate) fn allowance_hints(
    keys: &AllowanceKeys,
    confirming: bool,
    has_unknown_focused: bool,
) -> String {
    let mut parts = Vec::new();
    let push = |parts: &mut Vec<String>, key: &str, label: &str| {
        if !key.is_empty() {
            parts.push(format!("{key} {label}"));
        }
    };
    if confirming {
        push(&mut parts, &keys.confirm, "confirm");
        push(&mut parts, &keys.cancel, "cancel");
        return parts.join("  ·  ");
    }
    let nav = match (
        !keys.nav_down.is_empty() && !keys.nav_up.is_empty(),
        !keys.arrow_up.is_empty() && !keys.arrow_down.is_empty(),
    ) {
        (true, true) => {
            format!("{}/{} or {}{}", keys.nav_down, keys.nav_up, keys.arrow_up, keys.arrow_down)
        }
        (true, false) => format!("{}/{}", keys.nav_down, keys.nav_up),
        (false, true) => format!("{}{}", keys.arrow_up, keys.arrow_down),
        (false, false) => String::new(),
    };
    push(&mut parts, &nav, "accounts");
    push(&mut parts, &keys.refresh, "refresh provider");
    push(&mut parts, &keys.refresh_all, "refresh all");
    if has_unknown_focused {
        push(&mut parts, &keys.check_again, "check reset");
    } else {
        push(&mut parts, &keys.reset, "reset");
        push(&mut parts, &keys.cooldown, "clear cooldown");
    }
    push(&mut parts, &keys.toggle, "unfold");
    push(&mut parts, &keys.overview, "overview");
    parts.join("  ·  ")
}

/// Top summary strip answering "can I keep working?", sorted most urgent first.
pub(crate) fn summary_strip(pills: &[SummaryPill], phone: bool) -> El {
    div().flex_row().flex_wrap().gap(8.).children(pills.iter().map(|pill| {
        let border = if pill.has_unknown_attempt || pill.color == "warning" {
            faded("warning", 0.4)
        } else if pill.color == "danger" {
            faded("danger", 0.45)
        } else {
            Color::Token("border".to_owned())
        };
        let bg = if pill.color == "danger" {
            faded("danger", 0.08)
        } else if pill.has_unknown_attempt || pill.color == "warning" {
            faded("warning", 0.08)
        } else {
            Color::Token("surface".to_owned())
        };
        let jump = action("allow-jump", encode_args(&[&pill.target.0, &pill.target.1]));
        let pct_color = if pill.urgent || pill.color == "danger" { pill.color } else { "text" };
        let mut el = div()
            .flex_row()
            .items_center()
            .gap(6.)
            .px(if phone { 12. } else { 10. })
            .py(if phone { 8. } else { 6. })
            .when(phone, |d| d.min_h(44.))
            .rounded(ui::CARD_RADIUS)
            .bg(bg)
            .border_1()
            .border_color(border)
            .when(!phone, |d| d.hover(|s| s.bg("surface-hover")).cursor_pointer())
            .on_click(jump)
            .child(icon(pill.icon).size(13.).text_color(if pill.urgent {
                pill.color
            } else {
                "text-muted"
            }))
            .child(text(pill.title.clone()).text_xs().medium().text_color("text").nowrap());

        if let Some(acct) = &pill.account {
            el = el.child(
                text(format!("· {acct}")).text_xs().text_color("text-muted").truncate().max_w(130.),
            );
        }
        el = el
            .child(text("·").text_xs().text_color("text-faint"))
            .child(text(pill.headline.clone()).text_xs().semibold().text_color(pct_color).nowrap());
        if let Some(refill) = &pill.refill {
            el = el.child(text(format!("· {refill}")).text_xs().text_color("text-faint").nowrap());
        }
        if pill.has_unknown_attempt {
            el = el.child(ui::badge("Check reset").color("warning").bg("warning-soft").into_el());
        } else if pill.urgent && pill.has_usable_reset {
            el = el.child(ui::badge("Reset ready").color("warning").bg("warning-soft").into_el());
        }
        el
    }))
}

/// One provider card (`Claude`, `Codex`, `Antigravity`, …) containing its
/// account blocks and any folded `not-applicable` rows.
pub(crate) fn provider_card(group: &ProviderGroup, ctx: &RenderCtx<'_>) -> El {
    let (any_refreshing, latest_fetched) =
        sources_status(group.live.iter().chain(&group.not_applicable));
    let refresh_tip = if ctx.keys.refresh.is_empty() {
        format!("Refresh {}", group.title)
    } else {
        format!("Refresh {} ({})", group.title, ctx.keys.refresh)
    };

    let header =
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(icon(group.icon).size(15.).text_color("accent"))
            .child(
                text(group.title.clone())
                    .when(ctx.phone, |t| t.text_size(15.))
                    .when(!ctx.phone, Styled::text_sm)
                    .semibold()
                    .text_color("text"),
            )
            .when(group.live.len() > 1, |d| {
                d.child(ui::badge(format!("{} accounts", group.live.len())).into_el())
            })
            .child(div().flex_1())
            .when_some(latest_fetched, |d, at| {
                d.child(
                    text(format!("Updated {}", allowance::age(at, ctx.now)))
                        .text_xs()
                        .text_color("text-faint")
                        .nowrap(),
                )
            })
            .child(if any_refreshing {
                div().flex_row().items_center().gap(5.).child(spinner()).when(!ctx.phone, |d| {
                    d.child(text("Checking…").text_xs().text_color("text-muted"))
                })
            } else {
                let mut btn = div()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .px(if ctx.phone { 12. } else { 7. })
                    .py(if ctx.phone { 6. } else { 3. })
                    .when(ctx.phone, |d| d.min_h(44.))
                    .rounded(if ctx.phone { ui::CONTROL_RADIUS } else { ui::MENU_ITEM_RADIUS })
                    .border_1()
                    .border_color("border")
                    .text_xs()
                    .text_color("text-muted")
                    .on_click(action("allow-refresh-provider", &group.provider))
                    .child(icon("refresh").size(12.))
                    .child("Refresh");
                if !ctx.phone {
                    btn = btn
                        .hover(|s| s.bg("surface-hover").text_color("text"))
                        .cursor_pointer()
                        .tooltip(refresh_tip);
                }
                btn
            });

    div()
        .flex_col()
        .gap(10.)
        .p(if ctx.phone { 12. } else { 14. })
        .rounded(ui::MENU_RADIUS)
        .bg("surface")
        .border_1()
        .border_color("border")
        .child(header)
        .child(provider_card_body(group, ctx))
}

/// Inner account blocks + folded `not-applicable` rows (shared by the Allowance
/// tab's provider card and Settings › Providers' `card` panel).
pub(crate) fn provider_card_body(group: &ProviderGroup, ctx: &RenderCtx<'_>) -> El {
    let has_live = !group.live.is_empty();
    let multi_live = group.live.len() > 1;
    let mut col = div().flex_col().gap(8.);

    for item in &group.live {
        col = col.child(account_block(item, &group.title, multi_live, ctx));
    }

    for item in &group.not_applicable {
        let key = source_key(item);
        let folded = has_live && !ctx.unfolded.contains(&key);
        if folded {
            col = col.child(folded_not_applicable_row(item, ctx));
        } else {
            col = col.child(expanded_not_applicable_block(item, has_live, ctx));
        }
    }

    col
}

fn account_header_row(
    source: &Source,
    provider_name: &str,
    multi_account: bool,
    ctx: &RenderCtx<'_>,
) -> El {
    let origin = origin_label(&source.origin);
    let account_title = source.account.clone().unwrap_or_else(|| {
        if !origin.is_empty() { origin.clone() } else { provider_name.to_owned() }
    });
    let show_origin_badge = !origin.is_empty() && (source.account.is_some() || source.active_route);

    let mut badges_row = div().flex_row().flex_wrap().items_center().gap(6.);
    if let Some(plan) = &source.plan
        && !plan.is_empty()
    {
        badges_row = badges_row.child(ui::badge(plan.clone()).into_el());
    }
    if show_origin_badge {
        let label = if source.active_route { format!("{origin} · active route") } else { origin };
        let badge = if source.active_route {
            ui::badge(label).icon("circle-check").color("accent").bg("accent-soft")
        } else {
            ui::badge(label)
        };
        badges_row = badges_row.child(badge.into_el());
    } else if source.active_route {
        badges_row = badges_row.child(
            ui::badge("Active route")
                .icon("circle-check")
                .color("accent")
                .bg("accent-soft")
                .into_el(),
        );
    }
    for b in &source.badges {
        let mut badge = ui::badge(b.label.clone());
        if !ctx.phone
            && let Some(detail) = &b.detail
        {
            badge = badge.tooltip(detail.clone());
        }
        badges_row = badges_row.child(badge.into_el());
    }

    div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .child(
            text(account_title)
                .when(ctx.phone, |t| t.text_size(14.))
                .when(!ctx.phone, Styled::text_xs)
                .semibold()
                .text_color("text"),
        )
        .child(badges_row)
        .child(div().flex_1())
        .when(source.state == State::Refreshing, |d| {
            d.child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(5.)
                    .child(spinner())
                    .child(text("Refreshing…").text_xs().text_color("text-muted")),
            )
        })
        .when(multi_account && source.state != State::Refreshing, |d| {
            d.when_some(source.fetched_at, |d, at| {
                d.child(text(allowance::age(at, ctx.now)).text_xs().text_color("text-faint"))
            })
        })
}

fn account_block(
    emitted: &Emitted,
    provider_name: &str,
    multi_account: bool,
    ctx: &RenderCtx<'_>,
) -> El {
    let source = &emitted.source;
    let key = source_key(emitted);
    let is_focused = !ctx.phone && !ctx.in_settings && ctx.focused == Some(&key);
    let node_id = source_node_id(ctx.pane_key, &emitted.plugin, &source.id);
    let bg = if ctx.in_settings { "surface" } else { "app-bg" };

    let mut block = div()
        .id(node_id)
        .flex_col()
        .gap(10.)
        .p(12.)
        .rounded(ui::CARD_RADIUS)
        .bg(bg)
        .border_1()
        .border_color(if is_focused { "accent" } else { "border" })
        .when(!ctx.phone && !ctx.in_settings, |d| {
            d.on_click(action("allow-focus", encode_args(&[&emitted.plugin, &source.id])))
        })
        .child(account_header_row(source, provider_name, multi_account, ctx));

    // On phone (no hover tooltips), show badge details inline when present.
    if ctx.phone {
        let badge_details: Vec<String> = source
            .badges
            .iter()
            .filter_map(|b| b.detail.as_ref().map(|d| format!("{}: {d}", b.label)))
            .collect();
        if !badge_details.is_empty() {
            block = block.child(text(badge_details.join(" · ")).text_xs().text_color("text-faint"));
        }
    }

    // Inline status banners (error / needs-setup / idle). Always keep cached
    // groups & balances visible beneath error or refreshing banners.
    match &source.state {
        State::Error(msg) => {
            block = block.child(error_banner(emitted, msg, ctx.phone));
        }
        State::NeedsSetup(msg) => {
            block = block.child(needs_setup_banner(emitted, msg, is_focused, ctx));
        }
        State::Idle if source.groups.is_empty() && source.balances.is_empty() => {
            block = block.child(never_fetched_row(emitted, ctx.phone));
        }
        _ => {}
    }

    // Inline notice (e.g. revision changed or hal input refused).
    if let Some((notice_key, notice_msg)) = ctx.notice
        && *notice_key == key
    {
        block = block.child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .px(9.)
                .py(6.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .bg("warning-soft")
                .border_1()
                .border_color(faded("warning", 0.35))
                .child(icon("info").size(13.).text_color("warning"))
                .child(
                    text(notice_msg.to_owned()).text_xs().text_color("warning").flex_1().min_w_0(),
                ),
        );
    }

    // Groups & buckets.
    let multi_groups = source.groups.len() > 1;
    let provider_id = normalize_provider(&source.provider);
    for group in &source.groups {
        if !group.buckets.is_empty() || group.subtitle.is_some() || group.description.is_some() {
            block = block.child(render_group(
                group,
                &provider_id,
                provider_name,
                multi_groups,
                source.fetched_at,
                ctx.now,
            ));
        }
    }

    // Balances (extra spend, dollar pools, credit-only readings).
    for bal in &source.balances {
        block = block.child(render_balance(bal, source.fetched_at, ctx.now));
    }

    // Notes.
    for note in &source.notes {
        if !note.is_empty() {
            block = block.child(text(note.clone()).text_xs().text_color("text-faint"));
        }
    }

    // Resets (offers, attempts, inline confirm / unknown recovery).
    if let Some(resets) = &source.resets {
        let confirm =
            ctx.confirm.filter(|c| c.plugin == emitted.plugin && c.source_id == source.id);
        if let Some(el) = render_resets(emitted, resets, confirm, is_focused, ctx) {
            block = block.child(el);
        }
    }

    block
}

fn error_banner(emitted: &Emitted, msg: &str, phone: bool) -> El {
    let text_msg = if msg.is_empty() { "Couldn't read allowance." } else { msg };
    let retry_act =
        action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(8.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .bg("danger-soft")
        .border_1()
        .border_color(faded("danger", 0.35))
        .child(icon("alert").size(14.).text_color("danger").flex_none())
        .child(sel_text(text_msg.to_owned()).flex_1().min_w_0().text_xs().text_color("danger"))
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .px(if phone { 10. } else { 7. })
                .py(if phone { 6. } else { 3. })
                .when(phone, |d| d.min_h(44.))
                .rounded(if phone { ui::CONTROL_RADIUS } else { ui::MENU_ITEM_RADIUS })
                .border_1()
                .border_color(faded("danger", 0.4))
                .text_xs()
                .text_color("danger")
                .when(!phone, |d| d.hover(|s| s.bg(faded("danger", 0.14))).cursor_pointer())
                .on_click(retry_act)
                .child("Retry"),
        )
}

fn needs_setup_banner(emitted: &Emitted, msg: &str, is_focused: bool, ctx: &RenderCtx<'_>) -> El {
    let body = if msg.is_empty() { "Set up this provider to check its allowance." } else { msg };
    let mut row = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .px(10.)
        .py(8.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .bg("warning-soft")
        .border_1()
        .border_color(faded("warning", 0.35))
        .child(icon("sliders").size(14.).text_color("warning").flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex_col()
                .gap(2.)
                .child(text(body.to_owned()).text_xs().text_color("text"))
                .when(ctx.phone, |d| {
                    d.child(text("Set up on your Mac").text_xs().medium().text_color("warning"))
                }),
        );
    if !ctx.phone && !ctx.in_settings {
        row = row.child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(8.)
                .py(3.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .border_1()
                .border_color("border")
                .bg("surface")
                .text_xs()
                .text_color("text")
                .hover(|s| s.bg("surface-hover"))
                .cursor_pointer()
                .on_click(action("allow-open-settings", &emitted.plugin))
                .child("Open Settings")
                .when(is_focused && !ctx.keys.confirm.is_empty(), |d| {
                    d.child(text(ctx.keys.confirm.clone()).text_color("text-faint"))
                }),
        );
    }
    row
}

fn never_fetched_row(emitted: &Emitted, phone: bool) -> El {
    let act = action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(text("Not checked yet.").flex_1().min_w_0().text_xs().text_color("text-muted"))
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .px(if phone { 12. } else { 8. })
                .py(if phone { 6. } else { 3. })
                .when(phone, |d| d.min_h(44.))
                .rounded(if phone { ui::CONTROL_RADIUS } else { ui::MENU_ITEM_RADIUS })
                .border_1()
                .border_color("border")
                .text_xs()
                .text_color("text-muted")
                .when(!phone, |d| {
                    d.hover(|s| s.bg("surface-hover").text_color("text")).cursor_pointer()
                })
                .on_click(act)
                .child("Check now"),
        )
}

fn folded_not_applicable_row(emitted: &Emitted, ctx: &RenderCtx<'_>) -> El {
    let key = source_key(emitted);
    let is_focused = !ctx.phone && !ctx.in_settings && ctx.focused == Some(&key);
    let node_id = source_node_id(ctx.pane_key, &emitted.plugin, &emitted.source.id);
    let origin = origin_label(&emitted.source.origin);
    let reason = match &emitted.source.state {
        State::NotApplicable(m) if !m.is_empty() => m.as_str(),
        _ => "Not applicable",
    };
    let toggle = action("allow-toggle-fold", encode_args(&[&emitted.plugin, &emitted.source.id]));

    div()
        .id(node_id)
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(if ctx.phone { 8. } else { 6. })
        .when(ctx.phone, |d| d.min_h(44.))
        .rounded(ui::CARD_RADIUS)
        .border_1()
        .border_color(if is_focused { "accent" } else { "border" })
        .when(!ctx.phone, |d| d.hover(|s| s.bg("surface-hover")).cursor_pointer())
        .on_click(toggle)
        .child(icon("chevron-right").size(12.).text_color("text-faint").flex_none())
        .when(!origin.is_empty(), |d| d.child(ui::badge(origin).into_el()))
        .child(
            text(reason.to_owned())
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color("text-faint")
                .truncate(),
        )
        .when(is_focused && !ctx.keys.toggle.is_empty(), |d| {
            d.child(text(ctx.keys.toggle.clone()).text_xs().text_color("text-faint"))
        })
}

fn expanded_not_applicable_block(emitted: &Emitted, can_fold: bool, ctx: &RenderCtx<'_>) -> El {
    let source = &emitted.source;
    let key = source_key(emitted);
    let is_focused = !ctx.phone && !ctx.in_settings && ctx.focused == Some(&key);
    let node_id = source_node_id(ctx.pane_key, &emitted.plugin, &source.id);
    let origin = origin_label(&source.origin);
    let reason = match &source.state {
        State::NotApplicable(m) if !m.is_empty() => m.as_str(),
        _ => "Allowance is not applicable for this source.",
    };
    let bg = if ctx.in_settings { "surface" } else { "app-bg" };
    let toggle = action("allow-toggle-fold", encode_args(&[&emitted.plugin, &source.id]));
    let refresh = action("allow-refresh-source", encode_args(&[&emitted.plugin, &source.id]));

    let header = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .when(can_fold, |d| {
            d.when(ctx.phone, |d| d.min_h(44.))
                .when(!ctx.phone, |d| d.cursor_pointer())
                .on_click(toggle)
                .child(icon("chevron-down").size(12.).text_color("text-faint").flex_none())
        })
        .when(!origin.is_empty(), |d| d.child(ui::badge(origin).into_el()))
        .when_some(source.account.clone(), |d, acct| {
            d.child(text(acct).text_xs().medium().text_color("text-muted"))
        })
        .child(div().flex_1())
        .child(
            div()
                .flex_none()
                .flex_row()
                .items_center()
                .px(if ctx.phone { 10. } else { 7. })
                .py(if ctx.phone { 6. } else { 2. })
                .when(ctx.phone, |d| d.min_h(44.))
                .rounded(if ctx.phone { ui::CONTROL_RADIUS } else { ui::MENU_ITEM_RADIUS })
                .border_1()
                .border_color("border")
                .text_xs()
                .text_color("text-faint")
                .when(!ctx.phone, |d| {
                    d.hover(|s| s.bg("surface-hover").text_color("text")).cursor_pointer()
                })
                .on_click(refresh)
                .child("Refresh"),
        );

    div()
        .id(node_id)
        .flex_col()
        .gap(6.)
        .p(10.)
        .rounded(ui::CARD_RADIUS)
        .bg(bg)
        .border_1()
        .border_color(if is_focused { "accent" } else { "border" })
        .child(header)
        .child(text(reason.to_owned()).text_xs().text_color("text-muted"))
        .children(
            source
                .notes
                .iter()
                .filter(|n| !n.is_empty())
                .map(|n| text(n.clone()).text_xs().text_color("text-faint")),
        )
}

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

    let mut col = div().flex_col().gap(8.);
    if show_label {
        col = col.child(
            div()
                .flex_col()
                .gap(2.)
                .when(!group.label.is_empty(), |d| {
                    d.child(text(group.label.clone()).text_xs().semibold().text_color("text"))
                })
                .when_some(group.subtitle.clone(), |d, sub| {
                    d.child(text(sub).text_xs().text_color("text-faint"))
                })
                .when_some(group.description.clone(), |d, desc| {
                    d.child(text(desc).text_xs().text_color("text-faint"))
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
        .flex_col()
        .gap(5.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .child(text(label).text_xs().medium().text_color("text-muted"))
                .child(div().flex_1())
                .when_some(refill, |d, (r, is_passed)| {
                    d.child(
                        text(r)
                            .text_xs()
                            .text_color(if is_passed { "warning" } else { "text-faint" })
                            .nowrap(),
                    )
                })
                .child(text(left_label).text_xs().medium().text_color(pct_color).nowrap()),
        )
        .child(
            div()
                .w_full()
                .h(6.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .when(passed, |d| d.opacity(0.5))
                .child(div().h_full().w_frac(frac).rounded_full().bg(color)),
        )
        .when_some(bucket.detail.clone(), |d, detail| {
            d.child(text(detail).text_xs().text_color("text-faint"))
        })
}

fn render_balance(bal: &Balance, fetched_at: Option<u64>, now: u64) -> El {
    let (spent_note, right_val, right_color) = balance_row_labels(bal);
    let passed = balance_window_passed(bal, fetched_at, now);
    let refill = if passed {
        Some(("Window passed: refresh".to_owned(), true))
    } else {
        bal.resets_at
            .and_then(|at| allowance::countdown(at, now))
            .map(|cd| (format!("Refills in {cd}"), false))
    };

    let mut col = div().flex_col().gap(5.).child(
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(text(bal.label.clone()).text_xs().medium().text_color("text-muted"))
            .child(div().flex_1())
            .when_some(spent_note, |d, note| {
                d.child(text(note).text_xs().text_color("text-faint").nowrap())
            })
            .when_some(refill, |d, (r, is_passed)| {
                d.child(
                    text(r)
                        .text_xs()
                        .text_color(if is_passed { "warning" } else { "text-faint" })
                        .nowrap(),
                )
            })
            .child(text(right_val).text_xs().medium().text_color(right_color).nowrap()),
    );
    if let Some(rem) = bal.remaining {
        let color = level_color(rem);
        #[expect(clippy::cast_possible_truncation, reason = "clamped 0..=1 progress bar fraction")]
        let frac = rem.clamp(0., 1.) as f32;
        col = col.child(
            div()
                .w_full()
                .h(6.)
                .rounded_full()
                .overflow_hidden()
                .bg("border")
                .when(passed, |d| d.opacity(0.5))
                .child(div().h_full().w_frac(frac).rounded_full().bg(color)),
        );
    }
    if let Some(detail) = &bal.detail {
        col = col.child(text(detail.clone()).text_xs().text_color("text-faint"));
    }
    col
}
