//! Shared visual pieces for the social views: inline Twemoji/custom-emoji text,
//! presence badges, profile banners, flag badges, platform icons and activity cards.

use crate::{
    art,
    icons::{glyph, symbol},
    media,
    social::model::{self, ProfileBadge},
    theme::{self, Colors, theme},
    ui::{progress, tooltip},
};
use aaacord_content::emoji as emoji_util;
use aaacord_directory::presence::{Activity, Platform, Status};
use gpui::{
    AnyElement, App, Div, FontWeight, Hsla, ImageSource, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, div, img, prelude::FluentBuilder as _, px,
};

/// Text rendered as a single wrapping flex row with bundled Twemoji images (and glyph
/// fallback when undecoded or missing) plus a server's own emoji, or their initial while there is
/// no picture.
pub fn emoji_line(text: &str, size: Pixels, color: Hsla, cx: &mut App) -> Div {
    let mut parts: Vec<AnyElement> = Vec::new();
    let emoji_px = px((size.as_f32() * 1.15).round().max(12.));
    let mut past = 0;

    let push_unicode = |chunk: &str, out: &mut Vec<AnyElement>, cx: &mut App| {
        for (segment, is_emoji) in emoji_util::split(chunk) {
            if is_emoji {
                if let Some(image) = media::emoji(segment, cx) {
                    out.push(
                        img(ImageSource::Render(image))
                            .size(emoji_px)
                            .flex_none()
                            .into_any_element(),
                    );
                } else {
                    out.push(
                        div()
                            .flex_none()
                            .text_size(size)
                            .line_height(emoji_px)
                            .text_color(color)
                            .child(segment.to_string())
                            .into_any_element(),
                    );
                }
            } else if !segment.is_empty() {
                // Keep text segments flowing smoothly without stripping intentional spaces.
                out.push(
                    div()
                        .min_w_0()
                        .text_size(size)
                        .text_color(color)
                        .child(segment.to_string())
                        .into_any_element(),
                );
            }
        }
    };

    for (at, length, custom) in emoji_util::custom_tokens(text) {
        if at > past {
            push_unicode(&text[past..at], &mut parts, cx);
        }
        let initial = custom
            .name
            .chars()
            .next()
            .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
        let label: SharedString = format!(":{}:", custom.name).into();
        let c = theme(cx).colors;
        let art = crate::face::emoji(&custom).and_then(|source| media::get(&source, cx));
        let holder = div()
            .id(SharedString::from(format!(
                "custom-emoji-{at}-{}",
                custom.id
            )))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(emoji_px)
            .tooltip(tooltip(label));
        parts.push(
            match art {
                Some(image) => holder.child(crate::motion::picture(image, emoji_px)),
                None => holder
                    .rounded(px(3.))
                    .bg(c.hover)
                    .text_size(px((emoji_px.as_f32() * 0.65).round().max(9.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .child(initial),
            }
            .into_any_element(),
        );
        past = at + length;
    }
    if past < text.len() {
        push_unicode(&text[past..], &mut parts, cx);
    }

    div()
        .flex()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .children(parts)
}

/// Compact single-line emoji text suitable for truncated rows (e.g., friend activities).
pub fn emoji_inline(text: &str, size: Pixels, color: Hsla, cx: &mut App) -> Div {
    let mut row = emoji_line(text, size, color, cx);
    row = row.overflow_hidden().flex_nowrap();
    row
}

/// Status indicator shape.
pub fn status_mark(status: Status, size: f32, rounded: bool, backdrop: Hsla, c: Colors) -> Div {
    let fill = match status {
        Status::Online => c.good,
        Status::Idle => c.idle,
        Status::DoNotDisturb => c.danger,
        _ => c.faint,
    };
    let radius = if rounded {
        size / 2.
    } else {
        (size / 4.).clamp(1., 3.)
    };
    let cut = match status {
        Status::Online | Status::Idle => None,
        Status::DoNotDisturb => Some((size * 0.55, (size * 0.14).round().max(2.))),
        _ => Some((size * 0.55, size * 0.55)),
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .when_some(cut, |this, (w, h)| {
            this.child(
                div()
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(if rounded {
                        h / 2.
                    } else {
                        (size / 8.).clamp(1., 2.)
                    }))
                    .bg(backdrop),
            )
        })
}

/// Whose avatar to draw.
pub struct Who<'a> {
    /// Picks the demo's portrait and the colour behind an initial.
    pub account: &'a str,
    pub name: &'a str,
    /// The account's own picture; see [`crate::face`].
    pub face: Option<&'a SharedString>,
}

impl<'a> Who<'a> {
    pub fn friend(entry: &'a model::FriendEntry) -> Self {
        Self {
            account: &entry.id,
            name: &entry.name,
            face: entry.face.as_ref(),
        }
    }
}

/// The account's picture (the demo's drawn portrait, a plain tile while it loads, or an initial
/// when there is none) and an optional status badge.
pub fn avatar_with_status(
    who: Who<'_>,
    size: f32,
    round: bool,
    status: Option<(Status, f32)>,
    backdrop: Hsla,
    cx: &mut App,
) -> Div {
    let Who {
        account,
        name,
        face,
    } = who;
    let theme = theme(cx).clone();
    let c = theme.colors;
    let pixels = (size * 2.).round().max(16.) as u32;
    let radius = if round { size / 2. } else { 0. };
    let portrait = crate::face::picture(face, size, cx).or_else(|| {
        (!media::signed_in(cx))
            .then(|| art::portrait(cx, account, pixels))
            .flatten()
    });
    let picture = match portrait {
        Some(image) => img(ImageSource::Render(image))
            .size(px(size))
            .rounded(px(radius))
            .object_fit(gpui::ObjectFit::Cover)
            .into_any_element(),
        None if crate::face::loading(face, size, cx) => div()
            .size(px(size))
            .rounded(px(radius))
            .bg(c.hover)
            .into_any_element(),
        None => div()
            .size(px(size))
            .rounded(px(radius))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.name_color(art::index(account)))
            .text_color(c.base)
            .text_size(px(size * 0.44))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                name.trim()
                    .chars()
                    .next()
                    .map(|ch| ch.to_uppercase().to_string())
                    .unwrap_or_else(|| "?".to_string()),
            )
            .into_any_element(),
    };
    let ring: f32 = if round { 2. } else { 0. };
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(picture)
        .when_some(status, |this, (st, badge_size)| {
            this.child(
                div()
                    .absolute()
                    .right(px(if round { 0. } else { -2. }))
                    .bottom(px(if round { 0. } else { -2. }))
                    .p(px(ring.max(2.)))
                    .rounded(px(if round {
                        badge_size / 2. + ring
                    } else {
                        (badge_size / 4.).clamp(1., 3.) + 1.5
                    }))
                    .bg(backdrop)
                    .child(status_mark(st, badge_size, round, backdrop, c)),
            )
        })
}

