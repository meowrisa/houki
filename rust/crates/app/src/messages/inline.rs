//! What a message row loads from elsewhere or keeps moving: remote pictures, videos and
//! animated GIFs.
//!
//! A list owns one [`Inline`]. A player or animation exists only while its box is drawn:
//! each box marks itself as painted, and what was not painted is dropped, which releases
//! the engine and its buffers. A list that is not drawn at all (a hidden tab) drops
//! everything.
//!
//! Nothing here can reach the network by itself: remote media is asked of the
//! [`MediaServices`] the window installs, under the same URL and size gate.

use super::{
    animation::{self, GifView, Origin},
    parts::{self, MediaBox, MediaKind, Part, noun},
};
use crate::{
    chat_list::{ChatEvent, ChatList},
    media::{self, Remote, Source},
    theme::{Theme, theme},
    video::{Engine, Loaded, Loader, Location, MediaItem, MediaPlayer, PlayerSetup, RemoteMedia},
};
use aaacord_session::TransportGuard;
use aaacord_voice::devices::AudioDevices;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, CursorStyle, Entity, FontWeight, Global,
    ImageSource, InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, WeakEntity, Window, canvas,
    div, img, prelude::FluentBuilder as _, px,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

pub(crate) const FAILED: &str = "Image unavailable · Retry";
/// Players kept alive by one list.
const PLAYERS: usize = 3;

/// The way to media that is not on this PC, and the video engine. The window installs it
/// once per signed-in session; without it rows show only what is local.
#[derive(Clone, Default)]
pub struct MediaServices {
    pub loader: Loader,
    pub engine: Option<Engine>,
}

impl Global for MediaServices {}

impl MediaServices {
    /// Downloads over `guard`'s transport, refused while it is offline, and plays sound
    /// on the output device `output` of `devices`.
    pub fn new(
        guard: Arc<TransportGuard>,
        devices: Arc<dyn AudioDevices>,
        output: impl Into<String>,
    ) -> Self {
        #[cfg(windows)]
        let engine = Some(crate::video::playback_engine(devices, output));
        #[cfg(not(windows))]
        let engine = {
            let _ = (devices, output);
            None
        };
        Self {
            loader: Some(Rc::new(RemoteMedia::new(guard))),
            engine,
        }
    }

    pub fn install(self, cx: &mut App) {
        cx.set_global(self);
    }

    pub(crate) fn of(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }
}

/// A box of one message.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub message: SharedString,
    pub media: SharedString,
}

impl Key {
    /// Unique across messages: what reveal and favorite events carry.
    pub fn item(&self) -> SharedString {
        format!("{}/{}", self.message, self.media).into()
    }
}

enum Live {
    Video(Entity<MediaPlayer>),
    Gif(Entity<GifView>),
}

/// The media state of one list.
#[derive(Default)]
pub(crate) struct Inline {
    /// What the reader asked for: loaded even while automatic loading is off.
    asked: HashSet<Key>,
    /// Videos to open and start when their box is next on screen.
    starting: HashSet<Key>,
    /// Oldest first.
    live: Vec<(Key, Live)>,
    /// The boxes painted in this frame.
    pub seen: Rc<RefCell<HashSet<Key>>>,
}

/// What drawing one row's boxes needs to know.
pub(crate) struct RowMedia {
    message: SharedString,
    views: HashMap<SharedString, AnyView>,
    asked: HashSet<SharedString>,
    starting: HashSet<SharedString>,
    seen: Rc<RefCell<HashSet<Key>>>,
}

impl Inline {
    pub fn row(&self, message: &SharedString) -> RowMedia {
        let of = |set: &HashSet<Key>| {
            set.iter()
                .filter(|key| key.message == *message)
                .map(|key| key.media.clone())
                .collect()
        };
        RowMedia {
            message: message.clone(),
            views: self
                .live
                .iter()
                .filter(|(key, _)| key.message == *message)
                .map(|(key, live)| {
                    let view = match live {
                        Live::Video(player) => player.clone().into(),
                        Live::Gif(gif) => gif.clone().into(),
                    };
                    (key.media.clone(), view)
                })
                .collect(),
            asked: of(&self.asked),
            starting: of(&self.starting),
            seen: self.seen.clone(),
        }
    }

    /// The reader opened a cover: what is under it loads, and a video there starts.
    pub fn revealed(&mut self, message: &SharedString, under: &[Part], start: bool) {
        parts::boxes(under, &|_| true, &mut |media, _| {
            let key = Key {
                message: message.clone(),
                media: media.key.clone(),
            };
            if start && media.is_video() {
                self.starting.insert(key.clone());
            }
            self.asked.insert(key);
        });
    }

