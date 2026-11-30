//! Reset offers, inline confirmation, external handoffs, and attempt state UI
//! for `hal.allowance/v1`.

use hal_sdk::{
    allowance::{self, Attempt, AttemptState, Emitted, Offer, OfferKind, Resets, Source},
    *,
};

use super::{
    ConfirmState,
    model::{confirm_node_id, encode_args},
    view::{AllowanceKeys, RenderCtx},
};

/// Drop `confirm` if its source disappeared, its revision moved, or its offer
/// can no longer start (e.g. an attempt became `pending` or `unknown`).
/// When `only_view` is `Some(id)`, confirms belonging to other views are untouched.
pub(crate) fn prune_confirm(
    confirm: &mut Option<ConfirmState>,
    emitted: &[Emitted],
    only_view: Option<u64>,
) {
    let Some(c) = confirm.as_ref() else { return };
    if let Some(view_id) = only_view
        && c.view_id != view_id
    {
        return;
    }
    let valid = emitted.iter().any(|e| {
        e.plugin == c.plugin
            && e.source.id == c.source_id
            && e.source.revision == c.revision
            && e.source.resets.as_ref().is_some_and(|r| {
                r.offers.iter().any(|o| {
                    let confirmable = match o.kind {
                        OfferKind::Spend | OfferKind::Free => true,
                        OfferKind::External => false,
                    };
                    o.id == c.offer_id && confirmable && r.can_reset(o)
                })
            })
    });
    if !valid {
        *confirm = None;
    }
}

/// Identical offers of a source (same label, kind, and cleared windows)
/// collapsed into a single UI control.
pub(crate) struct GroupedOffer<'a> {
    /// Representative offer whose `id` is sent when used (earliest `expires_at` first).
    pub pick: &'a Offer,
    /// All offers merged into this group, in original order.
    members: Vec<&'a Offer>,
    /// Combined uses left (`Some(sum)` when every merged offer reports a count).
    pub left: Option<u64>,
    /// Single-offer total (kept only when unmerged; merged groups show `"N left"`).
    pub total: Option<u64>,
    /// Earliest expiry across the group.
    pub earliest_expiry: Option<u64>,
}

impl GroupedOffer<'_> {
    pub(crate) fn merged(&self) -> usize {
        self.members.len()
    }

    pub(crate) fn contains_id(&self, id: &str) -> bool {
        self.members.iter().any(|o| o.id == id)
    }
}

fn offer_group_key(offer: &Offer) -> (&str, OfferKind, Option<Vec<&str>>) {
    let clears = offer.clears.as_ref().map(|ids| {
        let mut sorted: Vec<&str> = ids.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sorted
    });
    (offer.label.as_str(), offer.kind, clears)
}

/// Group offers that share the same `(label, kind, clears)` while preserving
/// first-seen order. Within each group, `pick` is the offer with the earliest
/// `expires_at` (so grants expiring soonest are spent first).
pub(crate) fn group_offers<'a>(offers: &[&'a Offer]) -> Vec<GroupedOffer<'a>> {
    let mut keys: Vec<(&'a str, OfferKind, Option<Vec<&'a str>>)> = Vec::new();
    let mut buckets: Vec<Vec<&'a Offer>> = Vec::new();
    for &offer in offers {
        let key = offer_group_key(offer);
        if let Some(ix) = keys.iter().position(|k| *k == key) {
            buckets[ix].push(offer);
        } else {
            keys.push(key);
            buckets.push(vec![offer]);
        }
    }
    buckets
        .into_iter()
        .filter_map(|members| {
            let pick = members.iter().copied().min_by_key(|o| o.expires_at.unwrap_or(u64::MAX))?;
            let earliest_expiry = members.iter().filter_map(|o| o.expires_at).min();
            let (left, total) = if members.len() == 1 {
                (pick.left, pick.total)
            } else {
                let left = if members.iter().all(|o| o.left.is_some()) {
                    Some(members.iter().filter_map(|o| o.left).sum())
                } else {
                    None
                };
                (left, None)
            };
            Some(GroupedOffer { pick, members, left, total, earliest_expiry })
        })
        .collect()
}

