//! Draft-only wallpaper controls. The preview holds a color sample, never a
//! second texture. The native picker is installed only for interactive windows.

use super::Addons;
use crate::{
    media,
    theme::{self, Sample, color, theme},
    ui::{
        Button, Slider, compact_text_field,
        form::{self, COLUMN_LABEL, field, group},
        tooltip,
    },
};
use aaacord_state::settings::Background;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, PathPromptOptions, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::input::{InputEvent, InputState};
use std::rc::Rc;

pub type ImagePicker = Rc<dyn Fn(&str) -> Option<String>>;

#[derive(Default)]
pub(super) struct Editor {
    picker: Option<ImagePicker>,
    native: bool,
    picking: Option<Task<()>>,
    accent: Option<(Entity<InputState>, Subscription)>,
    path: String,
    sample: Option<Sample>,
    loading: Option<Task<()>>,
    pub(super) reselected: bool,
}

impl Editor {
    pub(super) fn reset_input(&mut self) {
        self.accent = None;
        self.reselected = false;
    }
}

impl Addons {
    pub fn set_image_picker(&mut self, picker: ImagePicker) {
        self.background.picker = Some(picker);
    }

    pub(in crate::shell) fn enable_native_image_picker(&mut self) {
        self.background.native = true;
    }

    pub fn browse_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pick) = &self.background.picker {
            if let Some(path) = pick(&self.draft.background.path) {
                self.choose_background(path, cx);
            }
            return;
        }
        if !self.background.native || self.background.picking.is_some() {
            return;
        }
        // The Windows backend runs IFileOpenDialog on its own STA, serializes
        // prompts by owner, and cancels when this receiver or window goes away.
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose image".into()),
        });
        self.background.picking = Some(cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.background.picking = None;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first().and_then(|p| p.to_str()) {
                            this.choose_background(path.to_owned(), cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => this.set_feedback("Couldn’t open picker", cx),
                }
            });
        }));
    }

    fn choose_background(&mut self, path: String, cx: &mut Context<Self>) {
        if !Background::local_image(&path) {
            self.set_feedback("Choose a local PNG, JPG, WebP or BMP", cx);
            return;
        }
        let live = &self.store.read(cx).settings().background;
        self.background.reselected = live.enabled && live.path == path;
        self.draft.background.path = path;
        self.draft.background.enabled = true;
        self.background.path.clear();
        self.update_preview(cx);
        self.set_feedback("", cx);
    }

    fn clear_background(&mut self, cx: &mut Context<Self>) {
        self.background.picking = None;
        self.background.reselected = false;
        self.draft.background.path.clear();
        self.draft.background.enabled = false;
        self.update_preview(cx);
        self.set_feedback("", cx);
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let b = &self.draft.background;
        if !b.enabled || b.path.is_empty() {
            self.background.loading = None;
            self.background.path.clear();
            self.background.sample = None;
            return;
        }
        let path = &b.path;
        let live = &self.store.read(cx).settings().background;
        if !self.background.reselected && live.enabled && live.path == *path {
            // The shell owns this request, even if still loading or failed.
            // Reuse its sample when ready instead of reopening the file.
            self.background.loading = None;
            self.background.path.clone_from(path);
            self.background.sample = theme(cx).sample(path);
            return;
        }
        if self.background.path == *path {
            return;
        }
        self.background.loading = None;
        self.background.path.clone_from(path);
        self.background.sample = None;
        let path = path.clone();
        let task = cx.background_spawn(async move {
            let sample = media::wallpaper(&path).map(|image| Sample::extract(&image));
            (path, sample)
        });
        self.background.loading = Some(cx.spawn(async move |this, cx| {
            let (path, sample) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.draft.background.enabled && this.background.path == path {
                    this.background.sample = sample;
                    this.background.loading = None;
                    cx.notify();
                }
            });
        }));
    }

    fn accent_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let (field, _) = self.background.accent.get_or_insert_with(|| {
            let initial = self.draft.background.accent.clone().unwrap_or_default();
            let field = cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder("#RRGGBB");
                input.set_value(initial, window, cx);
                input
            });
            let sub = cx.subscribe(&field, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value();
                    this.draft.background.accent = (!value.is_empty()).then(|| value.to_string());
                    cx.notify();
                }
            });
            (field, sub)
        });
        field.clone()
    }

    fn set_accent(&mut self, value: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.background.accent.clone_from(&value);
        self.accent_input(window, cx).update(cx, |input, cx| {
            input.set_value(value.unwrap_or_default(), window, cx);
        });
        self.set_feedback("", cx);
    }

    pub(super) fn validate_background(&mut self, cx: &mut Context<Self>) -> bool {
        if self.draft.background.enabled && self.draft.background.path.is_empty() {
            self.set_feedback("Choose an image", cx);
            return false;
        }
        if let Some(accent) = &self.draft.background.accent
            && Background::hex(accent).is_none()
        {
            self.set_feedback("Use #RRGGBB or Auto", cx);
            return false;
        }
        true
    }

    pub(super) fn background_settings(
        &mut self,
        inner: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.update_preview(cx);
        let input = self.accent_input(window, cx);
        let b = &self.draft.background;
        let c = theme(cx).settings_colors();
        let swatches = theme::preview(&self.draft, self.background.sample);
        let name = b
            .path
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("No image");
        let preview = div()
            .flex()
            .flex_none()
            .border_1()
            .border_color(c.line)
            .children(
                [
                    swatches.base,
                    swatches.panel,
                    swatches.bar,
                    swatches.line,
                    swatches.hover,
                    swatches.selection,
                    swatches.accent,
                    swatches.ink,
                ]
                .map(|brush| div().w(px(18.)).h(px(15.)).bg(brush)),
            );
        let controls = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(24.))
            .child(self.check(
                "bg-match",
                "Match colors",
                b.match_colors,
                |s, on| s.background.match_colors = on,
                cx,
            ))
            .child(div().flex_1())
            .child(preview);
        let file =
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(name.to_owned())),
                )
                .child(Button::new("bg-choose", "Browse…").compact().on_click(
                    cx.listener(|this, _, window, cx| this.browse_background(window, cx)),
                ))
                .child(
                    Button::new("bg-clear", "Clear")
                        .compact()
                        .disabled(b.path.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.clear_background(cx))),
                );
        let swatches = [
            0x95BDFF, 0xC7A7F7, 0xF59FC4, 0xFFBC82, 0xEDCE72, 0x7AD7BC, 0x56C3D7,
        ];
        let accents = div()
            .flex()
            .flex_wrap()
            .flex_1()
            .items_center()
            .gap(px(5.))
            .children(swatches.into_iter().enumerate().map(|(index, rgb)| {
                let hex = format!("#{rgb:06X}");
                let selected = b
                    .accent
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(&hex));
                let label = SharedString::from(hex.clone());
                div()
                    .id(("bg-accent", index))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_selected(selected)
                    .tooltip(tooltip(label))
                    .size(px(20.))
                    .flex_none()
                    .border_1()
                    .border_color(if selected { c.ink } else { c.line })
                    .bg(color(rgb))
                    .cursor_pointer()
                    .focusable()
                    .tab_index(0)
                    .hover(move |s| s.border_color(c.ink))
                    .focus_visible(move |s| s.border_2().border_color(c.ink))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_accent(Some(hex.clone()), window, cx)
                    }))
            }))
            .child(div().flex_1())
            .child(
                div()
                    .w(px(96.))
                    .child(compact_text_field(&input, "Accent color", window, cx)),
            )
            .child(
                Button::new("bg-auto", "Auto")
                    .compact()
                    .on_click(cx.listener(|this, _, window, cx| this.set_accent(None, window, cx))),
            );
        let width = inner - COLUMN_LABEL;
        let slider = |id,
                      label,
                      value: i32,
                      set: fn(&mut aaacord_state::Settings, i32),
                      cx: &mut Context<Self>| {
            let this = cx.entity().downgrade();
            let slider = Slider::new(id, label, value as f32, 0. ..=100.)
                .step(1.)
                .width(form::slider_width(width))
                .on_change(move |value, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.edit(cx, |draft| set(draft, value.round() as i32));
                    });
                });
            field(
                label,
                COLUMN_LABEL,
                form::slider_row(slider, format!("{value}%")),
            )
        };
        group(
            "Picture and colors",
            div()
                .child(controls)
                .child(field("Image", COLUMN_LABEL, file))
                .child(slider(
                    "bg-opacity",
                    "Opacity",
                    b.opacity,
                    |s, v| s.background.opacity = v,
                    cx,
                ))
                .child(slider(
                    "bg-tint",
                    "Tint",
                    b.tint,
                    |s, v| s.background.tint = v,
                    cx,
                ))
                .child(slider(
                    "bg-contrast",
                    "Contrast",
                    b.contrast,
                    |s, v| s.background.contrast = v,
                    cx,
                ))
                .child(field("Accent", COLUMN_LABEL, accents)),
            &c,
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{shell::tests::BackgroundFile, store::Store};
    use gpui::TestAppContext;

    #[gpui::test]
    fn picker_and_palette_preview_are_draft_only_until_apply(cx: &mut TestAppContext) {
        let file = BackgroundFile::new("draft");
        cx.update(|cx| crate::init(cx, Default::default(), false));
        let store = cx.new(|_| Store::demo(Default::default(), None));
        let (prefs, cx) = cx.add_window_view(|window, cx| Addons::new(store.clone(), window, cx));
        let path = file.0.clone();
        cx.update(|window, cx| {
            prefs.update(cx, |prefs, cx| {
                prefs.show("background", window, cx);
                prefs.set_image_picker(Rc::new(move |_| Some(path.clone())));
                prefs.browse_background(window, cx);
                prefs.edit(cx, |s| {
                    s.background.tint = 83;
                    s.background.contrast = 64;
                    s.background.opacity = 72;
                });
                prefs.accent_input(window, cx).update(cx, |input, cx| {
                    input.focus(window, cx);
                });
            })
        });
        cx.run_until_parked();
        cx.simulate_input("#ff0088");
        cx.run_until_parked();
        prefs.read_with(cx, |prefs, cx| {
            assert!(prefs.background.sample.is_some());
            assert_eq!(prefs.draft().background.path, file.0);
            assert!(!theme(cx).matched());
            let preview = theme::preview(prefs.draft(), prefs.background.sample);
            assert_eq!(preview.accent, color(0xff0088));
            assert_ne!(preview.panel, theme(cx).colors.panel);
        });
        assert!(!store.read_with(cx, |s, _| s.settings().background.enabled));
        assert!(prefs.update(cx, |prefs, cx| prefs.apply(cx)));
        let saved = store.read_with(cx, |s, _| s.settings().background.clone());
        assert!(saved.enabled);
        assert_eq!((saved.opacity, saved.tint, saved.contrast), (72, 83, 64));
        assert_eq!(saved.accent.as_deref(), Some("#FF0088"));
        cx.update(|window, cx| {
            prefs.update(cx, |prefs, cx| {
                prefs.set_accent(None, window, cx);
                assert_eq!(prefs.draft().background.accent, None);
                prefs.set_image_picker(Rc::new(|_| None));
                prefs.browse_background(window, cx);
                assert_eq!(prefs.draft().background.path, file.0);
                prefs.clear_background(cx);
                assert!(!prefs.draft().background.enabled);
                assert!(prefs.draft().background.path.is_empty());
                prefs.cancel(window, cx);
                assert_eq!(store.read(cx).settings().background, saved);
            })
        });
    }

    #[gpui::test]
    fn external_appearance_updates_do_not_overwrite_pending_edits(cx: &mut TestAppContext) {
        let file = BackgroundFile::new("import");
        cx.update(|cx| crate::init(cx, Default::default(), false));
        let store = cx.new(|_| Store::demo(Default::default(), None));
        let (prefs, cx) = cx.add_window_view(|window, cx| Addons::new(store.clone(), window, cx));
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| p.show("background", window, cx));
        });
        store.update(cx, |s, cx| {
            s.configure(cx, |s| {
                s.palette = theme::Palette::TokyoNight;
                s.background.path.clone_from(&file.0);
            })
        });
        cx.run_until_parked();
        prefs.update(cx, |p, cx| {
            assert_eq!(p.draft.palette, theme::Palette::TokyoNight);
            assert_eq!(p.draft.background.path, file.0);
            // A disabled add-on with a remembered path does no preview I/O.
            assert!(p.background.path.is_empty() && p.background.sample.is_none());
            assert!(p.background.loading.is_none());
            p.edit(cx, |s| s.background.opacity = 47);
        });
        store.update(cx, |s, cx| {
            s.configure(cx, |s| {
                s.light = true;
                s.background.opacity = 31;
            })
        });
        cx.run_until_parked();
        assert!(prefs.update(cx, |p, cx| p.apply(cx)));
        store.read_with(cx, |s, _| {
            assert!(s.settings().light);
            assert_eq!(s.settings().background.opacity, 47);
            assert_eq!(s.settings().background.path, file.0);
        });
    }

    #[gpui::test]
    fn invalid_picker_and_hex_never_reach_store_and_ok_saves_auto(cx: &mut TestAppContext) {
        let file = BackgroundFile::new("ok");
        cx.update(|cx| crate::init(cx, Default::default(), false));
        let store = cx.new(|_| Store::demo(Default::default(), None));
        let (prefs, cx) = cx.add_window_view(|window, cx| Addons::new(store.clone(), window, cx));
        cx.update(|window, cx| {
            prefs.update(cx, |prefs, cx| {
                prefs.show("background", window, cx);
                prefs.edit(cx, |s| s.background.enabled = true);
                assert!(!prefs.apply(cx));
                prefs.set_image_picker(Rc::new(|_| Some("//server/art.png".into())));
                prefs.browse_background(window, cx);
                assert!(prefs.draft.background.path.is_empty());
                assert!(!prefs.feedback().is_empty());
                prefs.choose_background(file.0.clone(), cx);
                prefs.set_accent(Some("bad".into()), window, cx);
                assert!(!prefs.apply(cx));
                assert!(!store.read(cx).settings().background.enabled);
                prefs.set_accent(None, window, cx);
                prefs.ok(window, cx);
                let saved = &store.read(cx).settings().background;
                assert_eq!(saved.accent, None);
                assert_eq!(saved.path, file.0);
            })
        });
    }
}