/// Profile banner: sunset pixel-art in demo mode, else accent color or subtle selection gradient.
pub fn profile_banner(
    height: f32,
    use_demo_banner: bool,
    accent: Option<u32>,
    cx: &mut App,
) -> Div {
    let c = theme(cx).colors;
    let base = div().w_full().h(px(height)).flex_none().overflow_hidden();
    if use_demo_banner {
        let sunset = art::sunset(cx);
        base.child(
            img(ImageSource::Render(sunset))
                .w_full()
                .h_full()
                .object_fit(gpui::ObjectFit::Cover),
        )
    } else if let Some(rgb) = accent.filter(|&v| v <= 0xff_ffff) {
        base.bg(theme::color(rgb))
    } else {
        base.bg(gpui::linear_gradient(
            20.,
            gpui::linear_color_stop(c.selection, 0.),
            gpui::linear_color_stop(c.accent, 1.),
        ))
    }
}

/// Platform/session icon glyph.
pub fn platform_icon(
    id: impl Into<gpui::ElementId>,
    platform: Platform,
    cx: &App,
) -> impl IntoElement {
    let c = theme(cx).colors;
    let (code, label) = match platform {
        Platform::Desktop => (glyph::SCREEN, "Desktop"),
        Platform::Mobile => ("\u{e8ea}", "Mobile"),
        Platform::Web => ("\u{e774}", "Web"),
        Platform::Vr => ("\u{e7fc}", "VR"),
    };
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(label)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(c.faint)
        .tooltip(tooltip(label))
        .child(symbol(code, px(13.), cx))
}

/// Badge icon element, tinted with `theme::readable` so it stays >=4.5:1 on light palettes too.
pub fn badge_item(
    id: impl Into<gpui::ElementId>,
    badge: &ProfileBadge,
    cx: &mut App,
) -> AnyElement {
    let c = theme(cx).colors;
    let icon = badge.icon.as_ref().and_then(|icon| media::get(icon, cx));
    let description: SharedString = badge.description.to_string().into();
    if let Some(icon) = icon {
        img(ImageSource::Render(icon))
            .id(id)
            .role(Role::Image)
            .aria_label(description.clone())
            .flex_none()
            .size(px(16.))
            .object_fit(gpui::ObjectFit::Contain)
            .tooltip(tooltip(description))
            .into_any_element()
    } else if let Some(code) = badge.glyph {
        let tint = badge
            .color
            .map(|rgb| theme::readable(theme::color(rgb), c.panel, c.ink))
            .unwrap_or(c.faint);
        div()
            .id(id)
            .role(Role::Image)
            .aria_label(description.clone())
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .text_color(tint)
            .tooltip(tooltip(description))
            .child(symbol(code, px(15.), cx))
            .into_any_element()
    } else {
        div()
            .id(id)
            .role(Role::Image)
            .aria_label(description.clone())
            .flex_none()
            .text_size(px(11.))
            .text_color(c.faint)
            .tooltip(tooltip(description.clone()))
            .child(description)
            .into_any_element()
    }
}

