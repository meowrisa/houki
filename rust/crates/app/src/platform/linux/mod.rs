//! Linux desktop integration. Everything here is a pure protocol client: nothing links a
//! library the system might not have, and a missing service turns a feature off.

#[cfg(test)]
mod bus_tests;
pub mod hotkeys;
pub mod idle;
pub mod locale;
pub mod notify;
pub mod toplevels;
pub mod tray;
pub mod wayland;
pub mod window;
pub mod x11;

use std::time::Duration;

/// How long any one D-Bus call may take.
const BUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether there is a session bus to try.
fn has_session_bus() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|address| !address.is_empty())
        || std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|dir| std::path::Path::new(&dir).join("bus").exists())
}

async fn session_bus() -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::session()?
        .method_timeout(BUS_TIMEOUT)
        .build()
        .await
}

/// The app's icon at each of `edges` pixels, straight from the bundled artwork.
fn app_icons(edges: &[u32]) -> Vec<image::RgbaImage> {
    let art = image::load_from_memory(include_bytes!("../../../assets/houki.png"));
    let Ok(art) = art else { return Vec::new() };
    edges
        .iter()
        .map(|&edge| {
            art.resize_exact(edge, edge, image::imageops::FilterType::Triangle)
                .into_rgba8()
        })
        .collect()
}
