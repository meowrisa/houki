//! Wiring of `signin/`, `social/`, and `tools/` views into [`Shell`].
//!
//! Keeps `shell/mod.rs` compact while giving each overlay view live data from [`Store`],
//! clean event routing back to [`Store`]/[`LiveBridge`], and explicit-click QR safety.

use super::{Cmd, Shell};
use crate::{
    live::{BridgeCmd, JoinOutcome, JoinedServer, models as live_models},
    messages::{MediaServices, parts::MediaKind},
    signin::{
        AccountEvent, AccountMenuPopover, AccountsDialog, AccountsModel, CreateInviteDialog,
        CreateInviteEvent, CreateInviteModel, InviteChannel, InvitePreview, JoinServerDialog,
        JoinServerEvent, JoinServerModel, LeaveServerDialog, LeaveServerEvent, MfaMethod,
        MfaPrompt, QrStage, ServerNicknameDialog, ServerNicknameEvent, SignInEvent, SignInMode,
        SignInModel, SignInView, StatusTone,
    },
    social::{
        FriendsEvent, FriendsModel, FriendsView, NotificationPrefKey, NotificationsEvent,
        NotificationsView, ProfileEvent, ProfileView, SelfProfileEvent, SelfProfileView,
    },
    store::{ServerAnswer, Store, StoreEvent},
    theme::theme,
    tools::{
        CreateThreadDialog, ForumEvent, ForumView, SearchArea, SearchEvent, SearchView,
        SearchViewModel, ThreadBar, ThreadDrawer, ThreadEvent,
    },
    ui::{ButtonKind, Dialog, DialogButton, DialogEvent, open_url_dialog},
    video::{
        LibraryEntry, LibraryEvent, LibraryOptions, LibrarySection, Lightbox, LightboxEvent,
        LightboxOptions, Location, MediaItem, MediaLibrary,
    },
};
use aaacord_content::links::MessageGif;
use aaacord_net::email_auth::MfaMethod as NetMfaMethod;
use aaacord_net::secret::Secret;
use aaacord_session::AlertList;
use aaacord_state::settings::Alerts;
use aaacord_types::{FRIENDS_ID, Id, NOTIFICATIONS_ID, RoomKind};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, anchored, deferred, div,
    point, px,
};

/// What stays free around an overlay in a small window.
const MODAL_MARGIN: gpui::Pixels = px(12.);

#[allow(dead_code)] // Subscriptions are held alive until the overlay closes.
pub(super) enum ModalOverlay {
    Accounts(Entity<AccountsDialog>, Subscription),
    SignIn(Entity<SignInView>, Subscription),
    JoinServer(Entity<JoinServerDialog>, Subscription),
    LeaveServer(Entity<LeaveServerDialog>, Subscription),
    ServerNickname(Entity<ServerNicknameDialog>, Subscription),
    CreateInvite(Entity<CreateInviteDialog>, Subscription),
    Search(Entity<SearchView>, Subscription),
    ThreadDrawer(Entity<ThreadDrawer>, Subscription),
    CreateThread(Entity<CreateThreadDialog>, Subscription),
    FirstSend(Entity<Dialog>, Subscription),
    OpenUrl(Entity<Dialog>, Subscription),
    Lightbox(Entity<Lightbox>, Subscription),
    MediaLibrary(Entity<MediaLibrary>, Subscription),
}

impl ModalOverlay {
    pub(super) fn view(&self) -> gpui::AnyElement {
        match self {
            Self::Accounts(v, _) => v.clone().into_any_element(),
            Self::SignIn(v, _) => v.clone().into_any_element(),
            Self::JoinServer(v, _) => v.clone().into_any_element(),
            Self::LeaveServer(v, _) => v.clone().into_any_element(),
            Self::ServerNickname(v, _) => v.clone().into_any_element(),
            Self::CreateInvite(v, _) => v.clone().into_any_element(),
            Self::Search(v, _) => v.clone().into_any_element(),
            Self::ThreadDrawer(v, _) => v.clone().into_any_element(),
            Self::CreateThread(v, _) => v.clone().into_any_element(),
            Self::FirstSend(v, _) | Self::OpenUrl(v, _) => v.clone().into_any_element(),
            Self::Lightbox(v, _) => v.clone().into_any_element(),
            Self::MediaLibrary(v, _) => v.clone().into_any_element(),
        }
    }

    pub(super) fn is_backdrop(&self) -> bool {
        !matches!(self, Self::FirstSend(..) | Self::OpenUrl(..))
    }

    pub(super) fn can_dismiss_backdrop(&self, cx: &gpui::App) -> bool {
        match self {
            Self::FirstSend(..) | Self::OpenUrl(..) => false,
            Self::SignIn(v, _) => v.read(cx).model().mode != SignInMode::Startup,
            _ => true,
        }
    }

    /// Whether the content has a list, picture or bottom bar that takes the room there is. The
    /// rest are forms: they are as tall as what they say, and scroll in a window too low for it.
    fn fills(&self) -> bool {
        matches!(
            self,
            Self::SignIn(..)
                | Self::Search(..)
                | Self::ThreadDrawer(..)
                | Self::Lightbox(..)
                | Self::MediaLibrary(..)
        )
    }

    /// The size in a window with room for it.
    pub(super) fn size(&self, cx: &gpui::App) -> (f32, f32) {
        match self {
            Self::Accounts(..) => (460., 320.),
            Self::SignIn(v, _) => {
                let model = v.read(cx).model();
                let has_mfa = model.mfa.is_some();
                match model.mode {
                    SignInMode::Startup => (640., if has_mfa { 540. } else { 460. }),
                    SignInMode::AddAccount => (440., if has_mfa { 520. } else { 420. }),
                }
            }
            Self::JoinServer(..) => (430., 460.),
            Self::LeaveServer(..) => (380., 160.),
            Self::ServerNickname(..) => (360., 180.),
            Self::CreateInvite(..) => (410., 290.),
            Self::Search(..) => (620., 480.),
            Self::ThreadDrawer(..) => (380., 500.),
            Self::CreateThread(..) => (420., 360.),
            Self::FirstSend(..) | Self::OpenUrl(..) => (440., 180.),
            Self::Lightbox(..) => (860., 600.),
            Self::MediaLibrary(..) => (760., 520.),
        }
    }
}

pub(super) fn accounts_model(store: &Store) -> AccountsModel {
    let is_demo = store.workspace().is_demo();
    let current = (!is_demo).then(|| &**store.workspace().id());
    let pending = matches!(
        store.controller_state(),
        aaacord_session::ControllerState::Connecting
            | aaacord_session::ControllerState::Reconnecting
    );
    let notice = store
        .live()
        .accounts_notice
        .clone()
        .or_else(|| store.live().rejected_reason.map(str::to_owned))
        .unwrap_or_default();
    live_models::accounts_model(is_demo, &store.live().accounts, current, pending, notice)
}

fn display_name_for(store: &Store, user_id: &str) -> aaacord_types::Text {
    let live = store.live();
    if let Some(user) = live.users.get(user_id)
        && !user.name.is_empty()
    {
        return user.name.clone();
    }
    if let Some(rel) = live.relationships.iter().find(|r| &*r.user.id == user_id)
        && !rel.user.name.is_empty()
    {
        return rel.user.name.clone();
    }
    for group in store.workspace().groups() {
        if let Some(member) = group.member(user_id)
            && !member.name.is_empty()
        {
            return member.name.clone();
        }
    }
    user_id.into()
}

pub(super) fn self_profile_model(store: &Store) -> crate::social::SelfProfileModel {
    let id = store.workspace().id();
    let live = store.live();
    let listening_with = live
        .listening
        .as_deref()
        .map(|uid| display_name_for(store, uid));
    live_models::self_profile_model(
        store.workspace(),
        store.settings(),
        live.self_user.as_ref(),
        live.profiles.get(id),
        live.presences.get(id),
        &live.own_activities,
        listening_with,
        &live.custom_emoji,
        &live.custom_text,
    )
}

/// What is known about a person: their loaded profile, or else a friend's or cached name.
pub(super) fn profile_model(
    store: &Store,
    user_id: &str,
    guild: Option<&str>,
) -> crate::social::ProfileModel {
    let live = store.live();
    let own = live.self_user.as_ref().filter(|me| &*me.id == user_id);
    let friend = || live.relationships.iter().find(|r| &*r.user.id == user_id);
    let known = own
        .or_else(|| friend().map(|friend| &friend.user))
        .cloned()
        .or_else(|| {
            let user = live.users.get(user_id)?;
            Some(aaacord_types::User {
                id: user_id.into(),
                name: user.name.clone(),
                handle: user.handle.clone(),
                avatar: user.avatar.clone(),
                bot: user.bot,
                ..Default::default()
            })
        });
    live_models::profile_model(
        store.workspace(),
        store.settings(),
        user_id,
        live.profiles.get(user_id),
        known,
        live.presences.get(user_id),
        &live.own_activities,
        live.listening.clone(),
        guild,
    )
}

