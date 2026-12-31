//! Linux MPRIS integration for Spotify desktop over the session D-Bus.

use super::{
    MusicError, RawMprisMetadata, Track, TrackFilter, drifted_past_threshold, is_spotify_bus_name,
    parse_track_id, track_from_mpris, unix_now_ms,
};
use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use zbus::export::futures_core::Stream;
use zbus::message::Type as MessageType;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

const DBUS_DEST: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_IFACE: &str = "org.freedesktop.DBus";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";

const DEBOUNCE: Duration = Duration::from_millis(120);
const PLAY_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Watch {
    stop_tx: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn start(
        changed: impl Fn(Option<Track>) + Send + Sync + 'static,
    ) -> Result<Self, MusicError> {
        Self::start_with_address(None, changed)
    }

    pub(crate) fn start_with_address(
        address: Option<String>,
        changed: impl Fn(Option<Track>) + Send + Sync + 'static,
    ) -> Result<Self, MusicError> {
        let (stop_tx, stop_rx) = oneshot::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), MusicError>>(1);

        let handle = thread::Builder::new()
            .name("houki-music-watch".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(MusicError::Unavailable(e.to_string())));
                        return;
                    }
                };
                rt.block_on(run_watch(address, ready_tx, stop_rx, changed));
            })
            .map_err(|e| MusicError::Unavailable(e.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_tx: Some(stop_tx),
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(MusicError::Unavailable(
                    "watcher exited before ready".into(),
                ))
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(super) fn play(track_id: &str, position_ms: i64) -> Result<(), MusicError> {
    play_with_address(None, track_id, position_ms)
}

pub(super) fn pause() -> Result<(), MusicError> {
    pause_with_address(None)
}

pub(crate) fn play_with_address(
    address: Option<&str>,
    track_id: &str,
    position_ms: i64,
) -> Result<(), MusicError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| MusicError::Unavailable(e.to_string()))?;
    rt.block_on(play_async(address, track_id, position_ms))
}

pub(crate) fn pause_with_address(address: Option<&str>) -> Result<(), MusicError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| MusicError::Unavailable(e.to_string()))?;
    rt.block_on(pause_async(address))
}

async fn connect(address: Option<&str>) -> Result<Connection, MusicError> {
    match address {
        Some(addr) => zbus::connection::Builder::address(addr)
            .build()
            .await
            .map_err(|e| MusicError::Unavailable(e.to_string())),
        None => Connection::session()
            .await
            .map_err(|e| MusicError::Unavailable(e.to_string())),
    }
}

async fn next_msg(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn find_spotify_bus(conn: &Connection) -> Result<Option<(String, String)>, MusicError> {
    let reply = conn
        .call_method(
            Some(DBUS_DEST),
            DBUS_PATH,
            Some(DBUS_IFACE),
            "ListNames",
            &(),
        )
        .await
        .map_err(|e| MusicError::Failed(e.to_string()))?;
    let names: Vec<String> = reply
        .body()
        .deserialize()
        .map_err(|e| MusicError::Failed(e.to_string()))?;

    let Some(bus_name) = names.into_iter().find(|n| is_spotify_bus_name(n)) else {
        return Ok(None);
    };
    let owner = get_name_owner(conn, &bus_name).await?;
    Ok(owner.map(|o| (bus_name, o)))
}

async fn get_name_owner(conn: &Connection, name: &str) -> Result<Option<String>, MusicError> {
    match conn
        .call_method(
            Some(DBUS_DEST),
            DBUS_PATH,
            Some(DBUS_IFACE),
            "GetNameOwner",
            &(name,),
        )
        .await
    {
        Ok(reply) => {
            let owner: String = reply
                .body()
                .deserialize()
                .map_err(|e| MusicError::Failed(e.to_string()))?;
            Ok(Some(owner))
        }
        Err(_) => Ok(None),
    }
}

async fn fetch_player_state(conn: &Connection, dest: &str) -> Option<(Option<Track>, String)> {
    let reply = conn
        .call_method(
            Some(dest),
            MPRIS_PATH,
            Some(PROPS_IFACE),
            "GetAll",
            &(PLAYER_IFACE,),
        )
        .await
        .ok()?;
    let props: HashMap<String, OwnedVariant> = reply.body().deserialize().ok()?;

    let status = props
        .get("PlaybackStatus")
        .and_then(|v| variant_as_string(v))
        .unwrap_or_default();

    let meta = props
        .get("Metadata")
        .map(|v| decode_metadata_variant(v))
        .unwrap_or_default();

    let pos_us = match props.get("Position").and_then(|v| variant_as_i64(v)) {
        Some(p) => p,
        None => fetch_position_us(conn, dest).await.unwrap_or(0),
    };

    let track = track_from_mpris(&meta, &status, pos_us, unix_now_ms());
    Some((track, meta.track_id))
}

async fn fetch_position_us(conn: &Connection, dest: &str) -> Option<i64> {
    let reply = conn
        .call_method(
            Some(dest),
            MPRIS_PATH,
            Some(PROPS_IFACE),
            "Get",
            &(PLAYER_IFACE, "Position"),
        )
        .await
        .ok()?;
    let val: OwnedVariant = reply.body().deserialize().ok()?;
    variant_as_i64(&val)
}

fn unwrap_variant<'a>(mut v: &'a Variant<'a>) -> &'a Variant<'a> {
    while let Variant::Variant(inner) = v {
        v = inner;
    }
    v
}