/// Profile metadata row: `@handle`, server tag chip, badges (up to 6 + `+N`), optional pronouns,
/// and platform/session icons with clean breathing room after badges.
pub fn meta_row(
    prefix: &str,
    handle: &str,
    (tag, tag_badge): (&str, Option<&media::Source>),
    pronouns: &str,
    badges: &[ProfileBadge],
    platforms: &[Platform],
    cx: &mut App,
) -> Div {
    let c = theme(cx).colors;
    let mut items: Vec<AnyElement> = Vec::new();
    let had_badges = !badges.is_empty();

    if !handle.is_empty() {
        let text: SharedString = format!("@{handle}").into();
        items.push(
            div()
                .min_w_0()
                .max_w(px(260.))
                .truncate()
                .mr(px(8.))
                .text_size(px(12.))
                .text_color(c.faint)
                .child(text)
                .into_any_element(),
        );
    }

    if !tag.is_empty() {
        items.push(
            div()
                .id(SharedString::from(format!("{prefix}-tag")))
                .flex_none()
                .mr(px(8.))
                .px(px(6.))
                .py(px(1.5))
                .rounded(px(5.))
                .bg(c.hover)
                .text_size(px(11.))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.ink)
                .flex()
                .items_center()
                .gap(px(4.))
                .tooltip(tooltip("Server tag"))
                .children(
                    tag_badge
                        .and_then(|badge| media::get(badge, cx))
                        .map(|image| {
                            img(ImageSource::Render(image))
                                .size(px(14.))
                                .object_fit(gpui::ObjectFit::Contain)
                        }),
                )
                .child(tag.to_string())
                .into_any_element(),
        );
    }

    for (idx, badge) in badges.iter().take(model::MAX_BADGES).enumerate() {
        items.push(
            div()
                .flex_none()
                .mr(px(5.))
                .child(badge_item(
                    SharedString::from(format!("{prefix}-badge-{idx}")),
                    badge,
                    cx,
                ))
                .into_any_element(),
        );
    }
    if badges.len() > model::MAX_BADGES {
        let extra = badges.len() - model::MAX_BADGES;
        let tip: SharedString = badges[model::MAX_BADGES..]
            .iter()
            .map(|b| b.description.as_ref())
            .collect::<Vec<_>>()
            .join("\n")
            .into();
        items.push(
            div()
                .id(SharedString::from(format!("{prefix}-badge-overflow")))
                .flex_none()
                .mr(px(6.))
                .text_size(px(11.))
                .text_color(c.faint)
                .tooltip(tooltip(tip))
                .child(format!("+{extra}"))
                .into_any_element(),
        );
    }

    if !pronouns.is_empty() {
        items.push(
            div()
                .flex_none()
                .mr(px(8.))
                .px(px(6.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(c.hover)
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(c.ink)
                .child(pronouns.to_string())
                .into_any_element(),
        );
    }

    for (idx, &platform) in platforms.iter().enumerate() {
        // Explicit breathing room separating badges from the first platform/session icon.
        let left_gap = if idx == 0 && had_badges && pronouns.is_empty() {
            px(6.)
        } else if idx > 0 {
            px(8.)
        } else {
            px(0.)
        };
        items.push(
            div()
                .flex_none()
                .ml(left_gap)
                .child(platform_icon(
                    SharedString::from(format!("{prefix}-platform-{idx}")),
                    platform,
                    cx,
                ))
                .into_any_element(),
        );
    }

    div()
        .flex()
        .flex_wrap()
        .items_center()
        .mt(px(3.))
        .min_w_0()
        .children(items)
}

/// Fetches an HTTPS activity image through the shared icon cache when allowed.
fn activity_picture(
    image: &str,
    application_id: &str,
    allow_images: bool,
    cx: &mut App,
) -> Option<std::sync::Arc<gpui::RenderImage>> {
    if !allow_images {
        return None;
    }
    let url = aaacord_directory::presence::activity_image(image, application_id)?;
    if !url.starts_with("https://") {
        return None;
    }
    media::get(&media::Source::Icon(url.into()), cx)
}

/// Activity card used in profile and self-profile popouts.
pub fn activity_card(
    id: &str,
    activity: &Activity,
    now_ms: i64,
    allow_images: bool,
    actions: Vec<AnyElement>,
    cx: &mut App,
) -> impl IntoElement {
    let c = theme(cx).colors;
    let header = model::activity_header(activity);
    let title = activity.title().to_string();
    let subtitle = model::activity_state_line(activity);
    let timing = model::activity_timing(activity.start, activity.end, now_ms);

    let large_pic = activity_picture(
        &activity.large_image,
        &activity.application_id,
        allow_images,
        cx,
    );
    let small_pic = activity_picture(
        &activity.small_image,
        &activity.application_id,
        allow_images,
        cx,
    );
    let artwork: Option<AnyElement> = match (large_pic, small_pic) {
        (Some(large), small) => {
            let large_tip: SharedString = activity.large_text.to_string().into();
            let small_tip: SharedString = activity.small_text.to_string().into();
            Some(
                div()
                    .relative()
                    .flex_none()
                    .size(px(48.))
                    .child(
                        div()
                            .id(SharedString::from(format!("{id}-art-large")))
                            .size(px(48.))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .when(!large_tip.is_empty(), |this| {
                                this.tooltip(tooltip(large_tip))
                            })
                            .child(
                                img(ImageSource::Render(large))
                                    .size(px(48.))
                                    .rounded(px(6.))
                                    .object_fit(gpui::ObjectFit::Cover),
                            ),
                    )
                    .when_some(small, |this, small| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("{id}-art-small")))
                                .absolute()
                                .right(px(-3.))
                                .bottom(px(-3.))
                                .size(px(20.))
                                .p(px(1.5))
                                .rounded(px(10.))
                                .bg(c.bar)
                                .when(!small_tip.is_empty(), |d| d.tooltip(tooltip(small_tip)))
                                .child(
                                    img(ImageSource::Render(small))
                                        .size(px(17.))
                                        .rounded(px(8.5))
                                        .object_fit(gpui::ObjectFit::Cover),
                                ),
                        )
                    })
                    .into_any_element(),
            )
        }
        (None, Some(small)) => {
            let small_tip: SharedString = activity.small_text.to_string().into();
            Some(
                div()
                    .id(SharedString::from(format!("{id}-art-small")))
                    .flex_none()
                    .size(px(48.))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .when(!small_tip.is_empty(), |this| {
                        this.tooltip(tooltip(small_tip))
                    })
                    .child(
                        img(ImageSource::Render(small))
                            .size(px(48.))
                            .rounded(px(6.))
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .into_any_element(),
            )
        }
        (None, None) => None,
    };

    let has_art = artwork.is_some();
    let mut content = div().flex().flex_col().min_w_0().flex_1();
    if !header.is_empty() {
        content = content.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(c.faint)
                .child(header),
        );
    }
    if !title.is_empty() {
        content = content.child(
            div()
                .min_w_0()
                .truncate()
                .mt(px(2.))
                .text_size(px(13.5))
                .line_height(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.ink)
                .child(title),
        );
    }
    if !subtitle.is_empty() {
        content = content.child(
            div()
                .min_w_0()
                .truncate()
                .mt(px(1.))
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(c.faint)
                .child(subtitle),
        );
    }
    if let Some(timing) = timing {
        if !timing.total.is_empty() {
            let bar_w = if has_art { px(185.) } else { px(220.) };
            content = content
                .child(div().mt(px(7.)).child(progress(
                    SharedString::from(format!("{id}-progress")),
                    "Activity progress",
                    timing.progress,
                    bar_w,
                    Some(c.accent),
                    cx,
                )))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .mt(px(3.))
                        .text_size(px(11.))
                        .text_color(c.faint)
                        .child(timing.elapsed)
                        .child(timing.total),
                );
        } else {
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .mt(px(5.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(symbol("\u{e823}", px(11.), cx))
                    .child(timing.elapsed),
            );
        }
    }

    let top_row = div()
        .flex()
        .items_start()
        .gap(px(10.))
        .min_w_0()
        .when_some(artwork, |this, art| this.child(art))
        .child(content);

    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .flex_col()
        .mt(px(9.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(c.bar)
        .border_1()
        .border_color(c.line.opacity(0.4))
        .child(top_row)
        .when(!actions.is_empty(), |this| {
            this.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .mt(px(7.))
                    .children(actions),
            )
        })
}

/// Section heading (`ABOUT ME`, `ROLES`) in profile popouts.
pub fn section_heading(label: &'static str, cx: &App) -> Div {
    div()
        .mt(px(9.))
        .mb(px(2.))
        .text_size(px(10.))
        .line_height(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme(cx).colors.faint)
        .child(label.to_uppercase())
}
