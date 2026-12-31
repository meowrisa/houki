//! Which account and server picture to draw: an address on Discord's CDN, built from ids
//! and hashes for Discord's CDN. Anything that is not a plain
//! id and hash gives no picture, and the caller draws an initial instead.
//!
//! The address goes to [`media::get`](crate::media::get), which fetches it once for every
//! view while small pictures are allowed and the window is signed in.

use crate::media::{self, Remote, Source};
use aaacord_content::emoji::custom_url;
use aaacord_types::{CustomEmoji, Member};
use gpui::{App, RenderImage, SharedString};
use std::sync::Arc;

fn id(text: &str) -> bool {
    (1..=20).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

fn hash(text: &str) -> bool {
    (1..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The picture of an account, without a size.
pub fn account(user: &str, avatar: &str) -> Option<SharedString> {
    (id(user) && hash(avatar)).then(|| format!("avatars/{user}/{avatar}").into())
}

/// The picture a member chose for one server, or else that of the account.
pub fn member(guild: Option<&str>, member: &Member) -> Option<SharedString> {
    guild
        .and_then(|guild| in_server(guild, &member.id, &member.guild_avatar))
        .or_else(|| account(&member.id, &member.avatar))
}

pub fn in_server(guild: &str, user: &str, avatar: &str) -> Option<SharedString> {
    (id(guild) && id(user) && hash(avatar))
        .then(|| format!("guilds/{guild}/users/{user}/avatars/{avatar}").into())
}

pub fn server(guild: &str, icon: &str) -> Option<SharedString> {
    (id(guild) && hash(icon)).then(|| format!("icons/{guild}/{icon}").into())
}

fn named(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The picture of a profile badge.
pub fn badge(icon: &str) -> Option<Source> {
    named(icon)
        .then(|| Source::Icon(format!("https://cdn.discordapp.com/badge-icons/{icon}.png").into()))
}

/// The picture beside a server tag.
pub fn tag_badge(guild: &str, badge: &str) -> Option<Source> {
    (id(guild) && named(badge)).then(|| {
        let address = format!("https://cdn.discordapp.com/guild-tag-badges/{guild}/{badge}.png");
        Source::Icon(address.into())
    })
}

/// The icon of an application on Discord's CDN.
pub fn app_icon(app_id: &str, icon: &str) -> Option<Source> {
    (id(app_id) && named(icon)).then(|| {
        let address = format!("https://cdn.discordapp.com/app-icons/{app_id}/{icon}.png");
        Source::Icon(address.into())
    })
}

/// Faces up to this wide share one small picture, so a list opens with those the sidebar and
/// the member list already have.
const SMALL_EDGE: f32 = 36.;

/// What [`media::get`](crate::media::get) loads for a face drawn `edge` logical pixels wide.
pub fn source(face: &str, edge: f32) -> Source {
    sized(face, if edge > SMALL_EDGE { 128 } else { 64 })
}

fn sized(face: &str, pixels: u32) -> Source {
    Source::Icon(format!("https://cdn.discordapp.com/{face}.png?size={pixels}").into())
}

/// The picture of a face from [`account`], [`member`] or [`server`], once it has loaded.
/// Until then, the other size if that is at hand.
pub fn picture(face: Option<&SharedString>, edge: f32, cx: &mut App) -> Option<Arc<RenderImage>> {
    let face = face?;
    media::get(&source(face, edge), cx).or_else(|| {
        let other = sized(face, if edge > SMALL_EDGE { 64 } else { 128 });
        match media::peek(&other, cx) {
            Remote::Ready(image) => Some(image),
            _ => None,
        }
    })
}

/// Whether a face with no picture yet is still loading, so an initial would only flash.
pub fn loading(face: Option<&SharedString>, edge: f32, cx: &mut App) -> bool {
    face.is_some_and(|face| media::awaited(&source(face, edge), cx))
}

/// A server's own emoji.
pub fn emoji(emoji: &CustomEmoji) -> Option<Source> {
    id(&emoji.id).then(|| Source::Icon(custom_url(emoji, 64).into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn a_face_uses_the_size_at_hand_and_waits_only_while_one_may_come(cx: &mut TestAppContext) {
        use crate::{
            messages::MediaServices,
            video::{Loaded, MediaLoader},
        };
        use gpui::Task;
        use std::{cell::RefCell, path::PathBuf, rc::Rc};
        /// Has the small pictures of account 1 only; the large ones never finish.
        #[derive(Default)]
        struct Fake(RefCell<Vec<String>>);
        impl MediaLoader for Fake {
            fn picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>> {
                self.0.borrow_mut().push(address.into());
                if address.ends_with("size=128") {
                    return cx.spawn(async |_| std::future::pending().await);
                }
                Task::ready(address.contains("/1/").then(|| Loaded {
                    image: crate::art::from_rgba(image::RgbaImage::new(8, 8)),
                    original: None,
                }))
            }
            fn has_room(&self) -> bool {
                true
            }
            fn file(&self, _: &str, _: &mut App) -> Task<Option<PathBuf>> {
                Task::ready(None)
            }
        }
        let fake = Rc::new(Fake::default());
        let (known, missing) = (account("1", "aa"), account("2", "bb"));
        cx.update(|cx| {
            MediaServices {
                loader: Some(fake.clone()),
                engine: None,
            }
            .install(cx);
            assert!(!loading(known.as_ref(), 34., cx), "not signed in");
            media::allow_icons(true, true, cx);
            // The sidebar asks first.
            assert!(picture(known.as_ref(), 16., cx).is_none());
            assert!(picture(missing.as_ref(), 16., cx).is_none());
            assert!(loading(known.as_ref(), 34., cx));
            assert!(!loading(None, 34., cx), "no picture was chosen");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(picture(known.as_ref(), 34., cx).is_some(), "friends list");
            assert_eq!(fake.0.borrow().len(), 2, "nothing fetched again");
            assert!(!loading(missing.as_ref(), 34., cx), "failed");
            assert!(picture(known.as_ref(), 72., cx).is_some(), "stands in");
            assert_eq!(fake.0.borrow().len(), 3, "the large one is on its way");
        });
    }

    #[test]
    fn only_plain_ids_and_hashes_make_an_address() {
        assert_eq!(account("12", "a_9f").as_deref(), Some("avatars/12/a_9f"));
        for (user, avatar) in [
            ("", "ab"),
            ("12", ""),
            ("1/2", "ab"),
            ("12", "../x"),
            ("12", "a?b"),
        ] {
            assert_eq!(account(user, avatar), None);
        }
        assert_eq!(server("7", "ff").as_deref(), Some("icons/7/ff"));
        assert_eq!(server("dm", "ff"), None);
        let mut person = Member {
            id: "12".into(),
            avatar: "aa".into(),
            guild_avatar: "bb".into(),
            ..Default::default()
        };
        assert_eq!(
            member(Some("7"), &person).as_deref(),
            Some("guilds/7/users/12/avatars/bb")
        );
        assert_eq!(member(None, &person).as_deref(), Some("avatars/12/aa"));
        person.guild_avatar = "".into();
        assert_eq!(member(Some("7"), &person).as_deref(), Some("avatars/12/aa"));
    }
}
