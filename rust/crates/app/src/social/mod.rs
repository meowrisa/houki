//! Friends tab, notifications/activity & bookmarks panel, bottom-left self profile
//! popover, and other-user profile popout.
//!
//! All views are driven by plain view-model structs and emit typed events wired
//! cleanly into `Shell`, `Store`, and `aaacord-session`.

pub mod emoji_text;
pub mod friends;
pub mod model;
pub mod notifications;
pub mod profile;
pub mod self_profile;

#[cfg(test)]
mod tests;

pub use friends::{FriendsEvent, FriendsView};
pub use model::{
    AVAILABILITY_CHOICES, ActivityTiming, FriendEntry, FriendsModel, FriendsTab, MutualServer,
    NotificationEntry, NotificationKind, NotificationPrefs, NotificationsModel, NotificationsTab,
    ProfileBadge, ProfileModel, ProfileRole, SelfProfileModel, activity_header, activity_time,
    activity_timing, availability_label, clock, flag_badges, normalize_custom_status,
    user_status_to_presence, validate_friend_username, validate_quick_message,
};
pub use notifications::{NotificationPrefKey, NotificationsEvent, NotificationsView};
pub use profile::{ProfileEvent, ProfileView};
pub use self_profile::{SelfProfileEvent, SelfProfileView, self_profile_popover};