pub(super) fn friends_model(store: &Store) -> FriendsModel {
    let signed_in = !store.workspace().is_demo();
    FriendsModel {
        signed_in,
        busy: false,
        entries: store.live().friends.clone(),
        notice: None,
        notice_error: false,
    }
}

pub(super) fn notifications_model(store: &Store) -> crate::social::NotificationsModel {
    let signed_in = !store.workspace().is_demo();
    live_models::notifications_model(
        signed_in,
        store.settings(),
        store.workspace(),
        store.layout(),
        &store.live().notifications,
        &store.live().activity,
    )
}

pub(super) fn search_model(store: &Store, area: SearchArea) -> SearchViewModel {
    let current = store.workspace().current();
    let active_channel_label = current.map(|r| r.label());
    let active_group_name = current.map(|r| r.group_name.to_string());
    let loaded = live_models::search_hits_from_workspace(
        store.workspace(),
        store.layout(),
        SearchArea::LoadedMessages,
        current.map(|r| &*r.channel.id),
        &store.live().activity,
    );
    let pins = live_models::search_hits_from_workspace(
        store.workspace(),
        store.layout(),
        SearchArea::ChannelPins,
        current.map(|r| &*r.channel.id),
        &store.live().activity,
    );
    let bookmarks = live_models::search_hits_from_workspace(
        store.workspace(),
        store.layout(),
        SearchArea::Bookmarks,
        current.map(|r| &*r.channel.id),
        &store.live().activity,
    );
    let activity = live_models::search_hits_from_workspace(
        store.workspace(),
        store.layout(),
        SearchArea::Activity,
        current.map(|r| &*r.channel.id),
        &store.live().activity,
    );
    let server_results = store
        .live()
        .search_hits
        .iter()
        .map(|(ch_id, post)| {
            let room = store.workspace().room(ch_id);
            crate::tools::SearchHit {
                room_id: room.map(|r| r.channel.id.clone()),
                room_label: room.map(|r| r.label()).unwrap_or_default().to_string(),
                room_group: room.map(|r| r.group_name.to_string()).unwrap_or_default(),
                dm: room.is_some_and(|r| r.channel.kind.is_dm()),
                channel_id: ch_id.clone(),
                message_id: post.id.clone(),
                post: Some(post.clone()),
            }
        })
        .collect();
    SearchViewModel {
        self_id: store.workspace().id().clone(),
        active_channel_label: active_channel_label.map(|s| s.to_string()),
        active_group_name,
        areas: SearchArea::ALL.to_vec(),
        initial_area: area,
        initial_query: String::new(),
        loaded,
        pins,
        bookmarks,
        activity,
        server_results,
        server_total: None,
        page_size: crate::tools::DEFAULT_PAGE_SIZE,
        status_override: None,
        error: None,
    }
}

impl Shell {
    pub fn friends_view(&self) -> Option<&Entity<FriendsView>> {
        self.friends_view.as_ref().map(|(v, _)| v)
    }

    pub fn notifications_view(&self) -> Option<&Entity<NotificationsView>> {
        self.notifications_view.as_ref().map(|(v, _)| v)
    }

    pub fn search_view(&self) -> Option<&Entity<SearchView>> {
        match &self.modal {
            Some(ModalOverlay::Search(v, _)) => Some(v),
            _ => None,
        }
    }

    pub fn forum_view(&self) -> Option<&Entity<ForumView>> {
        self.chrome
            .room
            .as_deref()
            .and_then(|id| self.forums.get(id))
            .map(|(v, _)| v)
    }

    pub fn thread_bar(&self) -> Option<&Entity<ThreadBar>> {
        self.thread_bar.as_ref().map(|(v, _)| v)
    }

    pub fn self_profile_view(&self) -> Option<&Entity<SelfProfileView>> {
        self.self_profile.as_ref().map(|(v, _)| v)
    }

    pub fn profile_view(&self) -> Option<&Entity<ProfileView>> {
        self.profile_popout.as_ref().map(|(v, _)| v)
    }

    pub fn signin_view(&self) -> Option<&Entity<SignInView>> {
        match &self.modal {
            Some(ModalOverlay::SignIn(v, _)) => Some(v),
            _ => None,
        }
    }

    pub fn account_menu_open(&self) -> bool {
        self.account_menu.is_some()
    }

    pub fn first_send_dialog_open(&self) -> bool {
        matches!(self.modal, Some(ModalOverlay::FirstSend(..)))
    }

    #[cfg(test)]
    pub fn open_url_dialog_open(&self) -> bool {
        matches!(self.modal, Some(ModalOverlay::OpenUrl(..)))
    }