fn variant_as_string(v: &Variant<'_>) -> Option<String> {
    match unwrap_variant(v) {
        Variant::Str(s) => Some(s.to_string()),
        Variant::ObjectPath(p) => Some(p.to_string()),
        _ => None,
    }
}

fn variant_as_i64(v: &Variant<'_>) -> Option<i64> {
    match unwrap_variant(v) {
        Variant::I64(n) => Some(*n),
        Variant::U64(n) => i64::try_from(*n).ok(),
        Variant::I32(n) => Some(i64::from(*n)),
        Variant::U32(n) => Some(i64::from(*n)),
        _ => None,
    }
}

fn variant_as_string_list(v: &Variant<'_>) -> Vec<String> {
    match unwrap_variant(v) {
        Variant::Array(arr) => arr
            .iter()
            .filter_map(|item| match unwrap_variant(item) {
                Variant::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .collect(),
        Variant::Str(s) => vec![s.to_string()],
        _ => Vec::new(),
    }
}

fn decode_metadata_variant(v: &Variant<'_>) -> RawMprisMetadata {
    let mut out = RawMprisMetadata::default();
    let Variant::Dict(dict) = unwrap_variant(v) else {
        return out;
    };
    for (k, val) in dict.iter() {
        let Variant::Str(key) = unwrap_variant(k) else {
            continue;
        };
        match key.as_str() {
            "mpris:trackid" => {
                if let Some(s) = variant_as_string(val) {
                    out.track_id = s;
                }
            }
            "xesam:title" => {
                if let Some(s) = variant_as_string(val) {
                    out.title = s;
                }
            }
            "xesam:artist" => {
                out.artists = variant_as_string_list(val);
            }
            "xesam:album" => {
                if let Some(s) = variant_as_string(val) {
                    out.album = s;
                }
            }
            "mpris:artUrl" => {
                if let Some(s) = variant_as_string(val) {
                    out.art_url = s;
                }
            }
            "mpris:length" => {
                if let Some(n) = variant_as_i64(val) {
                    out.length_us = n;
                }
            }
            _ => {}
        }
    }
    out
}

async fn run_watch(
    address: Option<String>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), MusicError>>,
    mut stop_rx: oneshot::Receiver<()>,
    changed: impl Fn(Option<Track>) + Send + Sync + 'static,
) {
    let conn = match connect(address.as_deref()).await {
        Ok(c) => c,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let name_rule = match MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(DBUS_IFACE)
        .member("NameOwnerChanged")
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };
    let props_rule = match MatchRule::builder()
        .msg_type(MessageType::Signal)
        .path(MPRIS_PATH)
        .interface(PROPS_IFACE)
        .member("PropertiesChanged")
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };
    let seek_rule = match MatchRule::builder()
        .msg_type(MessageType::Signal)
        .path(MPRIS_PATH)
        .interface(PLAYER_IFACE)
        .member("Seeked")
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };

    let mut name_stream = match MessageStream::for_match_rule(name_rule, &conn, None).await {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };
    let mut props_stream = match MessageStream::for_match_rule(props_rule, &conn, None).await {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };
    let mut seek_stream = match MessageStream::for_match_rule(seek_rule, &conn, None).await {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };

    let mut active: Option<(String, String)> = find_spotify_bus(&conn).await.ok().flatten();
    let mut filter = TrackFilter::default();

    let _ = ready_tx.send(Ok(()));

    if let Some((bus_name, _)) = &active
        && let Some((track, _)) = fetch_player_state(&conn, bus_name).await
        && let Some(emit) = filter.update(track)
    {
        changed(emit);
    }

    let debounce = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(debounce);
    let mut debounce_armed = false;

    loop {
        tokio::select! {
            biased;
            _ = &mut stop_rx => break,

            msg = next_msg(&mut name_stream) => {
                let Some(Ok(msg)) = msg else { break; };
                let Ok((name, _old_owner, new_owner)) = msg.body().deserialize::<(String, String, String)>() else {
                    continue;
                };
                if !is_spotify_bus_name(&name) {
                    continue;
                }
                if new_owner.is_empty() {
                    if active.as_ref().is_some_and(|(b, _)| b == &name) {
                        active = find_spotify_bus(&conn).await.ok().flatten();
                        if active.is_none() {
                            debounce_armed = false;
                            if let Some(emit) = filter.update(None) {
                                changed(emit);
                            }
                        } else {
                            debounce.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE);
                            debounce_armed = true;
                        }
                    }
                } else {
                    active = Some((name, new_owner));
                    debounce.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE);
                    debounce_armed = true;
                }
            }

            msg = next_msg(&mut props_stream) => {
                let Some(Ok(msg)) = msg else { break; };
                let sender = msg.header().sender().map(|s| s.as_str().to_string());
                if sender_matches(&active, sender.as_deref()) {
                    debounce.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE);
                    debounce_armed = true;
                }
            }

            msg = next_msg(&mut seek_stream) => {
                let Some(Ok(msg)) = msg else { break; };
                let sender = msg.header().sender().map(|s| s.as_str().to_string());
                if sender_matches(&active, sender.as_deref()) {
                    debounce.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE);
                    debounce_armed = true;
                }
            }

            () = &mut debounce, if debounce_armed => {
                debounce_armed = false;
                if let Some((bus_name, _)) = &active {
                    if let Some((track, _)) = fetch_player_state(&conn, bus_name).await {
                        if let Some(emit) = filter.update(track) {
                            changed(emit);
                        }
                    }
                }
            }
        }
    }
}

