//! One room's message list, fed from the store. It converts only the rows an event names,
//! keeps the reader's place, and offers the message actions that work without a
//! connection.

pub(crate) mod animation;
mod context;
mod convert;
mod history;
pub(crate) mod inline;
pub mod locale;
mod markdown;
#[cfg(test)]
mod media_tests;
pub mod parts;
pub(crate) mod spoilers;
#[cfg(test)]
mod tests;

pub use inline::MediaServices;

use crate::{
    chat_list::{ChatEvent, ChatList, ChatMessage, ChatStyle, Follow, QuickAction, Scrolling},
    composer::{EmojiPicker, PickerEvent},
    icons::glyph,
    live::BridgeCmd,
    messages::parts::InviteAction,
    rich_text::Link,
    store::{MessageChange, Store, StoreEvent},
    ui::{
        ButtonKind, Dialog, DialogButton, DialogEvent, MenuEntry, MenuEvent, MenuIcon, MenuItem,
        MenuQuickButton, MenuView, context_menu_layer, open_context_menu, open_url_dialog,
    },
    video::MediaItem,
};
use aaacord_content::emoji::{EmojiEntry, custom_token, discord_shortcode};
use aaacord_content::links::{MessageGif, discord_link, message_gifs, web_link};
use aaacord_content::parse::reaction_from_token;
use aaacord_state::{
    Room, Settings,
    settings::{FollowNew, SavedMessage},
};
use aaacord_types::{CustomEmoji, Id, Post, Reaction};
use chrono::{NaiveDate, Utc};
use context::Context as Writing;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Focusable as _,
    IntoElement, ParentElement as _, Pixels, Point, Render, SharedString, Styled as _,
    Subscription, Task, Window, anchored, deferred, div, prelude::FluentBuilder as _, px,
};
use history::MessageHistoryDialog;
use locale::DateLocale;
use spoilers::{Spoilers, conceal};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// What the window around the conversation is asked to do.
#[derive(Clone, Debug)]
pub enum ConversationEvent {
    /// A link that leads outside the loaded messages.
    Link(Link),
    /// Show a person's profile.
    Profile(Id),
    /// Show a message's picture large.
    OpenImage(Id),
    /// Open the lightbox on `items[index]`.
    OpenLightbox {
        items: Vec<MediaItem>,
        index: usize,
        revealed: HashSet<SharedString>,
    },
    /// Add or remove a GIF from favorites.
    FavoriteGif(MessageGif),
    /// Open the media library.
    OpenMediaLibrary,
    /// A short note for the status line.
    Notice(SharedString),
    /// The oldest loaded message is on screen.
    LoadOlder,
    /// The reader came back to the newest message.
    ReachedEnd,
}

fn menu_icon(entry: &EmojiEntry) -> MenuIcon {
    match &entry.custom {
        Some(custom) => MenuIcon::CustomEmoji(custom.clone()),
        None => MenuIcon::Emoji(entry.token.clone().into()),
    }
}

fn menu_label(entry: &EmojiEntry) -> SharedString {
    let name = discord_shortcode(&entry.token).unwrap_or_else(|| entry.shortcode());
    format!(":{name}:").into()
}