    pub fn ask(&mut self, key: Key) {
        self.asked.insert(key);
    }

    fn position(&self, key: &Key) -> Option<usize> {
        self.live.iter().position(|(live, _)| live == key)
    }

    #[cfg(test)]
    pub fn player(&self, key: &Key) -> Option<&Entity<MediaPlayer>> {
        match &self.live.get(self.position(key)?)?.1 {
            Live::Video(player) => Some(player),
            Live::Gif(_) => None,
        }
    }

    pub fn gif(&self, key: &Key) -> Option<&Entity<GifView>> {
        match &self.live.get(self.position(key)?)?.1 {
            Live::Gif(gif) => Some(gif),
            Live::Video(_) => None,
        }
    }

    #[cfg(test)]
    pub fn live(&self) -> usize {
        self.live.len()
    }

    /// Drops one player to make room, a stopped one first.
    fn make_room(&mut self, cx: &App) {
        loop {
            let videos: Vec<(usize, bool)> = self
                .live
                .iter()
                .enumerate()
                .filter_map(|(at, (_, live))| match live {
                    Live::Video(player) => Some((at, player.read(cx).status().playing)),
                    Live::Gif(_) => None,
                })
                .collect();
            if videos.len() < PLAYERS {
                return;
            }
            let victim = videos
                .iter()
                .find(|(_, playing)| !playing)
                .unwrap_or(&videos[0])
                .0;
            self.live.remove(victim);
        }
    }

    /// Makes the player or animation of a box that is on screen or was just clicked.
    pub fn start(
        &mut self,
        key: Key,
        media: &MediaBox,
        revealed: bool,
        window: &mut Window,
        cx: &mut Context<ChatList>,
    ) {
        let asked = self.starting.remove(&key);
        if self.position(&key).is_some() {
            return;
        }
        let services = MediaServices::of(cx);
        let location = media.location();
        if location == Location::Missing {
            return;
        }
        if !media.is_video() {
            let gif = cx.new(|cx| GifView::new(Origin(location), services.loader, window, cx));
            self.live.push((key, Live::Gif(gif)));
            cx.notify();
            return;
        }
        self.make_room(cx);
        let item = MediaItem::new(key.item(), media.name.clone(), media.kind, location);
        let setup = PlayerSetup {
            engine: services.engine,
            loader: services.loader,
            autoplay_gifs: media.auto,
            shown: true,
            revealed,
        };
        let player = cx.new(|cx| MediaPlayer::new(item, setup, window, cx));
        if asked {
            player.update(cx, |player, cx| player.play(cx));
        }
        self.live.push((key, Live::Video(player)));
        cx.notify();
    }

    pub fn start_now(&mut self, key: Key) {
        self.starting.insert(key);
    }

    /// Drops what the last frame did not draw.
    pub fn sweep(&mut self) {
        let seen = self.seen.borrow();
        self.live.retain(|(key, _)| seen.contains(key));
    }

    pub fn is_idle(&self) -> bool {
        self.live.is_empty()
    }

    /// The list is no longer drawn.
    pub fn release(&mut self) {
        self.live.clear();
        self.starting.clear();
    }

    /// Another conversation.
    pub fn reset(&mut self) {
        self.release();
        self.asked.clear();
    }
}

/// A line of text in the middle of a box.
pub(crate) fn notice(text: &'static str, cx: &App) -> impl IntoElement + use<> {
    let c = theme(cx).colors;
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(6.))
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(c.faint)
        .child(text)
}

/// What a click on a box does.
#[derive(Clone, Copy, PartialEq)]
enum Click {
    /// Show the picture large.
    Open,
    /// Load it although automatic loading is off.
    Load,
    /// Try a failed download again.
    Retry,
    /// Open the player and start it.
    Play,
    /// The player inside takes the clicks.
    Inside,
}

/// The inside of a box, and what clicking the box does.
struct Tile {
    content: AnyElement,
    click: Click,
    /// The box should get its player or animation once it is on screen.
    start: bool,
}

/// Text on the box's own background: a name, or an offer to load.
fn plate(theme: &Theme, media: &MediaBox, text: SharedString, offer: bool) -> AnyElement {
    let c = theme.colors;
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(6.))
        .bg(c.base)
        .border_1()
        .border_color(c.line)
        .rounded(px(if media.kind == MediaKind::Sticker {
            8.
        } else {
            4.
        }))
        .text_size(px(if offer { 12. } else { 11. }))
        .line_height(px(15.))
        .text_color(if offer { c.accent } else { c.faint })
        .child(div().min_w_0().truncate().child(text))
        .into_any_element()
}