fn sender_matches(active: &Option<(String, String)>, sender: Option<&str>) -> bool {
    match (active, sender) {
        (Some((_, owner)), Some(s)) => owner == s,
        _ => false,
    }
}

async fn play_async(
    address: Option<&str>,
    track_id: &str,
    position_ms: i64,
) -> Result<(), MusicError> {
    let conn = connect(address).await?;
    let Some((bus_name, owner)) = find_spotify_bus(&conn).await? else {
        return Err(MusicError::NotRunning);
    };

    let props_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(owner.as_str())
        .path(MPRIS_PATH)
        .interface(PROPS_IFACE)
        .member("PropertiesChanged")
        .build()
        .map_err(|e| MusicError::Failed(e.to_string()))?;
    let mut props_stream = MessageStream::for_match_rule(props_rule, &conn, None)
        .await
        .map_err(|e| MusicError::Failed(e.to_string()))?;

    let started = Instant::now();
    let uri = format!("spotify:track:{track_id}");
    conn.call_method(
        Some(bus_name.as_str()),
        MPRIS_PATH,
        Some(PLAYER_IFACE),
        "OpenUri",
        &(uri.as_str(),),
    )
    .await
    .map_err(|e| MusicError::Failed(e.to_string()))?;

    let deadline = tokio::time::Instant::now() + PLAY_WAIT;
    let mut raw_track_path: Option<String> = None;

    if let Some((Some(track), raw_id)) = fetch_player_state(&conn, &bus_name).await
        && track.id.as_ref() == track_id
    {
        raw_track_path = Some(raw_id);
    }

    while raw_track_path.is_none() {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout_at(deadline, next_msg(&mut props_stream)).await {
            Ok(Some(Ok(_))) => {
                if let Some((Some(track), raw_id)) = fetch_player_state(&conn, &bus_name).await
                    && (track.id.as_ref() == track_id || parse_track_id(&raw_id) == track_id)
                {
                    raw_track_path = Some(raw_id);
                }
            }
            _ => break,
        }
    }

    let Some(raw_path) = raw_track_path else {
        return Ok(());
    };
    let Ok(obj_path) = OwnedObjectPath::try_from(raw_path.as_str()) else {
        return Ok(());
    };

    let target_ms = position_ms
        .max(0)
        .saturating_add(started.elapsed().as_millis() as i64);
    let current_ms = fetch_position_us(&conn, &bus_name)
        .await
        .map(|us| (us / 1_000).max(0))
        .unwrap_or(0);

    if drifted_past_threshold(current_ms, target_ms) {
        let _ = conn
            .call_method(
                Some(bus_name.as_str()),
                MPRIS_PATH,
                Some(PLAYER_IFACE),
                "SetPosition",
                &(&obj_path, target_ms.saturating_mul(1_000)),
            )
            .await;
    }

    Ok(())
}

