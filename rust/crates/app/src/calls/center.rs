//! The UI's view of calls and streams: the latest state from the engine, and the one way
//! to ask for something.
//!
//! Shared call interface between the UI views and the call controller.

use aaacord_session::calls::contract::{CallCmd, CallSnapshot, CallUpdate, DeviceList, Levels};
use aaacord_types::{
    Id, Text,
    media::{CaptureSource, Picture},
};
use gpui::{Context, EventEmitter};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Debug)]
pub enum CallCenterEvent {
    /// Call, ring, stream or recording state.
    Changed,
    Levels,
    Devices,
    Sources,
    Thumbnail {
        source: CaptureSource,
        picture: Option<Picture>,
    },
    SharedPicture,
    /// A new picture of this owner's stream.
    WatchedPicture(Id),
    Memo {
        data: Arc<[u8]>,
        seconds: f64,
        waveform: Arc<[u8]>,
    },
    Notice(Text),
    Failed(Text),
}

/// What the local picture shows: the share, else the preview.
fn shown(snapshot: &CallSnapshot) -> Option<Option<&CaptureSource>> {
    match &snapshot.sharing {
        Some(sharing) => Some(sharing.source.as_ref()),
        None => snapshot.previewing.as_ref().map(Some),
    }
}

type Sink = Box<dyn FnMut(CallCmd)>;

/// Views subscribe to this entity and call [`CallCenter::send`]. In the demo, and until an
/// account is live, there is no sink: [`CallCenter::available`] is false and controls are
/// shown disabled.
#[derive(Default)]
pub struct CallCenter {
    self_id: Id,
    sink: Option<Sink>,
    snapshot: Arc<CallSnapshot>,
    levels: Levels,
    devices: DeviceList,
    sources: Vec<CaptureSource>,
    shared: Option<Picture>,
    watched: HashMap<Id, Picture>,
    meters: usize,
}

impl EventEmitter<CallCenterEvent> for CallCenter {}

impl CallCenter {
    /// Connects the engine, or disconnects it and forgets everything with `None`.
    pub fn connect(&mut self, self_id: Id, sink: Option<Sink>, cx: &mut Context<Self>) {
        *self = Self {
            self_id,
            sink,
            meters: self.meters,
            ..Self::default()
        };
        if self.meters > 0 {
            self.send(CallCmd::Meters(true));
        }
        cx.emit(CallCenterEvent::Changed);
        cx.notify();
    }

    pub fn available(&self) -> bool {
        self.sink.is_some()
    }

    /// Hands a user action to the engine. Returns false when there is none.
    pub fn send(&mut self, command: CallCmd) -> bool {
        match &mut self.sink {
            Some(sink) => {
                sink(command);
                true
            }
            None => false,
        }
    }

    /// Call with `true` when a view with meters appears and `false` when it goes away.
    pub fn watch_meters(&mut self, watching: bool) {
        let before = self.meters > 0;
        self.meters = if watching {
            self.meters + 1
        } else {
            self.meters.saturating_sub(1)
        };
        let after = self.meters > 0;
        if before != after {
            self.send(CallCmd::Meters(after));
        }
        if !after {
            self.levels = Levels::default();
        }
    }

    pub fn self_id(&self) -> &Id {
        &self.self_id
    }
    pub fn snapshot(&self) -> &Arc<CallSnapshot> {
        &self.snapshot
    }
    pub fn levels(&self) -> &Levels {
        &self.levels
    }
    pub fn devices(&self) -> &DeviceList {
        &self.devices
    }
    pub fn sources(&self) -> &[CaptureSource] {
        &self.sources
    }
    /// Our own share, or the preview before it.
    pub fn shared_picture(&self) -> Option<&Picture> {
        self.shared.as_ref()
    }
    /// The newest picture of a watched stream.
    pub fn watched_picture(&self, owner: &str) -> Option<&Picture> {
        self.watched.get(owner)
    }

