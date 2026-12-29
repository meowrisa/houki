//! Turns Discord payloads and message text into plain data for the UI.
//!
//! Everything here is pure: no I/O, no clock, no network, no UI. Time and time
//! zones are arguments. All string offsets are UTF-8 byte offsets on `char`
//! boundaries.
//!
//! | Module | Contents |
//! | --- | --- |
//! | [`parse`] | Message payloads, partial updates, reactions, system text, embeds, components, stickers |
//! | [`markdown`] | Message text to a block and inline AST |
//! | [`plain`] | Previews, copy text and size labels |
//! | [`emoji`] | Segmentation, Twemoji artwork, the picker catalog and custom emoji tokens |
//! | [`times`] | Discord timestamp styles, relative text and row time labels |
//! | [`links`] | Web link safety, media host allowlist, Discord links, invites and GIF links |
//! | [`search`] | The local message filter language |
//! | [`compose`] | `allowed_mentions` and composer completion |

pub mod compose;
pub mod emoji;
pub mod links;
pub mod markdown;
pub mod parse;
pub mod plain;
pub mod search;
pub mod times;

mod scan;
mod text;
