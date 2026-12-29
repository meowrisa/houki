//! What a view holds only while it is being drawn: level meters and a redraw timer.
//!
//! GPUI drops an element's keyed state after the first frame that does not draw it, so a
//! lease taken in `render` ends when the view is hidden, swapped out or closed, without
//! the host having to say so.

use super::CallCenter;
use gpui::{App, Context, ElementId, Entity, Task, Window};
use std::time::Duration;

pub(crate) struct Lease {
    center: Entity<CallCenter>,
    meters: bool,
    every: Option<Duration>,
    _tick: Option<Task<()>>,
}

impl Lease {
    fn new(center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|lease, cx| {
            if lease.meters {
                lease.center.update(cx, |c, _| c.watch_meters(false));
            }
        })
        .detach();
        Self {
            center,
            meters: false,
            every: None,
            _tick: None,
        }
    }

    fn set(&mut self, meters: bool, every: Option<Duration>, cx: &mut Context<Self>) {
        if meters != self.meters {
            self.meters = meters;
            self.center.update(cx, |c, _| c.watch_meters(meters));
        }
        if every != self.every {
            self.every = every;
            self._tick = every.map(|every| {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(every).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                })
            });
        }
    }
}

/// Call from `render`: meters are watched and the view redraws every `every` for as long
/// as the view keeps being drawn and keeps asking.
pub(crate) fn hold(
    center: &Entity<CallCenter>,
    meters: bool,
    every: Option<Duration>,
    window: &mut Window,
    cx: &mut App,
) {
    let owner = center.clone();
    let lease =
        window.use_keyed_state(ElementId::Name("aaacord-call-lease".into()), cx, |_, cx| {
            Lease::new(owner, cx)
        });
    lease.update(cx, |lease, cx| lease.set(meters, every, cx));
}