async fn pause_async(address: Option<&str>) -> Result<(), MusicError> {
    let conn = connect(address).await?;
    let Some((bus_name, _)) = find_spotify_bus(&conn).await? else {
        return Err(MusicError::NotRunning);
    };
    conn.call_method(
        Some(bus_name.as_str()),
        MPRIS_PATH,
        Some(PLAYER_IFACE),
        "Pause",
        &(),
    )
    .await
    .map_err(|e| MusicError::Failed(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};

    struct PrivateBus {
        address: String,
        child: Child,
    }

    impl PrivateBus {
        fn start() -> Option<Self> {
            let mut child = Command::new("dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    "--address=unix:tmpdir=/tmp",
                    "--print-address=1",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let stdout = child.stdout.take()?;
            let mut reader = BufReader::new(stdout);
            let mut address = String::new();
            reader.read_line(&mut address).ok()?;
            let address = address.trim().to_string();
            if address.is_empty() {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Some(Self { address, child })
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[derive(Default)]
    struct FakeState {
        track_id: String,
        title: String,
        artist: String,
        album: String,
        art_url: String,
        length_us: i64,
        position_us: i64,
        status: String,
        paused_calls: usize,
        set_positions: Vec<i64>,
    }

    struct FakePlayer {
        state: Arc<Mutex<FakeState>>,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl FakePlayer {
        #[zbus(property)]
        fn playback_status(&self) -> String {
            self.state.lock().unwrap().status.clone()
        }

        #[zbus(property)]
        fn position(&self) -> i64 {
            self.state.lock().unwrap().position_us
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedVariant> {
            let s = self.state.lock().unwrap();
            let mut map = HashMap::new();
            if let Ok(v) = Variant::from(s.track_id.as_str()).try_to_owned() {
                map.insert("mpris:trackid".into(), v);
            }
            if let Ok(v) = Variant::from(s.title.as_str()).try_to_owned() {
                map.insert("xesam:title".into(), v);
            }
            if let Ok(v) = Variant::from(vec![s.artist.as_str()]).try_to_owned() {
                map.insert("xesam:artist".into(), v);
            }
            if let Ok(v) = Variant::from(s.album.as_str()).try_to_owned() {
                map.insert("xesam:album".into(), v);
            }
            if let Ok(v) = Variant::from(s.art_url.as_str()).try_to_owned() {
                map.insert("mpris:artUrl".into(), v);
            }
            if let Ok(v) = Variant::from(s.length_us).try_to_owned() {
                map.insert("mpris:length".into(), v);
            }
            map
        }

        async fn open_uri(
            &self,
            #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
            uri: &str,
        ) {
            if let Some(id) = uri.strip_prefix("spotify:track:") {
                {
                    let mut s = self.state.lock().unwrap();
                    s.track_id = format!("/com/spotify/track/{id}");
                    s.title = format!("Track {id}");
                    s.status = "Playing".into();
                    s.position_us = 0;
                }
                let _ = self.metadata_changed(&emitter).await;
                let _ = self.playback_status_changed(&emitter).await;
            }
        }

        fn set_position(&self, _track_id: OwnedObjectPath, position_us: i64) {
            let mut s = self.state.lock().unwrap();
            s.position_us = position_us;
            s.set_positions.push(position_us);
        }

        fn pause(&self) {
            let mut s = self.state.lock().unwrap();
            s.status = "Paused".into();
            s.paused_calls += 1;
        }
    }

    #[test]
    fn private_dbus_mpris_watch_play_and_pause() {
        let Some(bus) = PrivateBus::start() else {
            return;
        };

        // Not running yet -> NotRunning.
        assert_eq!(
            play_with_address(Some(&bus.address), "4cOdK2wGLETKBW3PvgPWqT", 10_000),
            Err(MusicError::NotRunning)
        );
        assert_eq!(
            pause_with_address(Some(&bus.address)),
            Err(MusicError::NotRunning)
        );

        let events = Arc::new(Mutex::new(Vec::<Option<Track>>::new()));
        let ev_cb = Arc::clone(&events);
        let watch = Watch::start_with_address(Some(bus.address.clone()), move |t| {
            ev_cb.lock().unwrap().push(t);
        })
        .unwrap();

        let state = Arc::new(Mutex::new(FakeState {
            track_id: "/com/spotify/track/1111111111111111111111".into(),
            title: "First Song".into(),
            artist: "Band".into(),
            album: "Record".into(),
            art_url: "https://i.scdn.co/image/abc123def456".into(),
            length_us: 180_000_000,
            position_us: 5_000_000,
            status: "Playing".into(),
            paused_calls: 0,
            set_positions: Vec::new(),
        }));

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let addr = bus.address.clone();
        let st_srv = Arc::clone(&state);
        let srv_conn = rt.block_on(async move {
            zbus::connection::Builder::address(addr.as_str())
                .name("org.mpris.MediaPlayer2.spotify")
                .serve_at(MPRIS_PATH, FakePlayer { state: st_srv })
                .build()
                .await
                .unwrap()
        });

        let wait_for = |pred: &dyn Fn(&[Option<Track>]) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if pred(&events.lock().unwrap()) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("timed out waiting for events: {:?}", events.lock().unwrap());
        };

        wait_for(&|ev| {
            ev.last()
                .and_then(|o| o.as_ref())
                .is_some_and(|t| t.id.as_ref() == "1111111111111111111111")
        });

        // Play another track at 30s -> should OpenUri and SetPosition.
        play_with_address(Some(&bus.address), "4cOdK2wGLETKBW3PvgPWqT", 30_000).unwrap();
        assert!(!state.lock().unwrap().set_positions.is_empty());
        assert!(state.lock().unwrap().set_positions[0] >= 30_000_000);

        wait_for(&|ev| {
            ev.last()
                .and_then(|o| o.as_ref())
                .is_some_and(|t| t.id.as_ref() == "4cOdK2wGLETKBW3PvgPWqT")
        });

        // Pause.
        pause_with_address(Some(&bus.address)).unwrap();
        assert_eq!(state.lock().unwrap().paused_calls, 1);

        // Close fake player -> None emitted.
        rt.block_on(async {
            let _ = srv_conn.close().await;
        });

        wait_for(&|ev| ev.last().is_some_and(Option::is_none));

        drop(watch);
        drop(rt);
    }
}
