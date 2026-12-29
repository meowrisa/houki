//! Ringing: the incoming call bar (`IncomingCall`) and the outgoing ring with Cancel.
//! It never takes focus and answers only an explicit click or key.

use super::{CallCenter, CallCenterEvent, actions, model, widgets::probe};
use crate::{
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_types::Id;
use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};

pub struct RingBar {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    _events: Vec<Subscription>,
}

/// What the bar is showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ringing {
    Incoming { channel: Id, name: SharedString },
    Outgoing { name: SharedString },
}

impl RingBar {
    /// Place it at the top of the chat column, above the header. It takes no height while
    /// nothing rings.
    pub fn new(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let events = vec![
            cx.subscribe(&store, |_, _, event, cx| {
                if matches!(event, StoreEvent::Sidebar) {
                    cx.notify();
                }
            }),
            cx.subscribe(&center, |_, _, event, cx| {
                if matches!(event, CallCenterEvent::Changed) {
                    cx.notify();
                }
            }),
        ];
        Self {
            store,
            center,
            _events: events,
        }
    }

    /// An incoming ring is shown before our own outgoing one.
    pub fn ringing(&self, cx: &App) -> Option<Ringing> {
        let center = self.center.read(cx);
        let store = self.store.read(cx);
        let name = |id: &Id| -> SharedString {
            store
                .workspace()
                .room(id)
                .map(|r| r.channel.name.to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Direct message".into())
                .into()
        };
        let snapshot = center.snapshot();
        let call = snapshot.call.as_ref();
        if let Some(channel) = &snapshot.incoming
            && model::call_in(snapshot, channel).is_none()
        {
            return Some(Ringing::Incoming {
                channel: channel.clone(),
                name: name(channel),
            });
        }
        let call = call.filter(|c| c.ringing_out)?;
        Some(Ringing::Outgoing {
            name: call.target.channel().map_or_else(|| "".into(), name),
        })
    }

    pub fn answer(&mut self, cx: &mut Context<Self>) {
        if let Some(Ringing::Incoming { channel, .. }) = self.ringing(cx) {
            actions::answer(&self.store, &self.center, &channel, cx);
        }
    }

    pub fn decline(&mut self, cx: &mut Context<Self>) {
        if let Some(Ringing::Incoming { channel, .. }) = self.ringing(cx) {
            actions::decline(&self.center, &channel, cx);
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if matches!(self.ringing(cx), Some(Ringing::Outgoing { .. })) {
            actions::leave(&self.center, cx);
        }
    }
}

impl Render for RingBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let Some(ringing) = self.ringing(cx) else {
            return div().into_any_element();
        };
        let busy = self.center.read(cx).snapshot().call.is_some();
        let text: SharedString = match &ringing {
            Ringing::Incoming { name, .. } => format!("Incoming call   ·   {name}").into(),
            Ringing::Outgoing { name } => format!("Ringing {name}…").into(),
        };
        let buttons = match ringing {
            Ringing::Incoming { .. } => {
                let tip = if busy {
                    "Leave your current call to answer"
                } else {
                    "Answer voice call"
                };
                vec![
                    probe(
                        "ring-answer",
                        Button::new("ring-answer", "Answer")
                            .flat()
                            .color(c.good)
                            .padding_x(px(10.))
                            .tooltip(tip)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.answer(cx))),
                    ),
                    probe(
                        "ring-decline",
                        Button::new("ring-decline", "Decline")
                            .flat()
                            .color(c.danger)
                            .padding_x(px(10.))
                            .on_click(cx.listener(|this, _, _, cx| this.decline(cx))),
                    ),
                ]
            }
            Ringing::Outgoing { .. } => vec![probe(
                "ring-cancel",
                Button::new("ring-cancel", "Cancel")
                    .flat()
                    .color(c.danger)
                    .padding_x(px(10.))
                    .tooltip("Stop ringing and leave the call")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )],
        };
        div()
            .id("ring-bar")
            .role(Role::Alert)
            .aria_label(text.clone())
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .px(px(8.))
            .py(px(3.))
            .bg(c.selection)
            .text_color(c.ink)
            .child(
                div()
                    .id("ring-text")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(crate::ui::tooltip(text.clone()))
                    .child(text),
            )
            .children(buttons)
            .into_any_element()
    }
}