    pub fn apply(&mut self, update: CallUpdate, cx: &mut Context<Self>) {
        let event = match update {
            CallUpdate::Snapshot(next) => {
                // Nor one source under the name of another.
                if shown(&next).is_none() || shown(&next) != shown(&self.snapshot) {
                    self.shared = None;
                }
                // A stream that is watched again starts without its old picture.
                self.watched
                    .retain(|owner, _| next.watched(owner).is_some());
                self.snapshot = next;
                CallCenterEvent::Changed
            }
            CallUpdate::Levels(levels) => {
                if self.meters == 0 || levels == self.levels {
                    return;
                }
                self.levels = levels;
                CallCenterEvent::Levels
            }
            CallUpdate::Devices(devices) => {
                self.devices = devices;
                CallCenterEvent::Devices
            }
            CallUpdate::Sources(sources) => {
                self.sources = sources;
                CallCenterEvent::Sources
            }
            CallUpdate::Thumbnail { source, picture } => {
                CallCenterEvent::Thumbnail { source, picture }
            }
            CallUpdate::SharedPicture(picture) => {
                if shown(&self.snapshot).is_none() {
                    return;
                }
                self.shared = Some(picture);
                CallCenterEvent::SharedPicture
            }
            CallUpdate::WatchedPicture { owner, picture } => {
                if self.snapshot.watched(&owner).is_none() {
                    return;
                }
                self.watched.insert(owner.clone(), picture);
                CallCenterEvent::WatchedPicture(owner)
            }
            CallUpdate::Memo {
                data,
                seconds,
                waveform,
            } => CallCenterEvent::Memo {
                data,
                seconds,
                waveform,
            },
            CallUpdate::Notice(text) => CallCenterEvent::Notice(text),
            CallUpdate::Failed(text) => CallCenterEvent::Failed(text),
        };
        cx.emit(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_session::calls::contract::{StreamPhase, StreamState};
    use gpui::{AppContext as _, TestAppContext};
    use std::{cell::RefCell, rc::Rc};

    fn watching(owners: &[&str]) -> CallUpdate {
        let state = |owner: &&str| StreamState {
            owner: (*owner).into(),
            phase: StreamPhase::Live,
            source: None,
            sound: false,
            viewers: vec![],
            size: None,
        };
        CallUpdate::Snapshot(Arc::new(CallSnapshot {
            watching: owners.iter().map(state).collect(),
            ..CallSnapshot::default()
        }))
    }

    #[gpui::test]
    fn a_picture_never_outlives_its_stream(cx: &mut TestAppContext) {
        let center = cx.new(|_| CallCenter::default());
        let of = |owner: &str, shade: u8| CallUpdate::WatchedPicture {
            owner: owner.into(),
            picture: Picture::new(1, 1, vec![shade; 4]).unwrap(),
        };
        let shade = |center: &CallCenter, owner| center.watched_picture(owner).map(|p| p.bgra()[0]);
        center.update(cx, |center, cx| {
            center.apply(of("1", 1), cx);
            assert_eq!(shade(center, "1"), None, "nothing is being watched");
            center.apply(watching(&["1", "2"]), cx);
            center.apply(of("1", 1), cx);
            center.apply(of("2", 2), cx);
            center.apply(of("3", 3), cx);
            assert_eq!(shade(center, "1"), Some(1));
            assert_eq!(shade(center, "2"), Some(2));
            assert_eq!(shade(center, "3"), None, "not watched");
            center.apply(watching(&["2"]), cx);
            assert_eq!(shade(center, "2"), Some(2), "the other carries on");
            center.apply(watching(&["1", "2"]), cx);
            assert_eq!(shade(center, "1"), None, "watched again");
        });
    }

    #[gpui::test]
    fn a_preview_carries_into_its_own_share_only(cx: &mut TestAppContext) {
        let source = |handle| CaptureSource {
            kind: aaacord_types::media::CaptureKind::Window,
            handle,
            process: 1,
            title: "w".into(),
            detail: "a".into(),
        };
        let snapshot = |previewing, sharing: Option<isize>| {
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                previewing,
                sharing: sharing.map(|handle| StreamState {
                    owner: "9".into(),
                    phase: StreamPhase::Starting,
                    source: Some(source(handle)),
                    sound: false,
                    viewers: vec![],
                    size: None,
                }),
                ..CallSnapshot::default()
            }))
        };
        let center = cx.new(|_| CallCenter::default());
        let picture = Picture::new(1, 1, vec![0; 4]).unwrap();
        center.update(cx, |center, cx| {
            center.apply(CallUpdate::SharedPicture(picture.clone()), cx);
            assert!(center.shared_picture().is_none(), "nothing is captured");
            center.apply(snapshot(Some(source(1)), None), cx);
            center.apply(CallUpdate::SharedPicture(picture.clone()), cx);
            center.apply(snapshot(None, Some(1)), cx);
            assert!(center.shared_picture().is_some(), "same source");
            center.apply(snapshot(Some(source(2)), None), cx);
            assert!(center.shared_picture().is_none(), "another source");
        });
    }

    #[gpui::test]
    fn meters_are_requested_once_and_only_while_seen(cx: &mut TestAppContext) {
        let center = cx.new(|_| CallCenter::default());
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = sent.clone();
        center.update(cx, |center, cx| {
            assert!(!center.send(CallCmd::Leave), "no engine in the demo");
            center.watch_meters(true);
            center.connect(
                "9".into(),
                Some(Box::new(move |c| log.borrow_mut().push(format!("{c:?}")))),
                cx,
            );
            center.watch_meters(true);
            center.watch_meters(false);
            center.watch_meters(false);
        });
        assert_eq!(*sent.borrow(), ["Meters(true)", "Meters(false)"]);
    }
}
