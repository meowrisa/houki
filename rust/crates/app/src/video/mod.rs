//! Go Live, the capture picker, stream viewer, media player, image viewer and media
//! library views hosted by the shell.
//!
//! - [`CapturePicker`], [`GoLiveView`] and [`StreamViewer`] read the shared
//!   [`CallCenter`](crate::calls::CallCenter) and send `CallCmd`s. None captures, lists
//!   or plays anything itself.
//! - [`MediaPlayer`] drives an engine behind [`Playback`]; [`Lightbox`] and
//!   [`MediaLibrary`] show [`MediaItem`]s. Remote media comes only from a
//!   [`MediaLoader`].

mod common;
mod fetch;
mod golive;
mod library;
mod lightbox;
mod loader;
mod picker;
mod picture;
#[cfg(windows)]
mod playback;
mod player;
#[cfg(test)]
mod tests;
mod tiles;
mod viewer;

pub use common::{Names, UNAVAILABLE};
pub use fetch::{FetchLimits, RemoteMedia};
pub use golive::{GO_LIVE_MIN_SIZE, GO_LIVE_SIZE, GoLiveEvent, GoLiveView, STILL, go_live_title};
pub use library::{LibraryEntry, LibraryEvent, LibraryOptions, LibrarySection, MediaLibrary};
pub use lightbox::{Lightbox, LightboxEvent, LightboxOptions, LightboxState};
pub(crate) use loader::ServiceLoader;
pub use loader::{Loaded, Loader, Location, MediaItem, MediaLoader};
pub(crate) use loader::{decode, openable};
pub use picker::{
    CapturePicker, PICKER_MIN_SIZE, PICKER_SIZE, PICKER_TITLE, PickerEvent, PickerTab, THUMBNAIL,
};
pub use picture::PictureView;
#[cfg(windows)]
pub use playback::playback_engine;
pub use player::{
    Changed, Engine, MediaPlayer, OpenOptions, Playback, PlaybackStatus, PlayerEvent, PlayerSetup,
    gif_autoplays,
};
pub use tiles::Tile;
pub use viewer::{
    AWAKE, Look, PLACEMENTS, StreamViewer, VIEWER_MIN_SIZE, VIEWER_SIZE, ViewerEvent, ViewerState,
    viewer_title,
};
