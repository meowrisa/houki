//! Progress bar, unread badge, avatar and separators.

use crate::theme::theme;
use gpui::{
    App, Div, ElementId, FontWeight, Hsla, ImageSource, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderImage, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px, relative,
};
use std::sync::Arc;

/// A thin determinate progress bar; `value` is 0..=1.
pub fn progress(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    value: f32,
    width: Pixels,
    fill: Option<Hsla>,
    cx: &App,
) -> impl IntoElement {
    let c = theme(cx).colors;
    let value = if value.is_finite() {
        value.clamp(0., 1.)
    } else {
        0.
    };
    div()
        .id(id)
        .role(Role::ProgressIndicator)
        .aria_label(name.into())
        .aria_numeric_value((value * 100.).into())
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .flex_none()
        .w(width)
        .h(px(5.))
        .bg(c.hover)
        .rounded(px(1.))
        .child(
            div()
                .h_full()
                .w(relative(value))
                .rounded(px(1.))
                .bg(fill.unwrap_or(c.accent)),
        )
}

/// A circular theme-synced filled unread count badge.
pub fn badge(count: u32, cx: &App) -> Div {
    let c = theme(cx).accent_colors();
    let text = if count > 999 {
        "999+".to_string()
    } else {
        count.to_string()
    };
    let single = text.len() == 1;
    let pill = div()
        .flex_none()
        .h(px(18.))
        .rounded(px(9.))
        .bg(c.accent)
        .flex()
        .items_center()
        .justify_center()
        .text_center()
        .text_size(px(11.))
        .line_height(px(11.))
        .pb(px(1.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(crate::theme::on_accent(c));
    let pill = if single {
        pill.w(px(18.))
    } else {
        pill.min_w(px(18.)).px(px(5.))
    };
    pill.child(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Online,
    Idle,
    DoNotDisturb,
    Offline,
}

impl Presence {
    pub fn label(self) -> &'static str {
        match self {
            Presence::Online => "online",
            Presence::Idle => "idle",
            Presence::DoNotDisturb => "do not disturb",
            Presence::Offline => "offline",
        }
    }
}

/// A square or round picture with an optional presence dot. Without a picture it shows the
/// first letter on the tint color, or a plain tile while the picture is still loading.
#[derive(IntoElement)]
pub struct Avatar {
    name: SharedString,
    image: Option<Arc<RenderImage>>,
    loading: bool,
    tint: Hsla,
    size: Pixels,
    round: bool,
    presence: Option<Presence>,
    backdrop: Option<Hsla>,
    dim: bool,
}

impl Avatar {
    pub fn new(name: impl Into<SharedString>, size: Pixels) -> Self {
        Self {
            name: name.into(),
            image: None,
            loading: false,
            tint: Hsla::default(),
            size,
            round: false,
            presence: None,
            backdrop: None,
            dim: false,
        }
    }
    pub fn image(mut self, image: Option<Arc<RenderImage>>) -> Self {
        self.image = image;
        self
    }
    /// Whether a missing picture is on its way; see [`crate::face::loading`].
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }
    /// Placeholder circle color when there is no picture.
    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = tint;
        self
    }
    pub fn round(mut self, round: bool) -> Self {
        self.round = round;
        self
    }
    pub fn presence(mut self, presence: Option<Presence>) -> Self {
        self.presence = presence;
        self
    }
    /// The color behind the avatar, used to cut the presence dot out of the picture.
    pub fn backdrop(mut self, color: Hsla) -> Self {
        self.backdrop = Some(color);
        self
    }
    pub fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }
}

impl RenderOnce for Avatar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme(cx).colors;
        let size = self.size;
        let radius = if self.round { size / 2. } else { px(0.) };
        let label: SharedString = match self.presence {
            Some(presence) => format!("{}, {}", self.name, presence.label()).into(),
            None => self.name.clone(),
        };
        let mut picture = div()
            .size(size)
            .flex_none()
            .when(self.dim, |this| this.opacity(0.5));
        picture = match self.image {
            Some(image) => picture.child(
                img(ImageSource::Render(image))
                    .size(size)
                    .rounded(radius)
                    .object_fit(gpui::ObjectFit::Cover),
            ),
            None if self.loading => picture.rounded(radius).bg(c.hover),
            None => picture
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .bg(self.tint)
                .text_size(size * 0.45)
                .line_height(size * 0.6)
                .text_color(c.base)
                .child(
                    self.name
                        .chars()
                        .next()
                        .map(|letter| letter.to_uppercase().to_string())
                        .unwrap_or_default(),
                ),
        };
        // The dot hangs 4 px outside the picture, as the 27 px grid around a 23 px image does.
        let overhang = if self.presence.is_some() {
            px(4.)
        } else {
            px(0.)
        };
        let backdrop = self.backdrop.unwrap_or(c.panel);
        div()
            .id(gpui::ElementId::Name(
                format!("avatar-{}", self.name).into(),
            ))
            .role(Role::Image)
            .aria_label(label)
            .flex_none()
            .relative()
            .w(size + overhang)
            .h(size + overhang)
            .child(picture)
            .when_some(self.presence, |this, presence| {
                let dot = match presence {
                    Presence::Online => div().bg(c.good),
                    Presence::Idle => div().bg(c.idle),
                    Presence::DoNotDisturb => div()
                        .bg(c.danger)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().w(px(4.)).h(px(2.)).bg(backdrop)),
                    Presence::Offline => div().border_2().border_color(c.faint),
                };
                this.child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .size(px(12.))
                        .rounded(px(6.))
                        .bg(backdrop)
                        .p(px(2.))
                        .child(dot.size(px(8.)).rounded(px(4.))),
                )
            })
    }
}

/// A 1 px horizontal rule with the menu margins.
pub fn separator(cx: &App) -> Div {
    div()
        .h(px(1.))
        .mx(px(4.))
        .my(px(3.))
        .bg(theme(cx).colors.line)
}

pub fn vertical_separator(cx: &App) -> Div {
    div()
        .w(px(1.))
        .h_full()
        .mx(px(3.))
        .bg(theme(cx).colors.line)
}