/// Credit count label for an offer count pair. Unknown (`None`) never reads as `0`.
pub(crate) fn count_label(left: Option<u64>, total: Option<u64>) -> Option<String> {
    match (left, total) {
        (Some(l), Some(t)) => Some(format!("{l}/{t} left")),
        (Some(l), None) => Some(format!("{l} left")),
        (None, Some(t)) => Some(format!("of {t}")),
        (None, None) => None,
    }
}

/// Credit count label for a single offer.
#[cfg(test)]
pub(crate) fn offer_count_label(offer: &Offer) -> Option<String> {
    count_label(offer.left, offer.total)
}

/// Copy shown inside the inline reset confirmation row (`Spend` or `Free`).
/// `OfferKind::External` never opens an inline confirmation row.
#[cfg(test)]
pub(crate) fn confirm_copy(source: &Source, offer: &Offer) -> Option<(String, String)> {
    let group = GroupedOffer {
        pick: offer,
        members: vec![offer],
        left: offer.left,
        total: offer.total,
        earliest_expiry: offer.expires_at,
    };
    confirm_copy_grouped(source, &group)
}

pub(crate) fn confirm_copy_grouped(
    source: &Source,
    group: &GroupedOffer<'_>,
) -> Option<(String, String)> {
    let offer = group.pick;
    match offer.kind {
        OfferKind::External => None,
        OfferKind::Free => {
            let label =
                if offer.label.is_empty() { "Clear cooldown" } else { offer.label.as_str() };
            let headline = match &source.account {
                Some(acct) => format!("{label} for {acct}?"),
                None => format!("{label}?"),
            };
            Some((headline, "Free local action — spends no provider credit.".to_owned()))
        }
        OfferKind::Spend => {
            let noun = if offer.label.is_empty() || offer.label.eq_ignore_ascii_case("reset") {
                "reset credit".to_owned()
            } else {
                offer.label.to_ascii_lowercase()
            };
            let headline = if group.merged() > 1
                && let Some(l) = group.left
                && l > 1
            {
                if noun.ends_with("reset") || noun.ends_with("credit") || noun.ends_with("grant") {
                    format!("Spend 1 of {l} {noun}s?")
                } else {
                    format!("Spend 1 of {l} · {noun}?")
                }
            } else {
                match (group.left, group.total) {
                    (Some(1), Some(t)) if t > 1 => {
                        format!("Spend your last {noun} (1 of {t} left)?")
                    }
                    (Some(1), _) => format!("Spend your last {noun}?"),
                    (Some(l), Some(t)) => format!("Spend 1 {noun} ({l} of {t} left)?"),
                    (Some(l), None) => format!("Spend 1 {noun} ({l} left)?"),
                    (None, _) => format!("Spend 1 {noun}?"),
                }
            };

            let cleared: Vec<String> = offer
                .clears
                .as_ref()
                .map(|ids| {
                    source
                        .buckets()
                        .filter(|(_, b)| ids.iter().any(|id| id == &b.id))
                        .map(|(_, b)| b.label.clone())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let scope = if cleared.is_empty() {
                "Resets the eligible windows.".to_owned()
            } else {
                format!("Clears {}.", cleared.join(" + "))
            };
            let mut detail = format!("{scope} Can't be undone.");
            if let Some(acct) = &source.account {
                detail = format!("Account {acct} · {detail}");
            }
            Some((headline, detail))
        }
    }
}

pub(crate) fn render_resets(
    emitted: &Emitted,
    resets: &Resets,
    confirm: Option<&ConfirmState>,
    is_focused: bool,
    ctx: &RenderCtx<'_>,
) -> Option<El> {
    if resets.offers.is_empty() && resets.attempt.is_none() && resets.understood() {
        return None;
    }

    let mut col = div().flex_col().gap(8.).pt(4.).border_t(1.).border_color("border");

    if !resets.understood() {
        col = col.child(
            text(format!(
                "Reset offers use a newer protocol (v{}): read-only until Halicarnassus is updated.",
                resets.schema_version
            ))
            .text_xs()
            .text_color("text-faint"),
        );
    }

    // Attempt status (pending, unknown recovery, or settled outcome).
    if let Some(attempt) = &resets.attempt {
        col = col.child(render_attempt(emitted, resets, attempt, is_focused, ctx));
    }

    // Separate actionable offers (desktop only!) from muted/informational offers
    // and collapse identical `(label, kind, clears)` offers into one control.
    let mut actionable_raw = Vec::new();
    let mut muted_raw = Vec::new();
    for offer in &resets.offers {
        if !ctx.phone && resets.can_reset(offer) {
            actionable_raw.push(offer);
        } else {
            muted_raw.push(offer);
        }
    }
    let actionable = group_offers(&actionable_raw);
    let muted = group_offers(&muted_raw);

    // Active in-place confirm (desktop Usage pane only; Settings card routes
    // reset buttons to the Usage › Allowance tab instead of confirming in place).
    if !ctx.phone
        && !ctx.in_settings
        && let Some(c) = confirm
        && let Some(group) = actionable.iter().find(|g| g.contains_id(&c.offer_id))
        && let Some(confirm_el) = render_confirm(
            &confirm_node_id(ctx.pane_key, &emitted.plugin, &emitted.source.id),
            &emitted.source,
            group,
            ctx.keys,
        )
    {
        col = col.child(confirm_el);
        return Some(col);
    }

    if !actionable.is_empty() {
        // `x` binds to Spend when present, else to External (matching `allowance_key_reset`).
        let has_spend = actionable.iter().any(|g| match g.pick.kind {
            OfferKind::Spend => true,
            OfferKind::Free | OfferKind::External => false,
        });
        let mut actions_row = div().flex_row().flex_wrap().items_center().gap(8.);
        let mut reset_hint_used = false;
        let mut free_hint_used = false;
        let mut external_notes: Vec<String> = Vec::new();
        for group in &actionable {
            let offer = group.pick;
            let hint = if is_focused && !ctx.in_settings {
                match offer.kind {
                    OfferKind::Spend if !reset_hint_used => {
                        reset_hint_used = true;
                        ctx.keys.reset.as_str()
                    }
                    OfferKind::External if !has_spend && !reset_hint_used => {
                        reset_hint_used = true;
                        ctx.keys.reset.as_str()
                    }
                    OfferKind::Free if !free_hint_used => {
                        free_hint_used = true;
                        ctx.keys.cooldown.as_str()
                    }
                    OfferKind::Spend | OfferKind::External | OfferKind::Free => "",
                }
            } else {
                ""
            };
            match offer.kind {
                OfferKind::External => {
                    let note =
                        offer.detail.as_deref().filter(|d| !d.is_empty()).unwrap_or(
                            "Opens the provider's own reset; it asks before using a reset.",
                        );
                    external_notes.push(note.to_owned());
                }
                OfferKind::Spend | OfferKind::Free => {}
            }
            actions_row = actions_row.child(render_offer_button(
                emitted,
                group,
                hint,
                ctx.now,
                ctx.in_settings,
            ));
        }
        col = col.child(actions_row);
        for note in external_notes {
            col = col.child(text(note).text_xs().text_color("text-faint"));
        }
    }

    for group in &muted {
        col = col.child(render_muted_offer(group, ctx.now, ctx.phone));
    }

    Some(col)
}

pub(crate) fn offer_button_label(group: &GroupedOffer<'_>) -> String {
    let offer = group.pick;
    let base_label = if !offer.label.is_empty() {
        offer.label.clone()
    } else {
        match offer.kind {
            OfferKind::Free => "Clear cooldown".to_owned(),
            OfferKind::External => "Open provider reset".to_owned(),
            OfferKind::Spend => "Reset".to_owned(),
        }
    };
    let count = count_label(group.left, group.total);
    match offer.kind {
        OfferKind::External => {
            if base_label.ends_with('…') || base_label.ends_with("...") {
                base_label
            } else {
                format!("{base_label}…")
            }
        }
        OfferKind::Spend | OfferKind::Free => match count {
            Some(c) => format!("{base_label} · {c}"),
            None => base_label,
        },
    }
}

fn render_offer_button(
    emitted: &Emitted,
    group: &GroupedOffer<'_>,
    key_hint: &str,
    now: u64,
    in_settings: bool,
) -> El {
    let offer = group.pick;
    let label = offer_button_label(group);
    let act = if in_settings {
        action("allow-open-source", encode_args(&[&emitted.plugin, &emitted.source.id]))
    } else {
        let act_name = match offer.kind {
            OfferKind::External => "allow-external-reset",
            OfferKind::Spend | OfferKind::Free => "allow-start-reset",
        };
        action(act_name, encode_args(&[&emitted.plugin, &emitted.source.id, &offer.id]))
    };
    let mut tip_parts = Vec::new();
    if in_settings {
        tip_parts.push("Opens Usage › Allowance for this account".to_owned());
    }
    if let Some(detail) = &offer.detail {
        tip_parts.push(detail.clone());
    }
    if let Some(exp) = group.earliest_expiry
        && let Some(cd) = allowance::countdown(exp, now)
    {
        tip_parts.push(format!("Expires in {cd}"));
    }
    let tip = (!tip_parts.is_empty()).then(|| tip_parts.join(" · "));

    let base = div()
        .flex_row()
        .items_center()
        .gap(6.)
        .px(10.)
        .py(4.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .border_1()
        .text_xs()
        .medium()
        .cursor_pointer()
        .when_some(tip, El::tooltip)
        .on_click(act);

    match offer.kind {
        OfferKind::Spend => base
            .bg("warning-soft")
            .border_color(faded("warning", 0.4))
            .text_color("warning")
            .hover(|s| s.bg(faded("warning", 0.22)))
            .child(label)
            .when(!key_hint.is_empty(), |d| {
                d.child(text(key_hint.to_owned()).text_color(faded("warning", 0.75)))
            }),
        OfferKind::Free => base
            .border_color("border")
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .child(label)
            .when(!key_hint.is_empty(), |d| {
                d.child(text(key_hint.to_owned()).text_color("text-faint"))
            }),
        OfferKind::External => base
            .border_color("border")
            .text_color("text")
            .hover(|s| s.bg("surface-hover"))
            .child(icon("terminal").size(12.).text_color("text-muted"))
            .child(label)
            .when(!key_hint.is_empty(), |d| {
                d.child(text(key_hint.to_owned()).text_color("text-faint"))
            }),
    }
}

fn render_muted_offer(group: &GroupedOffer<'_>, now: u64, phone: bool) -> El {
    let offer = group.pick;
    let name = if !offer.label.is_empty() {
        offer.label.as_str()
    } else {
        match offer.kind {
            OfferKind::Free => "Clear cooldown",
            OfferKind::External => "Open provider reset",
            OfferKind::Spend => "Reset credit",
        }
    };
    let mut parts = vec![name.to_owned()];
    if let Some(count) = count_label(group.left, group.total) {
        parts.push(count);
    }
    if let Some(why) = &offer.why_not
        && !why.is_empty()
    {
        parts.push(why.clone());
    } else if phone && offer.usable_now {
        let note = match offer.kind {
            OfferKind::External => "Open on your Mac",
            OfferKind::Spend | OfferKind::Free => "Reset on Mac",
        };
        parts.push(note.to_owned());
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
        .flex_row()
        .items_center()
        .gap(6.)
        .child(icon("info").size(12.).text_color("text-faint").flex_none())
        .child(text(parts.join(" · ")).text_xs().text_color("text-muted").flex_1().min_w_0())
}

fn render_confirm(
    node_id: &str,
    source: &Source,
    group: &GroupedOffer<'_>,
    keys: &AllowanceKeys,
) -> Option<El> {
    let (headline, detail) = confirm_copy_grouped(source, group)?;
    let (confirm_btn_label, bg, border, title_color, confirm_bg) = match group.pick.kind {
        OfferKind::Spend => {
            ("Spend 1 credit", "warning-soft", faded("warning", 0.45), "warning", "warning")
        }
        OfferKind::Free => (
            "Clear cooldown",
            "surface-raised",
            Color::Token("border-strong".to_owned()),
            "text",
            "accent",
        ),
        OfferKind::External => return None,
    };

    Some(
        div()
            .id(node_id.to_owned())
            .flex_col()
            .gap(8.)
            .p(10.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .bg(bg)
            .border_1()
            .border_color(border)
            .child(
                div()
                    .flex_col()
                    .gap(3.)
                    .child(text(headline).text_xs().semibold().text_color(title_color))
                    .child(text(detail).text_xs().text_color("text-muted")),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(5.)
                            .px(10.)
                            .py(4.)
                            .rounded(ui::MENU_ITEM_RADIUS)
                            .border_1()
                            .border_color("border")
                            .bg("surface")
                            .text_xs()
                            .text_color("text-muted")
                            .hover(|s| s.bg("surface-hover").text_color("text"))
                            .cursor_pointer()
                            .on_click("allow-cancel-reset")
                            .child("Cancel")
                            .when(!keys.cancel.is_empty(), |d| {
                                d.child(text(keys.cancel.clone()).text_color("text-faint"))
                            }),
                    )
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(5.)
                            .px(10.)
                            .py(4.)
                            .rounded(ui::MENU_ITEM_RADIUS)
                            .bg(confirm_bg)
                            .text_xs()
                            .semibold()
                            .text_color("app-bg")
                            .hover(|s| s.opacity(0.9))
                            .cursor_pointer()
                            .on_click("allow-confirm-reset")
                            .child(confirm_btn_label)
                            .when(!keys.confirm.is_empty(), |d| {
                                d.child(text(keys.confirm.clone()).opacity(0.8))
                            }),
                    ),
            ),
    )
}

fn render_attempt(
    emitted: &Emitted,
    resets: &Resets,
    attempt: &Attempt,
    is_focused: bool,
    ctx: &RenderCtx<'_>,
) -> El {
    let when = (attempt.at > 0).then(|| allowance::age(attempt.at, ctx.now));
    let settled = |glyph: &'static str, color: &'static str, fallback: &'static str| {
        let msg = attempt.message.as_deref().filter(|m| !m.is_empty()).unwrap_or(fallback);
        div()
            .flex_row()
            .items_center()
            .gap(6.)
            .child(icon(glyph).size(13.).text_color(color).flex_none())
            .child(text(msg.to_owned()).text_xs().text_color(color).flex_1().min_w_0())
            .when_some(when.clone(), |d, ago| {
                d.child(text(ago).text_xs().text_color("text-faint").nowrap())
            })
    };

    match attempt.state {
        AttemptState::Pending => div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(10.)
            .py(8.)
            .rounded(ui::MENU_ITEM_RADIUS)
            .bg("accent-soft")
            .border_1()
            .border_color(faded("accent", 0.35))
            .child(spinner())
            .child(
                text(attempt.message.clone().unwrap_or_else(|| "Reset in progress…".to_owned()))
                    .text_xs()
                    .medium()
                    .text_color("text")
                    .flex_1()
                    .min_w_0(),
            )
            .when_some(when, |d, ago| d.child(text(ago).text_xs().text_color("text-faint"))),
        AttemptState::Unknown => {
            render_unknown_attempt(emitted, resets, attempt, when, is_focused, ctx)
        }
        AttemptState::Reset => settled("circle-check", "success", "Windows reset"),
        AttemptState::NothingToReset => {
            settled("info", "text-muted", "Nothing to reset (no credit spent)")
        }
        AttemptState::NoCredit => settled("alert", "warning", "No reset credit left"),
        AttemptState::AlreadyUsed => settled("info", "text-muted", "Offer already used"),
        AttemptState::Cooldown => settled("info", "warning", "Reset on cooldown"),
        AttemptState::Ineligible => settled("info", "text-muted", "Account not eligible"),
        AttemptState::Failed => {
            settled("alert", "danger", "Reset didn't go through (nothing spent)")
        }
    }
}

fn render_unknown_attempt(
    emitted: &Emitted,
    resets: &Resets,
    attempt: &Attempt,
    when: Option<String>,
    is_focused: bool,
    ctx: &RenderCtx<'_>,
) -> El {
    let phone = ctx.phone;
    let can_retry =
        !phone && resets.understood() && !attempt.id.is_empty() && !attempt.offer.is_empty();
    let check_act = if ctx.in_settings {
        action("allow-open-source", encode_args(&[&emitted.plugin, &emitted.source.id]))
    } else {
        action("allow-check-again", encode_args(&[&emitted.plugin, &emitted.source.id]))
    };
    let refresh_act =
        action("allow-refresh-source", encode_args(&[&emitted.plugin, &emitted.source.id]));
    let detail = match (&attempt.message, phone) {
        (Some(m), true) if !m.is_empty() => {
            format!("{m} Use Check again on your Mac to retry with the same id.")
        }
        (Some(m), false) if !m.is_empty() => m.clone(),
        (_, true) => {
            "Don't start a new reset—it could spend another credit. Refresh or use Check again on your Mac."
                .to_owned()
        }
        (_, false) => {
            "Don't start a new reset—it could spend another credit. Check again with the same id, or refresh."
                .to_owned()
        }
    };
    let check_hint =
        if is_focused && !ctx.in_settings { ctx.keys.check_again.as_str() } else { "" };
    let mut actions = div().flex_row().flex_wrap().items_center().gap(8.);
    if can_retry {
        actions = actions.child(
            div()
                .flex_row()
                .items_center()
                .gap(5.)
                .px(10.)
                .py(4.)
                .rounded(ui::MENU_ITEM_RADIUS)
                .bg("warning")
                .text_xs()
                .semibold()
                .text_color("app-bg")
                .hover(|s| s.opacity(0.9))
                .cursor_pointer()
                .when(ctx.in_settings, |d| d.tooltip("Opens Usage › Allowance for this account"))
                .on_click(check_act)
                .child("Check again (same id)")
                .when(!check_hint.is_empty(), |d| {
                    d.child(text(check_hint.to_owned()).opacity(0.8))
                }),
        );
    }
    actions = actions.child(
        div()
            .flex_row()
            .items_center()
            .gap(5.)
            .px(if phone { 12. } else { 10. })
            .py(if phone { 6. } else { 4. })
            .when(phone, |d| d.min_h(44.))
            .rounded(if phone { ui::CONTROL_RADIUS } else { ui::MENU_ITEM_RADIUS })
            .border_1()
            .border_color(faded("warning", 0.45))
            .bg("surface")
            .text_xs()
            .text_color("text")
            .when(!phone, |d| d.hover(|s| s.bg("surface-hover")).cursor_pointer())
            .on_click(refresh_act)
            .child("Refresh"),
    );
    div()
        .flex_col()
        .gap(8.)
        .p(10.)
        .rounded(ui::MENU_ITEM_RADIUS)
        .bg("warning-soft")
        .border_1()
        .border_color(faded("warning", 0.45))
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(icon("alert").size(14.).text_color("warning").flex_none())
                .child(
                    text("Reset outcome unclear")
                        .text_xs()
                        .semibold()
                        .text_color("warning")
                        .flex_1()
                        .min_w_0(),
                )
                .when_some(when, |d, ago| d.child(text(ago).text_xs().text_color("text-faint"))),
        )
        .child(text(detail).text_xs().text_color("text-muted"))
        .child(actions)
}
