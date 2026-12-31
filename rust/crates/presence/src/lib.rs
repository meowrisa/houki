//! What is running on this computer: games that report themselves over Discord's local
//! connection, known games, and the song that is playing. Never talks to Discord.
//!
//! | Module | Responsibility |
//! | --- | --- |
//! | [`rpc`] | Local pipe or socket that games and apps connect to |
//! | [`games`] | Running programs matched against Discord's list of games |
//! | [`music`] | Spotify on this computer: what plays, and playing along |

pub mod games;
pub mod music;
pub mod rpc;