fn filled(image: Arc<gpui::RenderImage>) -> AnyElement {
    img(ImageSource::Render(image))
        .size_full()
        .rounded(px(4.))
        .object_fit(gpui::ObjectFit::Contain)
        .into_any_element()
}

fn tile(theme: &Theme, row: &RowMedia, media: &MediaBox, cx: &mut App) -> Tile {
    let plain = |content, click| Tile {
        content,
        click,
        start: false,
    };
    let name = media.name.clone();
    let location = media.location();
    let asked = row.asked.contains(&media.key);
    let view = row.views.get(&media.key).cloned();
    if media.is_video() {
        let gif = media.kind == MediaKind::GifVideo;
        if let Some(view) = view {
            return plain(view.into_any_element(), Click::Inside);
        }
        let services = MediaServices::of(cx);
        let possible = services.engine.is_some()
            && match &location {
                Location::Local(_) => true,
                Location::Remote(_) => services.loader.is_some(),
                Location::Missing => false,
            };
        if !possible {
            let text = format!("▶   {name}").into();
            return plain(plate(theme, media, text, false), Click::Open);
        }
        let start = row.starting.contains(&media.key) || (gif && media.auto);
        let label = if start {
            "Loading video…"
        } else if gif {
            "▶   Play GIF"
        } else {
            "▶   Play video"
        };
        return Tile {
            content: plate(theme, media, label.into(), true),
            click: Click::Play,
            start,
        };
    }
    if location == Location::Missing {
        return plain(plate(theme, media, name, false), Click::Open);
    }
    let allowed = media.source.is_some() || media.auto || asked;
    let loader = MediaServices::of(cx).loader;
    if media.source.is_none() && loader.is_none() {
        return plain(plate(theme, media, name, false), Click::Open);
    }
    let load = || plain(plate(theme, media, "Load image".into(), true), Click::Load);
    if media.is_animated() {
        if let Some(view) = view {
            let failed = view
                .clone()
                .downcast::<GifView>()
                .is_ok_and(|gif| gif.read(cx).has_failed());
            let click = if failed { Click::Retry } else { Click::Open };
            return plain(view.into_any_element(), click);
        }
        if !allowed {
            return load();
        }
        return Tile {
            content: plate(theme, media, "Loading image…".into(), false),
            click: Click::Open,
            start: true,
        };
    }
    if let Some(source) = &media.source {
        return match media::get(source, cx) {
            Some(image) => plain(filled(image), Click::Open),
            None => plain(plate(theme, media, name, false), Click::Open),
        };
    }
    let Location::Remote(address) = location else {
        return plain(plate(theme, media, name, false), Click::Open);
    };
    let source = Source::Remote(address.clone());
    let loading = || {
        plain(
            plate(theme, media, "Loading image…".into(), false),
            Click::Open,
        )
    };
    match media::peek(&source, cx) {
        Remote::Ready(image) => plain(filled(image), Click::Open),
        Remote::Loading => loading(),
        Remote::Failed => plain(plate(theme, media, FAILED.into(), true), Click::Retry),
        Remote::Unasked => match loader.filter(|_| allowed) {
            Some(loader) => {
                let picture = loader.picture(&address, cx);
                let task = cx.spawn(async move |_| picture.await.map(|loaded| loaded.image));
                media::fetch(source, task, cx);
                loading()
            }
            None => load(),
        },
    }
}