    #[cfg(test)]
    pub fn lightbox_view(&self) -> Option<&Entity<Lightbox>> {
        match &self.modal {
            Some(ModalOverlay::Lightbox(v, _)) => Some(v),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn media_library_view(&self) -> Option<&Entity<MediaLibrary>> {
        match &self.modal {
            Some(ModalOverlay::MediaLibrary(v, _)) => Some(v),
            _ => None,
        }
    }

    pub fn open_lightbox(
        &mut self,
        items: Vec<MediaItem>,
        index: usize,
        revealed: std::collections::HashSet<gpui::SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let settings = self.store.read(cx).settings();
        let options = LightboxOptions {
            loader: MediaServices::of(cx).loader,
            reveal_all: settings.reveal_all_spoilers,
            revealed,
            hide_title: settings.hide_title,
        };
        let view = cx.new(|cx| Lightbox::new(items, index, options, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &LightboxEvent, window, cx| {
                if matches!(event, LightboxEvent::Close) {
                    this.modal = None;
                    this.focus_room(window, cx);
                    cx.notify();
                }
            },
        );
        self.modal = Some(ModalOverlay::Lightbox(view, sub));
        cx.notify();
    }

    pub fn favorite_gif(&mut self, gif: &MessageGif, cx: &mut Context<Self>) {
        let key = if !gif.url.is_empty() {
            gif.url.as_str()
        } else {
            gif.preview_url.as_str()
        };
        if key.is_empty() {
            self.tell("Could not favorite this GIF.", cx);
            return;
        }
        let saved = live_models::load_gif_favorites(self.store.read(cx).settings());
        let added = !saved
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(key));
        self.store.update(cx, |store, cx| {
            store.configure(cx, |settings| {
                live_models::save_gif_favorite(settings, key, added);
            });
        });
        self.tell(
            if added {
                "Added GIF to favorites"
            } else {
                "Removed GIF from favorites"
            },
            cx,
        );
    }

    pub fn open_media_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (reveal_all, favorites, known_gifs) = {
            let store = self.store.read(cx);
            let favorites = live_models::load_gif_favorites(store.settings());
            let known = store.live().gifs.clone();
            (store.settings().reveal_all_spoilers, favorites, known)
        };
        let mut fav_entries = Vec::new();
        for key in &favorites {
            if let Some(gif) = known_gifs.iter().find(|g| g.id == *key || g.url == *key) {
                let location = if gif.url.is_empty() {
                    Location::Missing
                } else {
                    Location::Remote(gif.url.clone().into())
                };
                let mut entry = LibraryEntry::new(MediaItem::new(
                    key.clone(),
                    gif.title.clone(),
                    MediaKind::Gif,
                    location,
                ));
                entry.source = "gif".into();
                fav_entries.push(entry);
            } else {
                let location = Location::Remote(key.clone().into());
                let mut entry = LibraryEntry::new(MediaItem::new(
                    key.clone(),
                    "Favorite GIF",
                    MediaKind::Gif,
                    location,
                ));
                entry.source = "gif".into();
                fav_entries.push(entry);
            }
        }
        let recent_entries: Vec<LibraryEntry> = known_gifs
            .iter()
            .map(|gif| {
                let location = if gif.url.is_empty() {
                    Location::Missing
                } else {
                    Location::Remote(gif.url.clone().into())
                };
                let mut entry = LibraryEntry::new(MediaItem::new(
                    gif.id.clone(),
                    gif.title.clone(),
                    MediaKind::Gif,
                    location,
                ));
                entry.source = "gif".into();
                entry
            })
            .collect();
        let all_items: Vec<MediaItem> = fav_entries
            .iter()
            .chain(recent_entries.iter())
            .map(|e| e.item.clone())
            .collect();
        let sections = vec![
            LibrarySection {
                id: "favorites".into(),
                name: "Favorites".into(),
                entries: fav_entries,
            },
            LibrarySection {
                id: "recent".into(),
                name: "Recent".into(),
                entries: recent_entries,
            },
        ];
        let options = LibraryOptions {
            loader: MediaServices::of(cx).loader,
            reveal_all,
            revealed: std::collections::HashSet::new(),
            favorites: favorites.into_iter().map(Into::into).collect(),
        };
        let view = cx.new(|cx| MediaLibrary::new(sections, options, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &LibraryEvent, window, cx| match event {
                LibraryEvent::Close => {
                    this.modal = None;
                    this.focus_room(window, cx);
                    cx.notify();
                }
                LibraryEvent::Favorite { key, on } => {
                    let (key, on) = (key.to_string(), *on);
                    this.store.update(cx, |store, cx| {
                        store.configure(cx, |settings| {
                            live_models::save_gif_favorite(settings, &key, on);
                        });
                    });
                    this.tell(
                        if on {
                            "Added GIF to favorites"
                        } else {
                            "Removed GIF from favorites"
                        },
                        cx,
                    );
                }
                LibraryEvent::Open(key) => {
                    if let Some(index) = all_items.iter().position(|item| &item.key == key) {
                        this.open_lightbox(
                            all_items.clone(),
                            index,
                            std::collections::HashSet::new(),
                            window,
                            cx,
                        );
                    }
                }
                LibraryEvent::Revealed(_) => {}
            },
        );
        self.modal = Some(ModalOverlay::MediaLibrary(view, sub));
        cx.notify();
    }

    pub(super) fn sync_account_button(&mut self, cx: &mut Context<Self>) {
        let model = accounts_model(self.store.read(cx));
        self.account_button.update(cx, |btn, cx| {
            btn.set_model(model.clone(), cx);
        });
        if let Some((menu, _)) = &self.account_menu {
            menu.update(cx, |m, cx| m.set_model(model.clone(), cx));
        }
        if let Some(ModalOverlay::Accounts(dlg, _)) = &self.modal {
            dlg.update(cx, |d, cx| d.set_model(model, cx));
        }
    }

    pub(super) fn build_friends_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<FriendsView>, Subscription) {
        let model = friends_model(self.store.read(cx));
        let view = cx.new(|cx| FriendsView::new(model, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &FriendsEvent, window, cx| {
                this.handle_friends_event(event, window, cx);
            },
        );
        (view, sub)
    }

    /// Shows the Notifications page at `tab`, wherever the page is open.
    pub(super) fn open_notifications(
        &mut self,
        tab: crate::social::NotificationsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_tab_pane(cx);
        self.open(Id::from(NOTIFICATIONS_ID), cx);
        // The page is otherwise made once the store has announced the change of room.
        if self.notifications_view.is_none() {
            self.notifications_view = Some(self.build_notifications_view(window, cx));
        }
        if let Some((view, _)) = &self.notifications_view {
            view.update(cx, |view, cx| view.set_tab(tab, cx));
        }
        for slot in self.split_rooms.iter().flatten() {
            if let super::SplitView::Notifications(view, _) = &slot.1 {
                view.update(cx, |view, cx| view.set_tab(tab, cx));
            }
        }
        cx.notify();
    }

    pub(super) fn build_notifications_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<NotificationsView>, Subscription) {
        let model = notifications_model(self.store.read(cx));
        let view = cx.new(|cx| NotificationsView::new(model, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &NotificationsEvent, window, cx| {
                this.handle_notifications_event(event, window, cx);
            },
        );
        (view, sub)
    }

    pub(super) fn build_forum_view(
        &mut self,
        room_id: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<ForumView>, Subscription)> {
        let model = {
            let store = self.store.read(cx);
            let is_forum = store
                .room(room_id)
                .is_some_and(|r| matches!(r.channel.kind, RoomKind::Forum | RoomKind::MediaForum));
            if !is_forum {
                return None;
            }
            let guild_id = store
                .room(room_id)
                .and_then(|r| r.channel.guild_id.as_deref());
            let mut threads = Vec::new();
            if let Some(gid) = guild_id
                && let Some(extra) = store.live().threads.get(gid)
            {
                threads.extend(extra.iter().cloned());
            }
            for room in store.workspace().rooms() {
                if room.channel.parent_id.as_deref() == Some(&**room_id)
                    && room.channel.thread.is_some()
                    && !threads.iter().any(|t| t.id == room.channel.id)
                {
                    threads.push(room.channel.clone());
                }
            }
            live_models::forum_model(store.workspace(), room_id, &threads)
        };
        let room_key = room_id.clone();
        let view = cx.new(|cx| ForumView::new(model, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &ForumEvent, window, cx| match event {
                ForumEvent::OpenPost { id } => {
                    this.run(Cmd::Open(id.clone()), window, cx);
                }
                ForumEvent::CreatePost { draft } => {
                    let guild_id = this
                        .store
                        .read(cx)
                        .room(&room_key)
                        .and_then(|r| r.channel.guild_id.clone())
                        .unwrap_or_default();
                    let cmd = BridgeCmd::CreateForumPost {
                        channel_id: room_key.clone(),
                        guild_id,
                        title: draft.name.clone(),
                        message: draft.message.clone(),
                        auto_archive: draft.auto_archive_minutes,
                        tags: draft.tags.iter().map(ToString::to_string).collect(),
                    };
                    let _ = this.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
                }
                ForumEvent::FilterChanged { .. } => {}
            },
        );
        Some((view, sub))
    }

    pub(super) fn ensure_page_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let room_id = self.chrome.room.as_deref();
        if room_id == Some(FRIENDS_ID) {
            if self.friends_view.is_none() {
                self.friends_view = Some(self.build_friends_view(window, cx));
            }
        } else if room_id == Some(NOTIFICATIONS_ID) && self.notifications_view.is_none() {
            self.notifications_view = Some(self.build_notifications_view(window, cx));
        }
    }

    pub(super) fn sync_self_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, _)) = &self.self_profile else {
            return;
        };
        let mut model = self_profile_model(self.store.read(cx));
        // Only the clock differs: leave a half-written status alone.
        model.now_ms = view.read(cx).model().now_ms;
        if *view.read(cx).model() != model && !view.read(cx).custom_editor_open() {
            view.update(cx, |view, cx| view.set_model(model, window, cx));
        }
    }

    pub(super) fn sync_profile_popout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, _)) = &self.profile_popout else {
            return;
        };
        let user_id = view.read(cx).model().user.id.clone();
        let guild_id = self
            .store
            .read(cx)
            .workspace()
            .current()
            .and_then(|r| r.channel.guild_id.clone());
        let mut model = profile_model(self.store.read(cx), &user_id, guild_id.as_deref());
        model.now_ms = view.read(cx).model().now_ms;
        if *view.read(cx).model() != model {
            view.update(cx, |view, cx| view.set_model(model, window, cx));
        }
    }

    /// Unread channels, favorite servers and the choices on the page itself.
    pub(super) fn sync_notifications(&mut self, cx: &mut Context<Self>) {
        let split = self.split_rooms.iter().flatten().map(|slot| &slot.1);
        let split = split.filter_map(|view| match view {
            super::SplitView::Notifications(view, _) => Some(view.clone()),
            _ => None,
        });
        let front = self.notifications_view.iter().map(|(view, _)| view.clone());
        let views: Vec<_> = front.chain(split).collect();
        // The sidebar shows them too, so not only while the page is open.
        self.store
            .update(cx, |store, cx| store.load_mentions_once(cx));
        if views.is_empty() {
            return;
        }
        let model = notifications_model(self.store.read(cx));
        for view in views {
            if *view.read(cx).model() != model {
                view.update(cx, |view, cx| view.set_model(model.clone(), cx));
            }
        }
    }

    pub(super) fn sync_social_views(&mut self, cx: &mut Context<Self>) {
        let friends = friends_model(self.store.read(cx));
        let notifications = notifications_model(self.store.read(cx));
        if let Some((view, _)) = &self.friends_view {
            view.update(cx, |v, cx| v.set_model(friends.clone(), cx));
        }
        if let Some((view, _)) = &self.notifications_view {
            view.update(cx, |v, cx| v.set_model(notifications.clone(), cx));
        }
        for slot in self.split_rooms.iter().flatten() {
            match &slot.1 {
                super::SplitView::Friends(view, _) => {
                    view.update(cx, |v, cx| v.set_model(friends.clone(), cx));
                }
                super::SplitView::Notifications(view, _) => {
                    view.update(cx, |v, cx| v.set_model(notifications.clone(), cx));
                }
                _ => {}
            }
        }
    }

    pub(super) fn sync_forum_view(
        &mut self,
        room_id: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.forums.contains_key(room_id) {
            return;
        }
        if let Some(pair) = self.build_forum_view(room_id, window, cx) {
            self.forums.insert(room_id.clone(), pair);
        }
    }

    pub(super) fn sync_thread_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let room_id = match self.chrome.room.clone().filter(|_| !self.chrome.page) {
            Some(id)
                if self
                    .store
                    .read(cx)
                    .room(&id)
                    .is_some_and(super::header::has_threads) =>
            {
                id
            }
            _ => {
                self.thread_bar = None;
                return;
            }
        };
        let model = live_models::thread_list_model(self.store.read(cx).workspace(), &room_id);
        let should_show = model.current_thread.is_some() || !model.threads.is_empty();
        if !should_show {
            self.thread_bar = None;
            return;
        }
        if let Some((bar, _)) = &self.thread_bar {
            bar.update(cx, |b, cx| b.set_model(model, cx));
        } else {
            let bar = cx.new(|_| ThreadBar::new(model));
            let sub = cx.subscribe_in(&bar, window, |this, _, event: &ThreadEvent, window, cx| {
                this.handle_thread_event(event, window, cx);
            });
            self.thread_bar = Some((bar, sub));
        }
    }

    fn handle_thread_event(
        &mut self,
        event: &ThreadEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ThreadEvent::Open { id } => {
                self.modal = None;
                self.run(Cmd::Open(id.clone()), window, cx);
            }
            ThreadEvent::BackToParent { parent_id } => {
                self.modal = None;
                self.run(Cmd::Open(parent_id.clone()), window, cx);
            }
            ThreadEvent::Join { id } => {
                let cmd = BridgeCmd::JoinThread {
                    thread_id: id.clone(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            ThreadEvent::Leave { id } => {
                let cmd = BridgeCmd::LeaveThread {
                    thread_id: id.clone(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            ThreadEvent::Create { draft } => {
                if let Some(room_id) = self.chrome.room.clone()
                    && self
                        .store
                        .read(cx)
                        .room(&room_id)
                        .is_some_and(super::header::has_threads)
                {
                    let guild_id = self
                        .store
                        .read(cx)
                        .room(&room_id)
                        .and_then(|r| r.channel.guild_id.clone())
                        .unwrap_or_default();
                    let kind = if draft.private { 12 } else { 11 };
                    let cmd = BridgeCmd::CreateThread {
                        channel_id: room_id,
                        guild_id,
                        title: draft.name.clone(),
                        auto_archive: draft.auto_archive_minutes,
                        kind,
                    };
                    let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
                }
                self.modal = None;
                cx.notify();
            }
            ThreadEvent::OpenCreateDialog => {
                self.open_create_thread(window, cx);
            }
            ThreadEvent::ToggleDrawer => {
                self.open_threads(window, cx);
            }
            ThreadEvent::CloseDrawer => {
                self.modal = None;
                self.focus_room(window, cx);
                cx.notify();
            }
        }
    }

    pub fn toggle_account_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.account_menu.take().is_some() {
            self.account_menu_dismissed_at = None;
            cx.notify();
            return;
        }
        if self
            .account_menu_dismissed_at
            .take()
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250))
        {
            return;
        }
        let model = accounts_model(self.store.read(cx));
        let menu = cx.new(|cx| AccountMenuPopover::new(model, cx));
        let sub = cx.subscribe_in(
            &menu,
            window,
            |this, _, event: &AccountEvent, window, cx| {
                this.handle_account_event(event, window, cx);
            },
        );
        self.account_menu = Some((menu, sub));
        cx.notify();
    }

    fn handle_account_event(
        &mut self,
        event: &AccountEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AccountEvent::ToggleMenu => self.toggle_account_menu(window, cx),
            AccountEvent::Dismiss => {
                self.account_menu = None;
                if matches!(self.modal, Some(ModalOverlay::Accounts(..))) {
                    self.modal = None;
                }
                cx.notify();
            }
            AccountEvent::ManageAccounts => {
                self.account_menu = None;
                self.open_accounts(window, cx);
            }
            AccountEvent::AddAccount => {
                self.account_menu = None;
                self.open_signin(SignInMode::AddAccount, window, cx);
            }
            AccountEvent::ContinueOffline => {
                self.account_menu = None;
                self.modal = None;
                self.store.update(cx, |s, cx| {
                    s.live_disconnect(cx);
                    s.reset_to_demo(cx);
                });
                cx.notify();
            }
            AccountEvent::Switch(id) => {
                self.account_menu = None;
                let slot = self
                    .store
                    .read(cx)
                    .live()
                    .accounts
                    .iter()
                    .find(|s| s.id == *id)
                    .cloned();
                if let Some(slot) = slot
                    && let Some(token) = slot.session_key
                {
                    let res = self.store.update(cx, |s, cx| {
                        s.live_switch_account(token, slot.name, Some(slot.id.to_string()), cx)
                    });
                    if res.is_err() {
                        self.tell("Offline mode refused account switch.", cx);
                    }
                }
                cx.notify();
            }
            AccountEvent::SignOut(id) => {
                let cmd = BridgeCmd::SignOutAccount(id.clone());
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            AccountEvent::Remove(id) => {
                let cmd = BridgeCmd::RemoveAccount(id.clone());
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            AccountEvent::SignIn(_) => {
                self.account_menu = None;
                self.open_signin(SignInMode::AddAccount, window, cx);
            }
            AccountEvent::CancelSignIn => {
                let _ = self
                    .store
                    .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::CancelQr, cx));
                self.modal = None;
                cx.notify();
            }
        }
    }

    pub fn open_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = accounts_model(self.store.read(cx));
        let dlg = cx.new(|cx| AccountsDialog::new(model, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, event: &AccountEvent, window, cx| {
            this.handle_account_event(event, window, cx);
        });
        self.modal = Some(ModalOverlay::Accounts(dlg, sub));
        cx.notify();
    }

    pub fn open_signin(&mut self, mode: SignInMode, window: &mut Window, cx: &mut Context<Self>) {
        self.store.update(cx, |s, _| s.clear_auth_state());
        let model = match mode {
            SignInMode::Startup => SignInModel::startup(),
            SignInMode::AddAccount => SignInModel::add_account(),
        };
        let view = cx.new(|cx| SignInView::new(model, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event: &SignInEvent, window, cx| {
            this.handle_signin_event(event, window, cx);
        });
        self.modal = Some(ModalOverlay::SignIn(view, sub));
        cx.notify();
    }

    fn handle_signin_event(
        &mut self,
        event: &SignInEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SignInEvent::SubmitEmail { login, password } => {
                let cmd = BridgeCmd::EmailLogin {
                    login: login.clone(),
                    password: Secret::new(password.clone()),
                };
                if self
                    .store
                    .update(cx, |s, cx| {
                        s.clear_auth_state();
                        s.live_send_cmd(cmd, cx)
                    })
                    .is_err()
                    && let Some(ModalOverlay::SignIn(v, _)) = &self.modal
                {
                    v.update(cx, |view, cx| {
                        view.set_busy(false, cx);
                        view.set_email_status(
                            "Network access is disabled in offline mode.",
                            StatusTone::Error,
                            cx,
                        );
                    });
                }
            }
            SignInEvent::SubmitMfa {
                method,
                ticket,
                login_instance_id,
                code,
            } => {
                let net_method = match method {
                    MfaMethod::Totp => NetMfaMethod::Totp,
                    MfaMethod::Backup => NetMfaMethod::Backup,
                    MfaMethod::Sms => NetMfaMethod::Sms,
                };
                let cmd = BridgeCmd::VerifyMfa {
                    method: net_method,
                    ticket: Secret::new(ticket.clone()),
                    login_instance_id: login_instance_id.clone(),
                    code: code.clone(),
                };
                let _ = self.store.update(cx, |s, cx| {
                    s.clear_auth_state();
                    s.live_send_cmd(cmd, cx)
                });
            }
            SignInEvent::SendSms { ticket } => {
                let cmd = BridgeCmd::SendSms {
                    ticket: Secret::new(ticket.clone()),
                };
                let _ = self.store.update(cx, |s, cx| {
                    s.clear_auth_state();
                    s.live_send_cmd(cmd, cx)
                });
            }
            SignInEvent::StartQr => {
                // Explicit user click only. Never auto-started when opening SignInView.
                let runner = self.qr_runner.clone().unwrap_or_else(|| {
                    let guard = self.store.read(cx).guard().clone();
                    std::sync::Arc::new(aaacord_session::NetQrRunner::new(
                        guard,
                        aaacord_net::identity::Identity::shared(),
                        aaacord_net::cooldown::Cooldowns::shared(),
                    ))
                });
                let res = self.store.update(cx, |s, cx| {
                    s.clear_auth_state();
                    s.live_send_cmd(BridgeCmd::StartQr { runner }, cx)
                });
                if res.is_err()
                    && let Some(ModalOverlay::SignIn(v, _)) = &self.modal
                {
                    v.update(cx, |view, cx| {
                        view.set_qr_state(
                            QrStage::Failed {
                                detail: "Offline mode refuses QR sign-in.".into(),
                            },
                            None,
                            cx,
                        );
                    });
                }
            }
            SignInEvent::CancelQr => {
                let _ = self
                    .store
                    .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::CancelQr, cx));
            }
            SignInEvent::ContinueOffline | SignInEvent::Cancel => {
                let _ = self
                    .store
                    .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::CancelQr, cx));
                self.modal = None;
                window.focus(&self.focus, cx);
                self.focus_room(window, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn sync_auth_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = (match &self.modal {
            Some(ModalOverlay::SignIn(v, _)) => Some(v.clone()),
            _ => None,
        }) else {
            return;
        };
        let auth = self.store.update(cx, |s, _| {
            let a = &mut s.live_mut().auth;
            (
                a.signed_in_token.take(),
                a.mfa.take(),
                a.email_error.take(),
                a.sms_phone.take(),
                a.sms_error.take(),
                a.qr_update.take(),
                a.qr_finished.take(),
            )
        });
        let (signed_in_token, mfa, email_error, sms_phone, sms_error, qr_update, qr_finished) =
            auth;
        let mut connect_token = signed_in_token;
        if connect_token.is_none()
            && let Some((Some(token), _, _)) = &qr_finished
        {
            connect_token = Some(token.clone());
        }
        if let Some(token) = connect_token {
            view.update(cx, |view, cx| {
                view.set_busy(false, cx);
                view.set_email_status("Signed in.", StatusTone::Good, cx);
            });
            self.modal = None;
            window.focus(&self.focus, cx);
            self.tell("Signing in…", cx);
            let res = self.store.update(cx, |s, cx| {
                if s.controller_state() != aaacord_session::ControllerState::Offline {
                    s.live_switch_account(token, "", None, cx)
                } else {
                    s.live_connect(token, "", None, cx)
                }
            });
            if res.is_err() {
                self.tell("Network access is disabled in offline mode.", cx);
            }
            cx.notify();
            return;
        }
        view.update(cx, |view, cx| {
            if let Some(err) = email_error {
                view.set_busy(false, cx);
                view.set_email_status(err.clone(), StatusTone::Error, cx);
                if view.model().mfa.is_some() {
                    view.set_mfa_status(err, StatusTone::Error, cx);
                }
            } else if let Some((ticket, login_instance_id, methods)) = mfa {
                view.set_busy(false, cx);
                view.set_mfa(
                    Some(MfaPrompt::new(
                        ticket.expose(),
                        login_instance_id,
                        methods.totp,
                        methods.backup,
                        methods.sms,
                    )),
                    window,
                    cx,
                );
            }
            if let Some(phone) = sms_phone {
                view.set_busy(false, cx);
                view.set_mfa_status(format!("SMS code sent to {phone}."), StatusTone::Good, cx);
            }
            if let Some(err) = sms_error {
                view.set_busy(false, cx);
                view.set_mfa_status(err, StatusTone::Error, cx);
            }
            if let Some(update) = qr_update {
                match update {
                    aaacord_net::remote_auth::RemoteAuthUpdate::Connecting
                    | aaacord_net::remote_auth::RemoteAuthUpdate::Expired => {
                        view.set_qr_state(QrStage::Connecting, None, cx);
                    }
                    aaacord_net::remote_auth::RemoteAuthUpdate::WaitingForScan { url, .. } => {
                        let grid = aaacord_net::qr::encode(&url).and_then(|m| {
                            let size = m.size();
                            let mr = &m;
                            let modules = (0..size)
                                .flat_map(|y| (0..size).map(move |x| mr.get(x, y)))
                                .collect();
                            crate::signin::QrGrid::new(size, modules)
                        });
                        view.set_qr_state(QrStage::WaitingForScan, grid, cx);
                    }
                    aaacord_net::remote_auth::RemoteAuthUpdate::Scanned { username, .. } => {
                        view.set_qr_state(QrStage::Scanned { username }, None, cx);
                    }
                    aaacord_net::remote_auth::RemoteAuthUpdate::Approved => {
                        view.set_qr_state(QrStage::Approved, None, cx);
                    }
                }
            }
            if let Some((None, stage, err)) = qr_finished {
                let mapped = match stage {
                    aaacord_net::remote_auth::RemoteAuthStage::Approved => QrStage::Approved,
                    aaacord_net::remote_auth::RemoteAuthStage::Expired => QrStage::Expired {
                        detail: err.unwrap_or_else(|| "QR code expired.".into()),
                    },
                    aaacord_net::remote_auth::RemoteAuthStage::Canceled => QrStage::Canceled {
                        detail: err.unwrap_or_else(|| "Canceled.".into()),
                    },
                    _ => QrStage::Failed {
                        detail: err.unwrap_or_else(|| "QR sign-in failed.".into()),
                    },
                };
                view.set_qr_state(mapped, None, cx);
            }
        });
    }

    pub fn open_join_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dlg = cx.new(|cx| JoinServerDialog::new(JoinServerModel::default(), window, cx));
        let sub =
            cx.subscribe_in(
                &dlg,
                window,
                |this, dlg, event: &JoinServerEvent, _, cx| match event {
                    JoinServerEvent::CheckInvite(code) => {
                        let cmd = BridgeCmd::PreviewInvite {
                            input: code.clone(),
                        };
                        this.ask_from_join(dlg, cmd, cx);
                    }
                    JoinServerEvent::JoinInvite(code) => {
                        let cmd = BridgeCmd::AcceptInvite {
                            input: code.clone(),
                        };
                        this.ask_from_join(dlg, cmd, cx);
                    }
                    JoinServerEvent::CreateServer(name) => {
                        let cmd = BridgeCmd::CreateServer { name: name.clone() };
                        this.ask_from_join(dlg, cmd, cx);
                    }
                    JoinServerEvent::Close => {
                        this.modal = None;
                        cx.notify();
                    }
                },
            );
        self.modal = Some(ModalOverlay::JoinServer(dlg, sub));
        cx.notify();
    }

    /// Sends what the Add a server dialog asked for, or says there why it was not sent.
    fn ask_from_join(
        &mut self,
        dlg: &Entity<JoinServerDialog>,
        cmd: BridgeCmd,
        cx: &mut Context<Self>,
    ) {
        if let Some(refused) = self.request(cmd, cx) {
            dlg.update(cx, |d, cx| d.fail(refused, cx));
        }
    }

    /// Sends a command. Answers with the reason when it could not be sent.
    fn request(&mut self, cmd: BridgeCmd, cx: &mut Context<Self>) -> Option<&'static str> {
        let sent = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
        sent.err()
            .map(|_| "Network access is disabled in offline mode.")
    }

    /// Hands what came back to the dialog that asked. One that was closed since, or that is
    /// about something else, is left alone, and the status line speaks instead.
    pub(super) fn take_server_answers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers = self
            .store
            .update(cx, |s, _| std::mem::take(&mut s.live_mut().server_answers));
        for answer in answers {
            match answer {
                ServerAnswer::Preview(result) => self.invite_previewed(result, cx),
                ServerAnswer::Joined(result) => self.server_joined(result, window, cx),
                ServerAnswer::Invite { channel_id, result } => {
                    self.invite_created(&channel_id, result, window, cx);
                }
                ServerAnswer::Revoked { code, result } => {
                    self.invite_revoked(&code, result, window, cx);
                }
                ServerAnswer::Nickname {
                    guild_id,
                    nick,
                    result,
                } => self.nickname_set(&guild_id, nick, result, window, cx),
            }
        }
    }

    /// The Add a server dialog, while it waits for an answer.
    fn waiting_join(&self, cx: &gpui::App) -> Option<Entity<JoinServerDialog>> {
        match &self.modal {
            Some(ModalOverlay::JoinServer(dlg, _)) if dlg.read(cx).model().busy => {
                Some(dlg.clone())
            }
            _ => None,
        }
    }

    fn invite_previewed(
        &mut self,
        result: Result<aaacord_net::api::InviteInfo, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(dlg) = self.waiting_join(cx) else {
            return;
        };
        dlg.update(cx, |d, cx| match result {
            Ok(info) => {
                d.set_busy(false, cx);
                d.set_preview(
                    Some(InvitePreview {
                        code: info.code.into(),
                        guild_id: info.guild_id,
                        guild_name: info.guild_name.into(),
                        channel_name: info.channel_name.into(),
                        inviter_name: info.inviter.into(),
                        members: info.members.max(0) as u32,
                        online: info.online.max(0) as u32,
                        expires_label: info.expires_at.into(),
                    }),
                    cx,
                );
                d.set_status("Invite ready.", StatusTone::Good, cx);
            }
            Err(err) => {
                d.set_preview(None, cx);
                d.fail(err, cx);
            }
        });
    }

    fn server_joined(
        &mut self,
        result: Result<JoinedServer, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dlg = self.waiting_join(cx);
        match result {
            Ok(JoinedServer {
                name,
                outcome: JoinOutcome::Already,
            }) => {
                if let Some(dlg) = dlg {
                    dlg.update(cx, |d, cx| {
                        d.set_busy(false, cx);
                        d.set_status("You’re already in this server.", StatusTone::Good, cx);
                    });
                }
                self.tell(format!("Already in {name}"), cx);
            }
            Ok(JoinedServer { name, outcome }) => {
                if dlg.is_some() {
                    self.modal = None;
                    self.focus_room(window, cx);
                    cx.notify();
                }
                let done = if outcome == JoinOutcome::Created {
                    "Created"
                } else {
                    "Joined"
                };
                self.tell(format!("{done} {name}"), cx);
            }
            Err(err) => match dlg {
                Some(dlg) => dlg.update(cx, |d, cx| d.fail(err, cx)),
                None => self.tell(err, cx),
            },
        }
    }

    fn invite_created(
        &mut self,
        channel: &Id,
        result: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ModalOverlay::CreateInvite(dlg, _)) = &self.modal else {
            return;
        };
        let model = dlg.read(cx).model();
        if !model.busy || !model.channels.iter().any(|c| c.id == *channel) {
            return;
        }
        dlg.update(cx, |d, cx| match result {
            Ok(code) => d.set_created_code(code, window, cx),
            Err(err) => d.set_error(err, cx),
        });
    }

    fn invite_revoked(
        &mut self,
        code: &str,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ModalOverlay::CreateInvite(dlg, _)) = &self.modal
            && dlg.read(cx).model().created_code.as_deref() == Some(code)
        {
            dlg.update(cx, |d, cx| match result {
                Ok(()) => d.set_revoked(window, cx),
                Err(err) => d.set_error(err, cx),
            });
            return;
        }
        self.tell(result.err().unwrap_or("Invite revoked.".into()), cx);
    }

    fn nickname_set(
        &mut self,
        guild: &Id,
        nick: Option<String>,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dlg = match &self.modal {
            Some(ModalOverlay::ServerNickname(dlg, _))
                if dlg.read(cx).busy() && dlg.read(cx).guild_id() == guild =>
            {
                Some(dlg.clone())
            }
            _ => None,
        };
        match (result, dlg) {
            (Ok(()), dlg) => {
                if dlg.is_some() {
                    self.modal = None;
                    self.focus_room(window, cx);
                    cx.notify();
                }
                self.tell(
                    match nick {
                        Some(nick) => format!("Nickname set to {nick}."),
                        None => "Nickname reset.".into(),
                    },
                    cx,
                );
            }
            (Err(err), Some(dlg)) => dlg.update(cx, |d, cx| d.fail(err, cx)),
            (Err(err), None) => self.tell(err, cx),
        }
    }

    pub fn open_leave_server(&mut self, guild_id: Id, cx: &mut Context<Self>) {
        let name = self
            .store
            .read(cx)
            .workspace()
            .group(&guild_id)
            .map(|g| g.name.to_string())
            .unwrap_or_else(|| "this server".into());
        let dlg = cx.new(|cx| LeaveServerDialog::new(guild_id, name, cx));
        let sub = cx.subscribe(&dlg, |this, _, event: &LeaveServerEvent, cx| {
            match event {
                LeaveServerEvent::Confirm { guild_id } => {
                    let cmd = BridgeCmd::LeaveServer {
                        guild_id: guild_id.clone(),
                    };
                    if let Some(refused) = this.request(cmd, cx) {
                        this.tell(refused, cx);
                    }
                    this.modal = None;
                }
                LeaveServerEvent::Cancel => {
                    this.modal = None;
                }
            }
            cx.notify();
        });
        self.modal = Some(ModalOverlay::LeaveServer(dlg, sub));
        cx.notify();
    }

    pub fn open_server_nickname(
        &mut self,
        guild_id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, nick) = {
            let space = self.store.read(cx).workspace();
            let group = space.group(&guild_id);
            let own = group.and_then(|group| group.member(space.id()));
            (
                group.map_or_else(|| "Server".into(), |g| g.name.to_string()),
                own.map(|own| own.nick.to_string()).unwrap_or_default(),
            )
        };
        let dlg = cx.new(|cx| ServerNicknameDialog::new(guild_id, name, nick, window, cx));
        let sub = cx.subscribe(&dlg, |this, dlg, event: &ServerNicknameEvent, cx| {
            match event {
                ServerNicknameEvent::Save { guild_id, nickname } => {
                    let cmd = BridgeCmd::SetNickname {
                        guild_id: guild_id.clone(),
                        nick: nickname.clone(),
                    };
                    if let Some(refused) = this.request(cmd, cx) {
                        dlg.update(cx, |d, cx| d.fail(refused, cx));
                    }
                }
                ServerNicknameEvent::Cancel => {
                    this.modal = None;
                }
            }
            cx.notify();
        });
        self.modal = Some(ModalOverlay::ServerNickname(dlg, sub));
        cx.notify();
    }

    pub fn open_create_invite(
        &mut self,
        guild_id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (guild_name, channels) = {
            let store = self.store.read(cx);
            let group = store.workspace().group(&guild_id);
            let name = group
                .map(|g| g.name.to_string())
                .unwrap_or_else(|| "Server".into());
            let list: Vec<InviteChannel> = group
                .map(|g| {
                    g.rooms
                        .iter()
                        .filter_map(|id| store.workspace().room(id))
                        .map(|r| InviteChannel {
                            id: r.channel.id.clone(),
                            label: r.label().into(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            (name, list)
        };
        let model = CreateInviteModel::new(guild_id, guild_name, channels, 0, true);
        let dlg = cx.new(|cx| CreateInviteDialog::new(model, window, cx));
        let sub = cx.subscribe(
            &dlg,
            |this, dlg, event: &CreateInviteEvent, cx| match event {
                CreateInviteEvent::Create { channel_id, .. } => {
                    let cmd = BridgeCmd::CreateInvite {
                        channel_id: channel_id.clone(),
                    };
                    if let Some(refused) = this.request(cmd, cx) {
                        dlg.update(cx, |d, cx| d.set_error(refused, cx));
                    }
                }
                CreateInviteEvent::Copy(url) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.to_string()));
                    this.tell("Invite link copied.", cx);
                }
                CreateInviteEvent::Revoke { code, .. } => {
                    let cmd = BridgeCmd::RevokeInvite {
                        code: code.to_string(),
                    };
                    if let Some(refused) = this.request(cmd, cx) {
                        dlg.update(cx, |d, cx| d.set_error(refused, cx));
                    }
                }
                CreateInviteEvent::Close => {
                    this.modal = None;
                    cx.notify();
                }
            },
        );
        self.modal = Some(ModalOverlay::CreateInvite(dlg, sub));
        cx.notify();
    }

    pub fn open_search(&mut self, area: SearchArea, window: &mut Window, cx: &mut Context<Self>) {
        let model = search_model(self.store.read(cx), area);
        let view = cx.new(|cx| SearchView::new(model, window, cx));
        let sub =
            cx.subscribe_in(
                &view,
                window,
                |this, _, event: &SearchEvent, window, cx| match event {
                    SearchEvent::Jump { room, message } => {
                        this.modal = None;
                        let (room, message) = (room.clone(), message.clone());
                        this.store
                            .update(cx, |store, cx| store.reveal(&room, &message, cx));
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }
                    SearchEvent::RemoveBookmark { channel, message } => {
                        let (channel, message) = (channel.clone(), message.clone());
                        this.store.update(cx, |store, cx| {
                            store.edit([StoreEvent::Social], cx, |_, layout| {
                                layout
                                    .bookmarks
                                    .retain(|b| b.channel != channel || b.message != message);
                            });
                        });
                    }
                    SearchEvent::RequestServerSearch { query, offset } => {
                        if let Some(guild_id) = this
                            .store
                            .read(cx)
                            .workspace()
                            .current()
                            .and_then(|r| r.channel.guild_id.clone())
                        {
                            let cmd = BridgeCmd::SearchGuild {
                                guild_id,
                                query: query.clone(),
                                offset: *offset as u32,
                            };
                            let _ = this.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
                        }
                    }
                    SearchEvent::RefreshPins => {
                        if let Some(room_id) = this.chrome.room.clone() {
                            this.store.update(cx, |s, cx| {
                                s.live_load_pins(&room_id, None, cx);
                            });
                        }
                    }
                    SearchEvent::Close => {
                        this.modal = None;
                        this.focus_room(window, cx);
                        cx.notify();
                    }
                },
            );
        self.modal = Some(ModalOverlay::Search(view, sub));
        cx.notify();
    }

    pub fn open_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.modal, Some(ModalOverlay::ThreadDrawer(..))) {
            self.modal = None;
            cx.notify();
            return;
        }
        let Some(room_id) = self.chrome.room.clone().filter(|_| !self.chrome.page) else {
            return;
        };
        if !self
            .store
            .read(cx)
            .room(&room_id)
            .is_some_and(super::header::has_threads)
        {
            return;
        }
        let model = live_models::thread_list_model(self.store.read(cx).workspace(), &room_id);
        let drawer = cx.new(|cx| ThreadDrawer::new(model, window, cx));
        let sub = cx.subscribe_in(
            &drawer,
            window,
            |this, _, event: &ThreadEvent, window, cx| {
                this.handle_thread_event(event, window, cx);
            },
        );
        self.modal = Some(ModalOverlay::ThreadDrawer(drawer, sub));
        cx.notify();
    }

    pub fn open_create_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let can_thread = self
            .chrome
            .room
            .as_deref()
            .filter(|_| !self.chrome.page)
            .and_then(|id| self.store.read(cx).room(id))
            .is_some_and(super::header::has_threads);
        if !can_thread {
            return;
        }
        let dlg = cx.new(|cx| CreateThreadDialog::new("New thread", "", false, true, window, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, event: &ThreadEvent, window, cx| {
            this.handle_thread_event(event, window, cx);
        });
        self.modal = Some(ModalOverlay::CreateThread(dlg, sub));
        cx.notify();
    }

    pub fn open_self_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.self_profile.take().is_some() {
            cx.notify();
            return;
        }
        self.profile_popout = None;
        let model = {
            let store = self.store.read(cx);
            self_profile_model(store)
        };
        let view = cx.new(|cx| SelfProfileView::new(model, window, cx));
        let sub = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SelfProfileEvent, window, cx| {
                match event {
                    SelfProfileEvent::SetAvailability(status) => {
                        let status = *status;
                        this.store
                            .update(cx, |s, cx| s.live_set_presence(status, cx));
                    }
                    SelfProfileEvent::SetCustomStatus { emoji, text } => {
                        let (emoji, text) = (emoji.to_string(), text.to_string());
                        this.store
                            .update(cx, |s, cx| s.live_set_custom_status(emoji, text, cx));
                    }
                    SelfProfileEvent::ClearCustomStatus => {
                        this.store.update(cx, |s, cx| {
                            s.live_set_custom_status(String::new(), String::new(), cx)
                        });
                    }
                    SelfProfileEvent::StopListening => {
                        if this.store.read(cx).workspace().is_demo()
                            || this.store.read(cx).is_offline()
                        {
                            this.tell("Listening along requires a live Discord account.", cx);
                        } else {
                            let _ = this
                                .store
                                .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::StopListening, cx));
                        }
                    }
                    SelfProfileEvent::SwitchAccounts => {
                        this.self_profile = None;
                        this.open_accounts(window, cx);
                    }
                    SelfProfileEvent::CopyUserId(id) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(id.to_string()));
                        this.tell("Copied user ID.", cx);
                    }
                    SelfProfileEvent::Dismiss => {
                        this.self_profile = None;
                    }
                }
                cx.notify();
            },
        );
        self.self_profile = Some((view, sub));
        // The name, tag and badges of now, as they may have changed elsewhere.
        self.store.update(cx, |store, cx| {
            if !store.workspace().is_demo() {
                let user_id = store.workspace().id().clone();
                let cmd = BridgeCmd::LoadProfile {
                    user_id,
                    guild_id: None,
                };
                let _ = store.live_send_cmd(cmd, cx);
            }
        });
        cx.notify();
    }

    pub fn open_profile(&mut self, user_id: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.self_profile = None;
        let guild_id = self
            .store
            .read(cx)
            .workspace()
            .current()
            .and_then(|r| r.channel.guild_id.clone());
        let model = {
            let store = self.store.read(cx);
            profile_model(store, &user_id, guild_id.as_deref())
        };
        let view = cx.new(|cx| ProfileView::new(model, window, cx));
        let sub = cx.subscribe(&view, |this, _, event: &ProfileEvent, cx| {
            match event {
                ProfileEvent::SendMessage { user_id, .. } => {
                    let existing =
                        crate::members::direct_message(this.store.read(cx).workspace(), user_id);
                    if let Some(dm_id) = existing {
                        this.profile_popout = None;
                        this.open(dm_id, cx);
                    } else {
                        let cmd = BridgeCmd::CreateDm {
                            user_id: user_id.clone(),
                        };
                        let _ = this.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
                    }
                }
                ProfileEvent::AskToJoin { user_id, app_id } => {
                    if this.store.read(cx).workspace().is_demo() || this.store.read(cx).is_offline()
                    {
                        this.tell("Activity actions require a live Discord account.", cx);
                    } else {
                        let existing = crate::members::direct_message(
                            this.store.read(cx).workspace(),
                            user_id,
                        );
                        if existing.is_none() {
                            let _ = this.store.update(cx, |s, cx| {
                                s.live_send_cmd(
                                    BridgeCmd::CreateDm {
                                        user_id: user_id.clone(),
                                    },
                                    cx,
                                )
                            });
                        }
                        let _ = this.store.update(cx, |s, cx| {
                            s.live_send_cmd(
                                BridgeCmd::AskToJoin {
                                    user_id: user_id.clone(),
                                    app_id: app_id.clone(),
                                },
                                cx,
                            )
                        });
                        this.tell("Sent join request.", cx);
                    }
                }
                ProfileEvent::ListenAlong { user_id } => {
                    if this.store.read(cx).workspace().is_demo() || this.store.read(cx).is_offline()
                    {
                        this.tell("Activity actions require a live Discord account.", cx);
                    } else {
                        let _ = this.store.update(cx, |s, cx| {
                            s.live_send_cmd(
                                BridgeCmd::ListenAlong {
                                    user_id: user_id.clone(),
                                },
                                cx,
                            )
                        });
                    }
                }
                ProfileEvent::StopListening => {
                    if this.store.read(cx).workspace().is_demo() || this.store.read(cx).is_offline()
                    {
                        this.tell("Activity actions require a live Discord account.", cx);
                    } else {
                        let _ = this
                            .store
                            .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::StopListening, cx));
                    }
                }
                ProfileEvent::OpenActivityButton {
                    user_id,
                    app_id,
                    index,
                } => {
                    if this.store.read(cx).workspace().is_demo() || this.store.read(cx).is_offline()
                    {
                        this.tell("Activity actions require a live Discord account.", cx);
                    } else {
                        let _ = this.store.update(cx, |s, cx| {
                            s.live_send_cmd(
                                BridgeCmd::OpenActivityButton {
                                    user_id: user_id.clone(),
                                    app_id: app_id.clone(),
                                    index: *index,
                                },
                                cx,
                            )
                        });
                    }
                }
                ProfileEvent::CopyUserId(id) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(id.to_string()));
                    this.tell("Copied user ID.", cx);
                }
                ProfileEvent::Close => {
                    this.profile_popout = None;
                }
            }
            cx.notify();
        });
        self.profile_popout = Some((view, sub));
        if !self.store.read(cx).is_offline() {
            let cmd = BridgeCmd::LoadProfile { user_id, guild_id };
            let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
        }
        cx.notify();
    }

    pub(super) fn show_first_send_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self
            .store
            .read(cx)
            .live()
            .pending_first_send
            .as_ref()
            .map(|p| p.prompt.clone())
        else {
            if matches!(self.modal, Some(ModalOverlay::FirstSend(..))) {
                self.modal = None;
                cx.notify();
            }
            return;
        };
        let buttons = vec![
            DialogButton::new("send", "Send message", ButtonKind::Primary),
            DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
        ];
        let dlg = cx.new(|cx| Dialog::new("Confirm first send", prompt, buttons, 0, window, cx));
        let sub = cx.subscribe_in(&dlg, window, |this, _, event: &DialogEvent, window, cx| {
            this.modal = None;
            if event.0.as_deref() == Some("send") {
                this.store.update(cx, |s, cx| s.live_confirm_first_send(cx));
            } else {
                this.store.update(cx, |s, cx| s.live_cancel_first_send(cx));
            }
            this.focus_room(window, cx);
            cx.notify();
        });
        self.modal = Some(ModalOverlay::FirstSend(dlg, sub));
        cx.notify();
    }

    pub(super) fn confirm_open_url(
        &mut self,
        address: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dlg, target)) = open_url_dialog(address, window, cx) else {
            return;
        };
        let sub = cx.subscribe_in(
            &dlg,
            window,
            move |this, _, event: &DialogEvent, window, cx| {
                this.modal = None;
                if event.0.as_deref() == Some("open") {
                    cx.open_url(&target);
                }
                this.focus_room(window, cx);
                cx.notify();
            },
        );
        self.modal = Some(ModalOverlay::OpenUrl(dlg, sub));
        cx.notify();
    }

    fn handle_friends_event(
        &mut self,
        event: &FriendsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FriendsEvent::Message(id) => {
                let existing = crate::members::direct_message(self.store.read(cx).workspace(), id);
                if let Some(dm) = existing {
                    self.run(Cmd::Open(dm), window, cx);
                } else {
                    let cmd = BridgeCmd::CreateDm {
                        user_id: id.clone(),
                    };
                    let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
                }
            }
            FriendsEvent::Profile(id) => self.open_profile(id.clone(), window, cx),
            FriendsEvent::Accept(id) => {
                let cmd = BridgeCmd::AcceptFriend {
                    user_id: id.clone(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            FriendsEvent::Ignore(id) | FriendsEvent::Cancel(id) => {
                let cmd = BridgeCmd::IgnoreFriend {
                    user_id: id.clone(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            FriendsEvent::Remove(id) | FriendsEvent::Unblock(id) => {
                let cmd = BridgeCmd::RemoveFriend {
                    user_id: id.clone(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            FriendsEvent::AddFriend(username) => {
                let cmd = BridgeCmd::AddFriend {
                    username: username.to_string(),
                };
                let _ = self.store.update(cx, |s, cx| s.live_send_cmd(cmd, cx));
            }
            FriendsEvent::TabChanged(_) => {}
        }
    }

    /// Marks rooms read from outside of them.
    fn read_rooms(&mut self, rooms: &[Id], cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            if store.mark_read(rooms, true, cx) {
                cx.emit(StoreEvent::Sidebar);
            }
        });
    }

    fn handle_notifications_event(
        &mut self,
        event: &NotificationsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            NotificationsEvent::Jump { room, message } => {
                let (room, message) = (room.clone(), message.clone());
                self.store
                    .update(cx, |store, cx| store.reveal(&room, &message, cx));
                window.focus(&self.focus, cx);
            }
            NotificationsEvent::RemoveItem {
                room,
                message,
                kind,
            } => {
                if *kind == crate::social::NotificationKind::Bookmark {
                    let (room, message) = (room.clone(), message.clone());
                    self.store.update(cx, |store, cx| {
                        store.edit([StoreEvent::Social], cx, |_, layout| {
                            layout
                                .bookmarks
                                .retain(|b| b.channel != room || b.message != message);
                        });
                    });
                } else if *kind == crate::social::NotificationKind::Direct {
                    self.read_rooms(std::slice::from_ref(room), cx);
                } else {
                    use crate::social::NotificationKind;
                    let list = match kind {
                        NotificationKind::Activity => AlertList::Activity,
                        NotificationKind::Role | NotificationKind::Everyone => AlertList::Broad,
                        _ => AlertList::Personal,
                    };
                    let message = Some((room.clone(), message.clone()));
                    self.store
                        .update(cx, |store, cx| store.forget_alerts(list, message, cx));
                }
            }
            NotificationsEvent::Clear(tab) => match tab {
                crate::social::NotificationsTab::Bookmarks => {
                    self.store.update(cx, |store, cx| {
                        store.edit([StoreEvent::Social], cx, |_, layout| {
                            layout.bookmarks.clear();
                        });
                    });
                }
                crate::social::NotificationsTab::ForYou => {
                    let store = self.store.read(cx);
                    let dms: Vec<Id> = live_models::unread_dms(store.workspace(), store.layout())
                        .map(|room| room.channel.id.clone())
                        .collect();
                    self.read_rooms(&dms, cx);
                    self.store.update(cx, |store, cx| {
                        store.forget_alerts(AlertList::Personal, None, cx);
                    });
                }
                crate::social::NotificationsTab::Broad => {
                    self.store.update(cx, |store, cx| {
                        store.forget_alerts(AlertList::Broad, None, cx);
                    });
                }
                crate::social::NotificationsTab::Activity => {
                    self.store.update(cx, |store, cx| {
                        store.forget_alerts(AlertList::Activity, None, cx);
                    });
                }
                // The others have nothing to clear.
                _ => {}
            },
            NotificationsEvent::Refresh => {
                let _ = self
                    .store
                    .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::LoadMentions, cx));
            }
            NotificationsEvent::TogglePref(key, on) => {
                let on = *on;
                let key = *key;
                self.store.update(cx, |store, cx| {
                    store.configure(cx, |s| match key {
                        NotificationPrefKey::ServerMessages => s.notify_server_messages = on,
                        NotificationPrefKey::DirectMessages => s.notify_direct_messages = on,
                        NotificationPrefKey::FavoritesOnly => s.notify_favorites_only.0 = on,
                        NotificationPrefKey::ListFavoritesOnly => {
                            s.notifications_favorites_only.0 = on
                        }
                        NotificationPrefKey::Everyone => s.notify_everyone = on,
                        NotificationPrefKey::Roles => s.notify_roles.0 = on,
                        NotificationPrefKey::Mentions => s.notify_mentions = on,
                        NotificationPrefKey::NotifyWhenFocused => s.notify_when_focused = on,
                        NotificationPrefKey::TrayNotify => s.tray_notify = on,
                        NotificationPrefKey::Sound => s.notify_sound = on,
                        NotificationPrefKey::Popup => s.popup = on,
                        NotificationPrefKey::Flash => s.flash = on,
                        NotificationPrefKey::SilenceAll => {
                            s.notify_none = on;
                            if on {
                                s.notify = Alerts::Off;
                            } else if s.notify == Alerts::Off {
                                s.notify = Alerts::MentionsAndDms;
                            }
                        }
                        NotificationPrefKey::ShowPreview => s.show_preview = on,
                    });
                });
            }
            NotificationsEvent::TabChanged(_) => {}
        }
    }

    /// Closes what is open over the window, as a click beside it does, if that may be closed.
    pub(super) fn dismiss_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.modal.as_ref().filter(|m| m.can_dismiss_backdrop(cx)) else {
            return;
        };
        if matches!(modal, ModalOverlay::SignIn(..)) {
            let _ = self
                .store
                .update(cx, |s, cx| s.live_send_cmd(BridgeCmd::CancelQr, cx));
        }
        self.modal = None;
        self.focus_room(window, cx);
        cx.notify();
    }

    pub(super) fn render_modal_overlay(
        &self,
        modal: &ModalOverlay,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let c = theme(cx).colors;
        let (w, h) = modal.size(cx);
        let inner = if modal.is_backdrop() {
            let width = px(w).min(viewport.width - MODAL_MARGIN * 2.);
            // The layer is below the caption, which stays in reach.
            let room = viewport.height - px(crate::frame::CAPTION) - MODAL_MARGIN * 2.;
            let height = px(h).min(room);
            div()
                .id("modal")
                .debug_selector(|| "modal".into())
                .flex()
                .flex_col()
                .w(width)
                .map(|this| {
                    if modal.fills() {
                        this.h(height)
                    } else {
                        this.min_h(height).max_h(room)
                    }
                })
                .bg(c.panel)
                .border_1()
                .border_color(c.line)
                .rounded(px(6.))
                .overflow_hidden()
                .shadow_lg()
                .map(|this| {
                    if modal.fills() {
                        return this.child(modal.view());
                    }
                    this.child(
                        div()
                            .id("modal-scroll")
                            .debug_selector(|| "modal-scroll".into())
                            .flex_grow(1.)
                            .flex_shrink(1.)
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(div().flex_none().child(modal.view())),
                    )
                })
                .into_any_element()
        } else {
            modal.view()
        };
        if modal.is_backdrop() {
            let dismissible = modal.can_dismiss_backdrop(cx);
            let dismiss = cx.entity().downgrade();
            let inner = if dismissible {
                div()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(inner)
                    .into_any_element()
            } else {
                inner
            };
            div()
                .absolute()
                .inset_0()
                .bg(gpui::rgba(0x00000066))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .when(dismissible, |this| {
                    this.on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        let _ = dismiss.update(cx, |shell, cx| shell.dismiss_modal(window, cx));
                    })
                })
                .child(inner)
                .into_any_element()
        } else {
            inner
        }
    }

    pub(super) fn render_account_menu(
        &self,
        menu: &Entity<AccountMenuPopover>,
        viewport_w: f32,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let dismiss = cx.entity().downgrade();
        deferred(
            anchored()
                .position(point(
                    px((viewport_w - 300.).max(8.)),
                    px(super::MENU_ROW + 2.),
                ))
                .snap_to_window_with_margin(px(6.))
                .child(
                    div()
                        .occlude()
                        .on_mouse_down_out(move |_, _, cx| {
                            let _ = dismiss.update(cx, |shell, cx| {
                                shell.account_menu = None;
                                shell.account_menu_dismissed_at = Some(std::time::Instant::now());
                                cx.notify();
                            });
                        })
                        .child(menu.clone()),
                ),
        )
        .with_priority(3)
        .into_any_element()
    }

    pub(super) fn render_profile_popout(
        &self,
        view: &Entity<ProfileView>,
        viewport_w: f32,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let dismiss = cx.entity().downgrade();
        deferred(
            anchored()
                .position(point(px((viewport_w - 340.).max(12.)), px(72.)))
                .snap_to_window_with_margin(px(6.))
                .child(
                    div()
                        .occlude()
                        .on_mouse_down_out(move |_, _, cx| {
                            let _ = dismiss.update(cx, |shell, cx| {
                                shell.profile_popout = None;
                                cx.notify();
                            });
                        })
                        .child(view.clone()),
                ),
        )
        .with_priority(2)
        .into_any_element()
    }
}