pub struct Conversation {
    store: Entity<Store>,
    room: Id,
    list: Entity<ChatList>,
    /// Rows that show a time relative to now.
    relative: HashSet<Id>,
    /// The day the rows were written, so "today" stays right.
    day: NaiveDate,
    /// Device pixels per logical pixel the pictures were sized for.
    scale: f32,
    menu: Option<(Entity<MenuView>, Subscription)>,
    dialog: Option<(Entity<Dialog>, Subscription)>,
    history_dialog: Option<(Entity<MessageHistoryDialog>, Subscription)>,
    picker: Option<(Entity<EmojiPicker>, Point<Pixels>, Subscription)>,
    /// Short feedback state after clicking an invite card button, preventing double sends.
    pending_invites: HashMap<Id, (SharedString, Task<()>)>,
    #[cfg(test)]
    invite_rebuilds: usize,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<ConversationEvent> for Conversation {}

/// The settings that shape the list itself.
fn style(settings: &Settings) -> ChatStyle {
    let pad = if settings.compact { 3. } else { 8. };
    ChatStyle {
        text: px(settings.size as f32),
        avatar: settings.avatars.then(|| px(settings.avatar_size as f32)),
        round_avatars: settings.round_avatars,
        pad: px(pad + settings.extra_spacing as f32 / 2.),
        image_width: px(settings.image_width as f32),
        chat_font: settings.chat_font.clone().into(),
        code_font: settings.code_font.clone().into(),
    }
}

fn scrolling(settings: &Settings) -> Scrolling {
    Scrolling {
        follow: match settings.follow {
            FollowNew::AtBottom => Follow::AtBottom,
            FollowNew::Always => Follow::Always,
            FollowNew::Manual => Follow::Manual,
        },
        invert_wheel: settings.invert_wheel,
        wheel_speed: settings.wheel_speed.clamp(25, 400) as u32,
        reveal_all: settings.reveal_all_spoilers,
    }
}

fn reaction_token(reaction: &Reaction) -> String {
    match &reaction.id {
        Some(id) => custom_token(&CustomEmoji {
            name: reaction.name.clone(),
            id: id.clone(),
            animated: reaction.animated,
        }),
        None => reaction.name.to_string(),
    }
}

/// Adds or removes the reader's own reaction.
fn toggle(post: &mut Post, found: Option<usize>, new: Reaction) {
    match found {
        Some(at) => {
            let reaction = &mut post.reactions[at];
            reaction.animated = new.animated;
            if reaction.mine {
                reaction.mine = false;
                reaction.count = reaction.count.saturating_sub(1);
                if reaction.count == 0 {
                    post.reactions.remove(at);
                }
            } else {
                reaction.mine = true;
                reaction.count += 1;
            }
        }
        None => post.reactions.push(new),
    }
}

/// Whether a GIF address is already saved in `settings.gifs` (`Favorites` / `favorites`).
fn is_gif_saved(settings: &Settings, url: &str) -> bool {
    let Some(map) = settings.gifs.as_ref().and_then(|value| value.as_object()) else {
        return false;
    };
    let Some(favs) = map
        .get("Favorites")
        .or_else(|| map.get("favorites"))
        .and_then(|value| value.as_array())
    else {
        return false;
    };
    favs.iter().any(|entry| {
        entry
            .as_str()
            .or_else(|| {
                entry
                    .get("Url")
                    .or_else(|| entry.get("url"))
                    .and_then(|value| value.as_str())
            })
            .is_some_and(|saved| saved.eq_ignore_ascii_case(url))
    })
}

/// GIFs in `post` that are not covered by a spoiler tag, `SPOILER_` filename, or spoiled
/// embed.
fn visible_gifs(post: &Post) -> Vec<MessageGif> {
    if post.deleted {
        return Vec::new();
    }
    let spoilers = Spoilers::of(&post.text);
    let matches_url =
        |candidate: &str, url: &str| !candidate.is_empty() && candidate.eq_ignore_ascii_case(url);
    let matches_media = |media: &Option<aaacord_types::Media>, url: &str| {
        media
            .as_ref()
            .is_some_and(|m| matches_url(&m.url, url) || matches_url(&m.proxy_url, url))
    };
    message_gifs(post)
        .into_iter()
        .filter(|gif| {
            if spoilers.hides(&gif.url) || spoilers.hides(&gif.preview_url) {
                return false;
            }
            match gif.tags[1] {
                "attachment" => !post.attachments.iter().any(|file| {
                    spoilers.attachment(file)
                        && (matches_url(&file.url, &gif.url)
                            || matches_url(&file.proxy_url, &gif.url))
                }),
                "embed" => !post.embeds.iter().any(|embed| {
                    let hit = matches_url(&embed.url, &gif.url)
                        || matches_media(&embed.image, &gif.url)
                        || matches_media(&embed.video, &gif.url)
                        || matches_media(&embed.thumbnail, &gif.url)
                        || matches_media(&embed.thumbnail, &gif.preview_url)
                        || matches_media(&embed.image, &gif.preview_url);
                    hit && spoilers.embed(post, embed)
                }),
                _ => true,
            }
        })
        .collect()
}

/// Whether a deleted message stays visible in the message log.
fn logged(settings: &Settings, post: &Post, own: bool) -> bool {
    settings.message_log
        && settings.log_deletes
        && (settings.log_own_messages || !own)
        && (settings.log_bots || !post.bot)
}

/// The text "Copy message" gives. While something of the message is covered, the covered
/// words and files are left out.
fn copied(post: &Post, covered: bool) -> String {
    if !covered {
        return aaacord_content::plain::copy_text(post);
    }
    let spoilers = Spoilers::of(&post.text);
    let text = conceal(&post.text);
    std::iter::once(text.as_str())
        .chain(
            post.attachments
                .iter()
                .filter(|file| !spoilers.attachment(file))
                .map(|file| &*file.url),
        )
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

impl Conversation {
    pub fn new(
        store: Entity<Store>,
        room: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = cx.new(ChatList::new);
        let changed = cx.subscribe(&store, Self::store_changed);
        let listed = cx.subscribe_in(&list, window, Self::list_event);
        // Nothing ticks: relative times and day labels are brought up to date when the
        // window is looked at again.
        let activated = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_stale(cx);
            }
        });
        let mut this = Self {
            store,
            room,
            list,
            relative: HashSet::new(),
            day: NaiveDate::default(),
            scale: window.scale_factor(),
            menu: None,
            dialog: None,
            history_dialog: None,
            picker: None,
            pending_invites: HashMap::new(),
            #[cfg(test)]
            invite_rebuilds: 0,
            _subscriptions: [changed, listed, activated],
        };
        this.apply_settings(cx);
        this.rebuild(cx);
        this
    }

    /// The list itself, for focus and measurement.
    pub fn list(&self) -> &Entity<ChatList> {
        &self.list
    }

    pub fn room(&self) -> &Id {
        &self.room
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings();
        let (style, scrolling) = (style(settings), scrolling(settings));
        self.list.update(cx, |list, cx| {
            list.set_style(Some(style), cx);
            list.set_scrolling(scrolling, cx);
        });
    }

    /// The list's last laid-out viewport bounds (for layout regression tests and `--bench`).
    pub fn viewport_bounds(&self, cx: &App) -> gpui::Bounds<gpui::Pixels> {
        self.list.read(cx).list_state().viewport_bounds()
    }

    /// Runs `write` with the room and everything its rows need.
    fn writing<R>(
        &self,
        cx: &mut Context<Self>,
        write: impl FnOnce(&Writing, &Room, &mut App) -> R,
    ) -> Option<R> {
        let (scale, room) = (self.scale, self.room.clone());
        let pending: HashMap<Id, SharedString> = self
            .pending_invites
            .iter()
            .map(|(id, (label, _))| (id.clone(), label.clone()))
            .collect();
        // Updating, not reading: the writer needs the app while it borrows the store.
        self.store.update(cx, |store, cx| {
            let room = store.room(&room)?;
            let context = Writing {
                workspace: store.workspace(),
                settings: store.settings(),
                room,
                live: store.live(),
                pending_invites: &pending,
                now: Utc::now(),
                locale: DateLocale::system(),
                scale,
                utc: cfg!(test),
            };
            Some(write(&context, room, cx))
        })
    }

    /// Converts the messages in `range` of the room.
    fn rows(
        &mut self,
        range: impl std::slice::SliceIndex<[Arc<Post>], Output = [Arc<Post>]>,
        cx: &mut Context<Self>,
    ) -> Vec<ChatMessage> {
        let converted = self.writing(cx, |context, room, cx| {
            let posts = room.messages.get(range).unwrap_or_default();
            posts
                .iter()
                .map(|post| (post.id.clone(), convert::row(context, post, cx)))
                .collect::<Vec<_>>()
        });
        converted
            .unwrap_or_default()
            .into_iter()
            .map(|(id, converted)| {
                if converted.relative {
                    self.relative.insert(id);
                } else {
                    self.relative.remove(&id);
                }
                converted.message
            })
            .collect()
    }

    fn one(&mut self, id: &str, cx: &mut Context<Self>) -> Option<(usize, ChatMessage)> {
        let index = self.store.read(cx).room(&self.room)?.position(id)?;
        let row = self.rows(index..index + 1, cx).pop()?;
        Some((index, row))
    }

    /// Formats every message again. The view stays put while the same messages remain.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.relative.clear();
        self.day = Utc::now().date_naive();
        let rows = self.rows(.., cx);
        let detached = {
            let store = self.store.read(cx);
            !store.workspace().is_demo()
                && store
                    .room(&self.room)
                    .is_some_and(|room| room.loaded && !room.at_latest)
        };
        self.list.update(cx, |list, cx| {
            list.refresh(rows, cx);
            list.set_detached(detached, cx);
        });
    }

    fn update_row(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some((index, row)) = self.one(id, cx) else {
            return;
        };
        self.list.update(cx, |list, cx| {
            if list.index_of(id).is_some() {
                list.update(id, |old| *old = row, cx);
            } else {
                list.insert(index, row, cx);
            }
        });
    }

    fn update_rows(&mut self, ids: Vec<Id>, cx: &mut Context<Self>) {
        for id in ids {
            self.update_row(&id, cx);
        }
    }

    /// Removes rows whose messages the room no longer holds.
    fn drop_stale(&mut self, cx: &mut Context<Self>) {
        let Some(room) = self.store.read(cx).room(&self.room) else {
            return;
        };
        let list = self.list.read(cx);
        if list.len() <= room.messages.len() {
            return;
        }
        let gone: Vec<SharedString> = list
            .ids()
            .filter(|id| room.position(id).is_none())
            .cloned()
            .collect();
        self.list.update(cx, |list, cx| {
            for id in gone {
                list.remove(&id, cx);
            }
        });
    }

    fn prepended(&mut self, cx: &mut Context<Self>) {
        let first = self.list.read(cx).message(0).map(|row| row.id.clone());
        let older = first.and_then(|first| self.store.read(cx).room(&self.room)?.position(&first));
        match older {
            Some(count) => {
                let rows = self.rows(..count, cx);
                self.list.update(cx, |list, cx| list.prepend(rows, cx));
                self.drop_stale(cx);
            }
            None => self.rebuild(cx),
        }
    }

    /// Rows that mention someone, whose names may have changed.
    fn mentioning(&self, cx: &App) -> Vec<Id> {
        let Some(room) = self.store.read(cx).room(&self.room) else {
            return Vec::new();
        };
        room.messages
            .iter()
            .filter(|post| {
                !post.mentions.is_empty()
                    || !post.role_mentions.is_empty()
                    || post.text.contains("<@")
            })
            .map(|post| post.id.clone())
            .collect()
    }

    /// Rows that carry an activity invite, whose button state tracks presence and own activities.
    fn invite_rows(&self, cx: &App) -> Vec<Id> {
        let Some(room) = self.store.read(cx).room(&self.room) else {
            return Vec::new();
        };
        room.messages
            .iter()
            .filter(|post| post.invite.is_some() && !post.deleted)
            .map(|post| post.id.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn invite_rebuilds(&self) -> usize {
        self.invite_rebuilds
    }

    fn refresh_stale(&mut self, cx: &mut Context<Self>) {
        if self.day != Utc::now().date_naive() {
            self.rebuild(cx);
        } else {
            let ids = self.relative.iter().cloned().collect();
            self.update_rows(ids, cx);
        }
    }

    fn store_changed(&mut self, _: Entity<Store>, event: &StoreEvent, cx: &mut Context<Self>) {
        match event {
            StoreEvent::Messages { room, change } if *room == self.room => match change {
                MessageChange::Reset => self.rebuild(cx),
                MessageChange::Added(id) => {
                    self.update_row(id, cx);
                    // A full room dropped its oldest message to take this one.
                    self.drop_stale(cx);
                }
                MessageChange::Prepended => self.prepended(cx),
                MessageChange::Updated(id) => self.update_row(id, cx),
                MessageChange::Removed(id) => {
                    self.relative.remove(id);
                    self.list.update(cx, |list, cx| list.remove(id, cx));
                }
            },
            StoreEvent::Reveal { room, message } if *room == self.room => {
                self.list.update(cx, |list, cx| list.jump_to(message, cx));
            }
            StoreEvent::Settings => {
                self.apply_settings(cx);
                self.rebuild(cx);
            }
            StoreEvent::Members(group) => {
                let ours = self
                    .store
                    .read(cx)
                    .room(&self.room)
                    .is_some_and(|room| room.group_id == *group);
                if ours {
                    let ids = self.mentioning(cx);
                    self.update_rows(ids, cx);
                }
            }
            StoreEvent::Social => {
                let ids = self.invite_rows(cx);
                if !ids.is_empty() {
                    #[cfg(test)]
                    {
                        self.invite_rebuilds += 1;
                    }
                    self.update_rows(ids, cx);
                }
            }
            _ => {}
        }
    }

    fn post(&self, id: &str, cx: &App) -> Option<Arc<Post>> {
        self.store.read(cx).room(&self.room)?.message(id).cloned()
    }

    fn list_event(
        &mut self,
        _: &Entity<ChatList>,
        event: &ChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ChatEvent::Link(Link::Message(id)) => {
                if !self.list.update(cx, |list, cx| list.jump_to(id, cx)) {
                    let (room, id) = (self.room.clone(), Id::from(id.as_ref()));
                    self.store
                        .update(cx, |store, cx| store.reveal(&room, &id, cx));
                }
            }
            ChatEvent::Link(Link::Url(address)) => self.follow(address, window, cx),
            ChatEvent::Link(Link::User(id)) => {
                cx.emit(ConversationEvent::Profile(id.as_ref().into()));
            }
            ChatEvent::LoadLatest => {
                let room = self.room.clone();
                self.store
                    .update(cx, |store, cx| store.live_load_history(&room, false, cx));
            }
            ChatEvent::Link(link) => cx.emit(ConversationEvent::Link(link.clone())),
            ChatEvent::ReachedEnd => cx.emit(ConversationEvent::ReachedEnd),
            ChatEvent::ReachedTop => {
                let is_live = !self.store.read(cx).workspace().is_demo();
                if is_live {
                    let room = self.room.clone();
                    self.store.update(cx, |store, cx| {
                        store.live_load_history(&room, true, cx);
                    });
                }
                cx.emit(ConversationEvent::LoadOlder);
            }
            ChatEvent::ToggleReaction { id, index } => {
                let reaction = self
                    .post(id, cx)
                    .and_then(|post| post.reactions.get(*index).cloned());
                if let Some(reaction) = reaction {
                    self.react(id, reaction, false, cx);
                }
            }
            ChatEvent::OpenImage { id } => {
                cx.emit(ConversationEvent::OpenImage(id.to_string().into()))
            }
            ChatEvent::OpenMedia { id, key } => {
                if let Some(gallery) = self.list.update(cx, |list, cx| list.gallery(id, key, cx)) {
                    cx.emit(ConversationEvent::OpenLightbox {
                        items: gallery.items,
                        index: gallery.index,
                        revealed: gallery.revealed,
                    });
                }
            }
            ChatEvent::Profile { id } => {
                if let Some(post) = self.post(id, cx) {
                    cx.emit(ConversationEvent::Profile(post.user_id.clone()));
                }
            }
            ChatEvent::ContextMenu { id, position } => self.open_menu(id, *position, window, cx),
            ChatEvent::Action { id, action } => match action {
                QuickAction::React(emoji) => self.react(id, reaction_from_token(emoji), true, cx),
                QuickAction::Reply => self.reply(id, cx),
                QuickAction::Edit => self.edit(id, cx),
                QuickAction::More(position) => self.open_menu(id, *position, window, cx),
            },
            ChatEvent::InviteAction { id, action } => {
                self.handle_invite_action(id.clone(), action.clone(), cx);
            }
        }
    }

    fn handle_invite_action(
        &mut self,
        id: SharedString,
        action: InviteAction,
        cx: &mut Context<Self>,
    ) {
        let message_id: Id = id.as_ref().into();
        let (is_demo, is_offline) = {
            let store = self.store.read(cx);
            (store.workspace().is_demo(), store.is_offline())
        };
        if is_demo || is_offline {
            cx.emit(ConversationEvent::Notice(
                "Activity invites are unavailable in the demo.".into(),
            ));
            return;
        }
        if self.pending_invites.contains_key(&message_id) {
            return;
        }
        let room_id = self.room.clone();
        let label: Option<&'static str> = match action {
            InviteAction::Join { user_id, app_id } => {
                let _ = self.store.update(cx, |store, cx| {
                    store.live_send_cmd(
                        BridgeCmd::JoinActivity {
                            user_id,
                            app_id,
                            room_id,
                            message_id: message_id.clone(),
                        },
                        cx,
                    )
                });
                Some("Joining…")
            }
            InviteAction::ListenAlong { user_id } => {
                let _ = self.store.update(cx, |store, cx| {
                    store.live_send_cmd(BridgeCmd::ListenAlong { user_id }, cx)
                });
                Some("Joining…")
            }
            InviteAction::StopListening => {
                let _ = self.store.update(cx, |store, cx| {
                    store.live_send_cmd(BridgeCmd::StopListening, cx)
                });
                Some("Stopping…")
            }
            InviteAction::Invite { app_id } => {
                let sent = self.store.update(cx, |store, cx| {
                    store.live_invite_to_activity(room_id, Some(app_id), cx)
                });
                sent.then_some("Sent")
            }
        };
        if let Some(label) = label {
            let clear_id = message_id.clone();
            let timer = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.pending_invites.remove(&clear_id).is_some() {
                        this.update_row(&clear_id, cx);
                    }
                });
            });
            self.pending_invites
                .insert(message_id.clone(), (label.into(), timer));
            self.update_row(&message_id, cx);
        }
    }

    fn react(&mut self, id: &str, wanted: Reaction, count_usage: bool, cx: &mut Context<Self>) {
        let Some(post) = self.post(id, cx).filter(|post| !post.deleted) else {
            return;
        };
        // Discord may name one emoji with or without its variation selector.
        let bare = |name: &str| name.replace('\u{fe0f}', "");
        let found = post.reactions.iter().position(|r| {
            r.id == wanted.id && (r.id.is_some() || bare(&r.name) == bare(&wanted.name))
        });
        let existing = found.map(|index| &post.reactions[index]);
        let add = existing.is_none_or(|r| !r.mine);
        // What is there keeps its name, which is the one to remove it by.
        let mut reaction = existing.cloned().unwrap_or_else(|| Reaction {
            count: 1,
            mine: true,
            ..wanted.clone()
        });
        let room = self.room.clone();
        let message = post.id.clone();
        self.store.update(cx, |store, cx| {
            if let Some(id) = &reaction.id {
                let group = store.room(&room).map(|room| &room.group_id);
                reaction.animated |=
                    wanted.animated || store.guild_emoji(group, id).is_some_and(|e| e.animated);
            }
            if add {
                // A Unicode emoji counts as it was chosen, not as the message spells it.
                let used = if reaction.id.is_some() {
                    &reaction
                } else {
                    &wanted
                };
                store.record_reaction_use(&reaction_token(used), count_usage, cx);
            }
            if !store.workspace().is_demo() {
                store.live_set_reaction(&room, &message, reaction, add, cx);
                return;
            }
            let event = StoreEvent::Messages {
                room: room.clone(),
                change: MessageChange::Updated(message),
            };
            store.edit([event], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    let mut post = Post::clone(&post);
                    toggle(&mut post, found, reaction);
                    room.update(post);
                }
            });
        });
    }

    fn reply(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(post) = self.post(id, cx) else {
            return;
        };
        let room = self.room.clone();
        self.store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(room.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    if room.edit.is_some() {
                        room.finish_edit();
                    }
                    room.reply = Some(post);
                }
            })
        });
    }

    fn edit(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(post) = self.post(id, cx) else {
            return;
        };
        let room = self.room.clone();
        self.store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(room.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    room.reply = None;
                    room.begin_edit(post);
                }
            })
        });
    }

    fn bookmarked(&self, id: &str, cx: &App) -> bool {
        let store = self.store.read(cx);
        store
            .layout()
            .bookmarks
            .iter()
            .any(|saved| saved.channel == self.room && &*saved.message == id)
    }

    fn menu_entries(&self, post: &Post, cx: &App) -> Vec<MenuEntry> {
        let store = self.store.read(cx);
        let Some(room) = store.room(&self.room) else {
            return Vec::new();
        };
        let settings = store.settings();
        let demo = store.workspace().is_demo();
        let own = post.user_id == *store.workspace().id();
        let access = room.channel.access;
        let live = !post.deleted;
        let item = |id: &'static str, label: &'static str| MenuItem::new(id, label);

        let can_react = live && access.react;
        let mut entries = Vec::new();
        let mut submenu: Vec<MenuEntry> = Vec::new();
        if can_react {
            let ranked = store.quick_react_emojis(Some(&room.group_id), 16);
            let buttons = ranked
                .iter()
                .take(4)
                .map(|entry| {
                    MenuQuickButton::new(
                        format!("react:{}", entry.token),
                        menu_label(entry),
                        menu_icon(entry),
                    )
                })
                .collect();
            entries.push(MenuEntry::QuickBar(buttons));
            for entry in ranked.iter().skip(4) {
                submenu.push(
                    MenuItem::new(format!("react:{}", entry.token), menu_label(entry))
                        .icon(menu_icon(entry))
                        .into(),
                );
            }
            if !submenu.is_empty() {
                submenu.push(MenuEntry::Separator);
            }
        }
        submenu.push(item("emoji", "View More").glyph(glyph::EMOJI).into());
        entries.extend([
            item("emoji", "Add Reaction")
                .glyph(glyph::EMOJI)
                .enabled(can_react)
                .activate_on_click(true)
                .submenu(submenu)
                .into(),
            item("reply", "Reply")
                .glyph(glyph::REPLY)
                .enabled(live && access.send)
                .into(),
            MenuEntry::Separator,
            item("profile", "View profile").into(),
        ]);
        if !post.history.is_empty() {
            entries.push(item("history", "View message history").into());
        }
        entries.push(item("unread", "Mark unread").into());
        entries.push(if self.bookmarked(&post.id, cx) {
            item("bookmark", "Remove bookmark").into()
        } else {
            item("bookmark", "Bookmark message").into()
        });
        entries.push(
            item(
                "pin",
                if post.pinned {
                    "Unpin message"
                } else {
                    "Pin message"
                },
            )
            .enabled(live)
            .into(),
        );
        entries.push(MenuEntry::Separator);
        entries.push(item("copy", "Copy message").glyph(glyph::COPY).into());
        let gifs = visible_gifs(post);
        if gifs.len() == 1 {
            let saved = is_gif_saved(settings, &gifs[0].url);
            entries.push(
                item(
                    "gif:0",
                    if saved {
                        "Remove favorite GIF"
                    } else {
                        "Favorite GIF"
                    },
                )
                .glyph(if saved {
                    glyph::FAVORITE_FILLED
                } else {
                    glyph::FAVORITE
                })
                .into(),
            );
        } else if gifs.len() > 1 {
            let sub: Vec<MenuEntry> = gifs
                .iter()
                .enumerate()
                .map(|(index, gif)| {
                    let saved = is_gif_saved(settings, &gif.url);
                    let label = if saved {
                        format!("{} (saved)", gif.title)
                    } else {
                        gif.title.clone()
                    };
                    MenuItem::new(format!("gif:{index}"), label)
                        .glyph(if saved {
                            glyph::FAVORITE_FILLED
                        } else {
                            glyph::FAVORITE
                        })
                        .into()
                })
                .collect();
            entries.push(
                item("gif", "Favorite GIF")
                    .glyph(glyph::FAVORITE)
                    .submenu(sub)
                    .into(),
            );
        }
        if !gifs.is_empty() {
            entries.push(
                item("library", "Open media library")
                    .glyph(glyph::OPEN)
                    .into(),
            );
        }
        if settings.view_raw {
            entries.push(item("raw", "View raw").into());
        }
        entries.push(item("select", "Select text").into());
        if !demo {
            entries.push(item("link", "Copy message link").into());
        }
        entries.push(item("id", "Copy message ID").into());
        if own && live {
            entries.push(MenuEntry::Separator);
            entries.push(
                item("edit", "Edit message")
                    .glyph(glyph::EDIT)
                    .enabled(access.send)
                    .into(),
            );
            entries.push(item("delete", "Delete message…").into());
        }
        entries
    }

    #[cfg(any(test, feature = "shots"))]
    pub fn open_menu_for(
        &mut self,
        id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu(id, position, window, cx);
    }

    fn open_menu(
        &mut self,
        id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(post) = self.post(id, cx) else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.live_sync_frecency(2, cx));
        let entries = self.menu_entries(&post, cx);
        let menu = open_context_menu(entries, position, window, cx);
        let id = post.id.clone();
        let chosen = cx.subscribe_in(&menu, window, move |this, _, event, window, cx| {
            this.menu = None;
            if let MenuEvent::Activate(action) = event {
                this.act(&id, action, position, window, cx);
            }
            cx.notify();
        });
        self.picker = None;
        self.menu = Some((menu, chosen));
        cx.notify();
    }

    fn copy(&self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn act(
        &mut self,
        id: &Id,
        action: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(post) = self.post(id, cx) else {
            return;
        };
        if let Some(emoji) = action.strip_prefix("react:") {
            self.react(id, reaction_from_token(emoji), true, cx);
            return;
        }
        if let Some(index) = action
            .strip_prefix("gif:")
            .and_then(|value| value.parse::<usize>().ok())
        {
            if let Some(gif) = visible_gifs(&post).into_iter().nth(index) {
                cx.emit(ConversationEvent::FavoriteGif(gif));
            }
            return;
        }
        let room = self.room.clone();
        let covered = self.list.read(cx).is_covered(id, cx);
        match action {
            "emoji" => self.open_picker(id, position, window, cx),
            "reply" => self.reply(id, cx),
            "edit" => self.edit(id, cx),
            "profile" => cx.emit(ConversationEvent::Profile(post.user_id.clone())),
            "history" => {
                if let Some(entries) =
                    self.writing(cx, |context, _, cx| history::versions(context, &post, cx))
                {
                    self.show_history(entries, window, cx);
                }
            }
            "unread" => {
                let remember = self.store.read(cx).settings().remember_read;
                let events = [StoreEvent::Sidebar, StoreEvent::Tabs];
                self.store.update(cx, |store, cx| {
                    store.edit(events, cx, |space, layout| {
                        space.mark_unread(&room, id, layout, remember);
                    })
                });
            }
            "bookmark" => {
                let saved = self.bookmarked(id, cx);
                self.store.update(cx, |store, cx| {
                    store.edit([StoreEvent::Sidebar], cx, |_, layout| {
                        if saved {
                            layout
                                .bookmarks
                                .retain(|b| b.channel != room || b.message != *id);
                        } else {
                            layout.bookmarks.push(SavedMessage {
                                channel: room.clone(),
                                message: id.clone(),
                                ..Default::default()
                            });
                        }
                    })
                });
            }
            "pin" => {
                if !self.store.read(cx).workspace().is_demo() {
                    let message_id = id.clone();
                    let next_pin = !post.pinned;
                    self.store.update(cx, |store, cx| {
                        store.live_set_pin(&room, &message_id, next_pin, cx);
                    });
                    return;
                }
                let event = StoreEvent::Messages {
                    room: room.clone(),
                    change: MessageChange::Updated(id.clone()),
                };
                self.store.update(cx, |store, cx| {
                    store.edit([event], cx, |space, _| {
                        if let Some(room) = space.room_mut(&room) {
                            let mut post = Post::clone(&post);
                            post.pinned = !post.pinned;
                            room.update(post);
                        }
                    })
                });
            }
            "copy" => self.copy(copied(&post, covered), cx),
            "library" => cx.emit(ConversationEvent::OpenMediaLibrary),
            "raw" => {
                let text = if covered {
                    conceal(&post.text)
                } else {
                    post.text.to_string()
                };
                self.show("Raw message", text, window, cx);
            }
            "select" => self
                .list
                .update(cx, |list, cx| list.select_message(id, window, cx)),
            "link" => {
                let guild = self
                    .store
                    .read(cx)
                    .room(&room)
                    .and_then(|room| room.channel.guild_id.clone());
                let guild = guild.as_deref().unwrap_or("@me");
                self.copy(
                    format!("https://discord.com/channels/{guild}/{room}/{id}"),
                    cx,
                );
            }
            "id" => self.copy(id.to_string(), cx),
            "delete" => self.confirm_delete(id.clone(), window, cx),
            _ => {}
        }
    }

    fn show(
        &mut self,
        title: &'static str,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buttons = vec![DialogButton::new("close", "Close", ButtonKind::Normal)];
        let dialog = cx.new(|cx| Dialog::new(title, message, buttons, 0, window, cx));
        let closed = cx.subscribe(&dialog, |this, _, _: &DialogEvent, cx| {
            this.dialog = None;
            cx.notify();
        });
        self.dialog = Some((dialog, closed));
        cx.notify();
    }

    fn show_history(
        &mut self,
        entries: Vec<history::HistoryEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = cx.new(|cx| MessageHistoryDialog::new(entries, window, cx));
        let closed = cx.subscribe(&dialog, |this, _, _: &DialogEvent, cx| {
            this.history_dialog = None;
            cx.notify();
        });
        self.history_dialog = Some((dialog, closed));
        cx.notify();
    }

    /// Opens a link: a room or message this account has here, anything else in the browser
    /// after asking.
    fn follow(&mut self, address: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = web_link(address) else {
            return;
        };
        if let Some(target) = discord_link(&url) {
            let known = self
                .store
                .read(cx)
                .room(&target.channel_id)
                .is_some_and(|room| {
                    let guild = room.channel.guild_id.as_deref();
                    target.matches_room(room.channel.kind.is_dm(), guild)
                });
            if known {
                match target.message_id {
                    Some(message) => self.store.update(cx, |store, cx| {
                        store.reveal(&target.channel_id, &message, cx);
                    }),
                    None => cx.emit(ConversationEvent::Link(Link::Channel(
                        target.channel_id.to_string().into(),
                    ))),
                }
                return;
            }
        }
        let Some((dialog, target)) = open_url_dialog(url.as_str(), window, cx) else {
            return;
        };
        let answered = cx.subscribe(&dialog, move |this, _, event: &DialogEvent, cx| {
            this.dialog = None;
            if event.0.as_deref() == Some("open") {
                cx.open_url(&target);
            }
            cx.notify();
        });
        self.dialog = Some((dialog, answered));
        cx.notify();
    }

    fn confirm_delete(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = vec![
            DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
            DialogButton::new("delete", "Delete", ButtonKind::Danger),
        ];
        let dialog = cx.new(|cx| {
            Dialog::new(
                "Delete message",
                "Delete this message?",
                buttons,
                0,
                window,
                cx,
            )
        });
        let answered = cx.subscribe(&dialog, move |this, _, event: &DialogEvent, cx| {
            this.dialog = None;
            if event.0.as_deref() == Some("delete") {
                this.delete(&id, cx);
            }
            cx.notify();
        });
        self.dialog = Some((dialog, answered));
        cx.notify();
    }

    /// Deletes a message, routing live deletes through `LiveBridge`.
    fn delete(&mut self, id: &Id, cx: &mut Context<Self>) {
        if !self.store.read(cx).workspace().is_demo() {
            let room_id = self.room.clone();
            let message_id = id.clone();
            self.store.update(cx, |store, cx| {
                store.live_delete_message(&room_id, &message_id, cx);
            });
            return;
        }
        let store = self.store.read(cx);
        let (Some(post), true) = (self.post(id, cx), store.workspace().is_demo()) else {
            return;
        };
        let own = post.user_id == *store.workspace().id();
        let keep = logged(store.settings(), &post, own);
        let room_id = self.room.clone();
        let quoting: Vec<Id> = store.room(&room_id).map_or_else(Vec::new, |room| {
            room.messages
                .iter()
                .filter(|post| post.reply_to.as_ref() == Some(id))
                .map(|post| post.id.clone())
                .collect()
        });
        let change = if keep {
            MessageChange::Updated(id.clone())
        } else {
            MessageChange::Removed(id.clone())
        };
        let updated = |change| StoreEvent::Messages {
            room: room_id.clone(),
            change,
        };
        let mut events = vec![updated(change), StoreEvent::Composer(room_id.clone())];
        if !keep {
            events.extend(
                quoting
                    .iter()
                    .map(|id| updated(MessageChange::Updated(id.clone()))),
            );
        }
        let (room_id, id) = (self.room.clone(), id.clone());
        self.store.update(cx, |store, cx| {
            let room_label = store
                .room(&room_id)
                .map(|r| r.label().to_string())
                .unwrap_or_default();
            store.record_message_change(&room_label, &post, None, post.bot, cx);
            store.edit(events, cx, |space, layout| {
                let Some(room) = space.room_mut(&room_id) else {
                    return;
                };
                if room.reply.as_ref().is_some_and(|reply| reply.id == id) {
                    room.reply = None;
                }
                if room.edit.as_ref().is_some_and(|edit| edit.id == id) {
                    room.finish_edit();
                }
                if keep {
                    room.mark_deleted(&id);
                    return;
                }
                room.remove(&id);
                layout
                    .bookmarks
                    .retain(|b| b.channel != room_id || b.message != id);
                for quoted in &quoting {
                    if let Some(post) = room.message(quoted) {
                        let mut post = Post::clone(post);
                        post.quote = Some("Original message deleted".into());
                        room.update(post);
                    }
                }
            })
        });
    }

    fn open_picker(
        &mut self,
        id: &Id,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = self
            .store
            .read(cx)
            .room(&self.room)
            .map(|room| room.group_id.clone());
        let store = self.store.clone();
        let picker = cx.new(|cx| EmojiPicker::new(store, group, window, cx).without_tabs());
        let id = id.clone();
        let chosen = cx.subscribe(&picker, move |this, _, event: &PickerEvent, cx| {
            match event {
                PickerEvent::Chosen(token) => {
                    this.picker = None;
                    // The picker already counted this choice in emoji_usage.
                    this.react(&id, reaction_from_token(token), false, cx);
                }
                PickerEvent::Dismissed => this.picker = None,
                PickerEvent::SwitchTab(_) => {}
            }
            cx.notify();
        });
        picker.read(cx).focus_handle(cx).focus(window, cx);
        self.picker = Some((picker, position, chosen));
        cx.notify();
    }
}

impl Render for Conversation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.scale != window.scale_factor() {
            self.scale = window.scale_factor();
            cx.defer_in(window, |this, _, cx| this.rebuild(cx));
        }
        div()
            .size_full()
            .relative()
            .child(self.list.clone())
            .when_some(self.menu.as_ref(), |this, (menu, _)| {
                this.child(context_menu_layer(menu, cx))
            })
            .when_some(self.picker.as_ref(), |this, (picker, position, _)| {
                this.child(
                    deferred(
                        anchored()
                            .position(*position)
                            .snap_to_window_with_margin(px(4.))
                            .child(picker.clone()),
                    )
                    .with_priority(2),
                )
            })
            .when_some(self.dialog.as_ref(), |this, (dialog, _)| {
                this.child(dialog.clone())
            })
            .when_some(self.history_dialog.as_ref(), |this, (dialog, _)| {
                this.child(dialog.clone())
            })
    }
}