/// One media box of a row, at its fixed size.
pub(crate) fn element(
    theme: &Theme,
    owner: &WeakEntity<ChatList>,
    row: &RowMedia,
    media: &MediaBox,
    revealed: bool,
    id: (&'static str, usize),
    cx: &mut App,
) -> AnyElement {
    let c = theme.colors;
    let tile = tile(theme, row, media, cx);
    let key = Key {
        message: row.message.clone(),
        media: media.key.clone(),
    };
    let badge = media.kind != MediaKind::Sticker && media.is_animated();
    let label = match tile.click {
        Click::Load => format!("Load {} {}", noun(media.kind), media.name),
        Click::Play => format!("Play {} {}", noun(media.kind), media.name),
        _ => format!("{} {}", noun(media.kind), media.name),
    };
    let marker = {
        let (owner, seen, key) = (owner.clone(), row.seen.clone(), key.clone());
        let start = tile.start.then(|| media.clone());
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| {
                if !window.content_mask().bounds.intersects(&bounds) {
                    return;
                }
                seen.borrow_mut().insert(key.clone());
                if let Some(media) = start {
                    let (owner, key) = (owner.clone(), key.clone());
                    window.defer(cx, move |window, cx| {
                        let _ = owner.update(cx, |list, cx| {
                            list.start_media(key, &media, revealed, window, cx)
                        });
                    });
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    };
    let click = tile.click;
    let holder = div()
        .id(id)
        .role(if click == Click::Inside {
            Role::Group
        } else {
            Role::Image
        })
        .aria_label(SharedString::from(label))
        .relative()
        .self_start()
        .mt(px(5.))
        .mb(px(1.))
        .w(px(media.width))
        .max_w_full()
        .h(px(media.height))
        .child(tile.content)
        .child(marker)
        .when(badge, |this| {
            this.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left(px(8.))
                    .px(px(5.))
                    .rounded(px(4.))
                    .bg(gpui::black().opacity(0.7))
                    .text_color(gpui::white())
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .font_weight(FontWeight::BOLD)
                    .child("GIF"),
            )
        });
    if click == Click::Inside {
        return holder.into_any_element();
    }
    let owner = owner.clone();
    let clicked = media.clone();
    holder
        .focusable()
        .tab_index(0)
        .cursor(CursorStyle::PointingHand)
        .focus_visible(move |style| style.border_1().border_color(c.accent))
        .on_click(move |_, window, cx| {
            let (key, media) = (key.clone(), clicked.clone());
            let _ = owner.update(cx, |list, cx| match click {
                Click::Open => cx.emit(ChatEvent::OpenMedia {
                    id: key.message,
                    key: key.media,
                }),
                Click::Load => list.load_media(key, cx),
                Click::Retry => list.retry_media(key, &media, cx),
                Click::Play => list.play_media(key, &media, revealed, window, cx),
                Click::Inside => {}
            });
        })
        .into_any_element()
}

/// The box as a viewer item: a picture already here is handed over, anything else is
/// read or fetched by the viewer.
fn item(key: &Key, media: &MediaBox, here: Option<Loaded>) -> MediaItem {
    let mut item = MediaItem::new(key.item(), media.name.clone(), media.kind, media.location());
    item.ready = here;
    item
}

fn loaded(media: &MediaBox, cx: &mut App) -> Option<Loaded> {
    let image = match media.location() {
        Location::Remote(address) if !media.is_animated() => {
            match media::peek(&Source::Remote(address), cx) {
                Remote::Ready(image) => Some(image),
                _ => None,
            }
        }
        location @ Location::Remote(_) => animation::cached(&Origin(location), cx),
        _ => None,
    };
    image.map(|image| Loaded {
        image,
        original: None,
    })
}

/// What the viewer opens with.
pub(crate) struct Gallery {
    pub items: Vec<MediaItem>,
    pub index: usize,
    /// Set when the clicked picture was under a cover the reader opened.
    pub revealed: HashSet<SharedString>,
}

/// The clicked picture and, for an attachment, the other attachment pictures of the room
/// that are already here. Covered and spoiler pictures are never among the others.
pub(crate) fn gallery<'a>(
    rows: impl Iterator<Item = (&'a SharedString, &'a [Part])>,
    clicked: &Key,
    opened: &dyn Fn(&SharedString, &SharedString) -> bool,
    cx: &mut App,
) -> Option<Gallery> {
    let mut all: Vec<(Key, MediaBox, bool)> = Vec::new();
    for (message, parts) in rows {
        parts::boxes(
            parts,
            &|cover| opened(message, cover),
            &mut |media, covered| {
                let key = Key {
                    message: message.clone(),
                    media: media.key.clone(),
                };
                if !media.is_video() {
                    all.push((key, media.clone(), covered));
                }
            },
        );
    }
    let (_, media, covered) = all.iter().find(|(key, ..)| key == clicked)?;
    let browse = media.browse && !covered;
    let under_cover = *covered;
    let mut items = Vec::new();
    let mut index = 0;
    for (key, media, covered) in &all {
        if key == clicked {
            index = items.len();
            items.push(item(key, media, None));
        } else if browse && media.browse && !covered {
            let here = loaded(media, cx);
            if here.is_some() || matches!(media.location(), Location::Local(_)) {
                items.push(item(key, media, here));
            }
        }
    }
    let mut revealed = HashSet::new();
    if under_cover {
        revealed.insert(clicked.item());
    }
    Some(Gallery {
        items,
        index,
        revealed,
    })
}
