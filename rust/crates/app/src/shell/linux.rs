//! What the shell does differently on Linux: hearing of minimizes, and notifications that
//! do not depend on the tray.

use super::Shell;
use crate::platform::linux::{
    notify::{Event, Notifier},
    window,
};
use aaacord_types::Id;
use gpui::{Context, Task, Window};

#[derive(Default)]
pub(super) struct Desktop {
    notifier: Option<Notifier>,
    clicks: Option<Task<()>>,
    state: Option<Task<()>>,
}

impl Shell {
    /// An X11 minimize changes nothing GPUI observes, so it is watched for directly.
    pub(super) fn watch_window_state(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(mut changes) = window::state_changes(window) else {
            return;
        };
        let main = window.window_handle();
        self.desktop.state = Some(cx.spawn(async move |this, cx| {
            while changes.recv().await.is_some() {
                let alive = main.update(cx, |_, window, cx| {
                    if crate::frame::is_minimized(window) {
                        this.update(cx, |shell, cx| shell.hide_minimized(window, cx))
                            .is_ok()
                    } else {
                        true
                    }
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn notify_desktop(
        &mut self,
        title: String,
        body: String,
        room: Option<Id>,
        cx: &mut Context<Self>,
    ) {
        if self.desktop.notifier.is_none() {
            let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
            self.desktop.notifier = Notifier::start(events);
            self.desktop.clicks = Some(cx.spawn(async move |this, cx| {
                while let Some(event) = received.recv().await {
                    let alive = this.update(cx, |shell, cx| match event {
                        Event::Open(room) => {
                            if let Some(room) = room {
                                shell.open(room, cx);
                            }
                            shell.show_main(cx);
                        }
                        Event::Unavailable => {
                            shell.tell("Desktop notifications are unavailable.", cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
        if let Some(notifier) = &self.desktop.notifier {
            notifier.show(title, body, room);
        }
    }
}
