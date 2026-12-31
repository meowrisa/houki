//! Local rich presence aggregation, bounded application/asset lookup cache, and
//! invite-to-presence matching.

use aaacord_directory::presence::{Activity, PresenceStore};
use aaacord_net::api::{ResolvedActivity, RpcApplication, activity_payload};
use aaacord_net::rest::Session;
use aaacord_types::Id;
use aaacord_types::activity::{ActivityInvite, OwnActivity};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const MAX_SHARED: usize = 4;
const MAX_APPS: usize = 256;
const MAX_PROXIED: usize = 512;
pub const FAILURE_TTL: Duration = Duration::from_secs(10 * 60);

/// Origin of a locally reported activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    App(u64),
    Game,
    Music,
}

/// Combines activities from local RPC apps, game detection, and music playback into the
/// ordered list shared over the gateway.
#[derive(Clone, Debug, Default)]
pub struct RichPresence {
    apps: HashMap<u64, (u64, OwnActivity)>,
    game: Option<OwnActivity>,
    music: Option<OwnActivity>,
    seq: u64,
    cached: Vec<OwnActivity>,
}

impl RichPresence {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets or removes the activity for `source`. Returns `true` if the shared list changed.
    pub fn set(&mut self, source: Source, activity: Option<OwnActivity>) -> bool {
        match source {
            Source::App(id) => match activity {
                Some(act) => {
                    if self.apps.get(&id).is_some_and(|(_, cur)| *cur == act) {
                        return false;
                    }
                    self.seq = self.seq.saturating_add(1);
                    self.apps.insert(id, (self.seq, act));
                }
                None => {
                    if self.apps.remove(&id).is_none() {
                        return false;
                    }
                }
            },
            Source::Game => {
                if self.game == activity {
                    return false;
                }
                self.game = activity;
            }
            Source::Music => {
                if self.music == activity {
                    return false;
                }
                self.music = activity;
            }
        }
        self.recompute()
    }

    /// Clears all sources. Returns `true` if anything was shared.
    pub fn clear(&mut self) -> bool {
        self.apps.clear();
        self.game = None;
        self.music = None;
        self.recompute()
    }

    /// Drops sources for which `keep` returns `false`. Returns `true` if what is shared changed.
    pub fn clear_kind(&mut self, keep: impl Fn(Source) -> bool) -> bool {
        self.apps.retain(|&id, _| keep(Source::App(id)));
        if !keep(Source::Game) {
            self.game = None;
        }
        if !keep(Source::Music) {
            self.music = None;
        }
        self.recompute()
    }

    /// Activities to share: newest app first, then detected game, then music.
    /// A detected game is hidden if an app reports the same `app_id`. At most one entry
    /// per `app_id`, and at most four overall.
    pub fn shared(&self) -> Vec<OwnActivity> {
        self.cached.clone()
    }

    /// Looks up a shared activity by `app_id`, or the Spotify activity when `None`.
    pub fn find(&self, app_id: Option<&str>) -> Option<&OwnActivity> {
        match app_id {
            None => self.cached.iter().find(|a| a.is_spotify()),
            Some(id) => self.cached.iter().find(|a| a.app_id.as_deref() == Some(id)),
        }
    }

    fn recompute(&mut self) -> bool {
        let mut apps: Vec<(u64, &OwnActivity)> =
            self.apps.values().map(|(seq, act)| (*seq, act)).collect();
        apps.sort_by_key(|a| std::cmp::Reverse(a.0));

        let mut next = Vec::with_capacity(MAX_SHARED);
        let mut seen_apps: HashSet<Id> = HashSet::new();

        for (_, act) in apps {
            if let Some(app_id) = act.app_id.as_ref().filter(|id| !id.is_empty())
                && !seen_apps.insert(app_id.clone())
            {
                continue;
            }
            next.push(act.clone());
            if next.len() == MAX_SHARED {
                break;
            }
        }

        if next.len() < MAX_SHARED
            && let Some(game) = &self.game
        {
            let duplicate = game
                .app_id
                .as_ref()
                .filter(|id| !id.is_empty())
                .is_some_and(|id| !seen_apps.insert(id.clone()));
            if !duplicate {
                next.push(game.clone());
            }
        }

        if next.len() < MAX_SHARED
            && let Some(music) = &self.music
        {
            next.push(music.clone());
        }

        if next == self.cached {
            false
        } else {
            self.cached = next;
            true
        }
    }
}

#[derive(Clone, Debug)]
enum Entry<T> {
    Ready(T),
    Failed(Instant),
}

struct BoundedCache<K, V> {
    limit: usize,
    entries: HashMap<K, Entry<V>>,
    order: VecDeque<K>,
}

impl<K, V> BoundedCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
    V: Clone,
{
    fn new(limit: usize) -> Self {
        Self {
            limit,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &K, now: Instant) -> Option<Option<V>> {
        match self.entries.get(key)? {
            Entry::Ready(value) => Some(Some(value.clone())),
            Entry::Failed(at) if now.saturating_duration_since(*at) < FAILURE_TTL => Some(None),
            Entry::Failed(_) => None,
        }
    }

    fn insert(&mut self, key: K, value: Entry<V>) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.limit {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, value);
    }
}

struct DirectoryState {
    apps: BoundedCache<String, RpcApplication>,
    assets: BoundedCache<String, HashMap<String, String>>,
    proxied: BoundedCache<(String, String), String>,
}

impl Default for DirectoryState {
    fn default() -> Self {
        Self {
            apps: BoundedCache::new(MAX_APPS),
            assets: BoundedCache::new(MAX_APPS),
            proxied: BoundedCache::new(MAX_PROXIED),
        }
    }
}

/// Names, icons and pictures of applications, asked once per app and remembered
/// (failures for 10 minutes too, bounded size).
#[derive(Clone, Default)]
pub struct AppDirectory {
    state: Arc<Mutex<DirectoryState>>,
}

impl std::fmt::Debug for AppDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppDirectory").finish_non_exhaustive()
    }
}

enum ImageKind<'a> {
    None,
    Passthrough(&'a str),
    ExternalUrl(&'a str),
    AssetKey(&'a str),
}

fn classify_image(raw: &str) -> ImageKind<'_> {
    if raw.is_empty() {
        return ImageKind::None;
    }
    if raw.starts_with("spotify:") || raw.starts_with("mp:") {
        return ImageKind::Passthrough(raw);
    }
    if (1..=20).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit()) {
        return ImageKind::Passthrough(raw);
    }
    if raw.starts_with("https://") || raw.starts_with("http://") {
        return ImageKind::ExternalUrl(raw);
    }
    ImageKind::AssetKey(raw)
}

impl AppDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DirectoryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Cached lookup of an application's RPC metadata.
    pub async fn application(&self, session: &Session, app_id: &str) -> Option<RpcApplication> {
        self.application_at(session, app_id, Instant::now()).await
    }

    async fn application_at(
        &self,
        session: &Session,
        app_id: &str,
        now: Instant,
    ) -> Option<RpcApplication> {
        if let Some(cached) = self.lock().apps.get(&app_id.to_owned(), now) {
            return cached;
        }
        match session.rpc_application(app_id).await {
            Ok(info) => {
                self.lock()
                    .apps
                    .insert(app_id.to_owned(), Entry::Ready(info.clone()));
                Some(info)
            }
            Err(_) => {
                self.lock()
                    .apps
                    .insert(app_id.to_owned(), Entry::Failed(now));
                None
            }
        }
    }

    async fn assets_at(
        &self,
        session: &Session,
        app_id: &str,
        now: Instant,
    ) -> Option<HashMap<String, String>> {
        if let Some(cached) = self.lock().assets.get(&app_id.to_owned(), now) {
            return cached;
        }
        match session.application_assets(app_id).await {
            Ok(list) => {
                let map: HashMap<String, String> = list
                    .into_iter()
                    .map(|(name, id)| (name.to_ascii_lowercase(), id))
                    .collect();
                self.lock()
                    .assets
                    .insert(app_id.to_owned(), Entry::Ready(map.clone()));
                Some(map)
            }
            Err(_) => {
                self.lock()
                    .assets
                    .insert(app_id.to_owned(), Entry::Failed(now));
                None
            }
        }
    }

    async fn proxy_urls_at(
        &self,
        session: &Session,
        app_id: &str,
        urls: &[&str],
        now: Instant,
    ) -> HashMap<String, Option<String>> {
        let mut results = HashMap::new();
        let mut missing: Vec<&str> = Vec::new();
        {
            let guard = self.lock();
            for &url in urls {
                let key = (app_id.to_owned(), url.to_owned());
                if let Some(cached) = guard.proxied.get(&key, now) {
                    results.insert(url.to_owned(), cached);
                } else if !missing.contains(&url) {
                    missing.push(url);
                }
            }
        }
        if missing.is_empty() {
            return results;
        }
        let fetched = session.proxy_assets(app_id, &missing).await;
        let mut guard = self.lock();
        match fetched {
            Ok(pairs) => {
                let by_url: HashMap<String, String> = pairs.into_iter().collect();
                for url in missing {
                    let key = (app_id.to_owned(), url.to_owned());
                    if let Some(path) = by_url.get(url) {
                        let mp = format!("mp:{path}");
                        guard.proxied.insert(key, Entry::Ready(mp.clone()));
                        results.insert(url.to_owned(), Some(mp));
                    } else {
                        guard.proxied.insert(key, Entry::Failed(now));
                        results.insert(url.to_owned(), None);
                    }
                }
            }
            Err(_) => {
                for url in missing {
                    let key = (app_id.to_owned(), url.to_owned());
                    guard.proxied.insert(key, Entry::Failed(now));
                    results.insert(url.to_owned(), None);
                }
            }
        }
        results
    }

    /// Resolves application name and images for `own`, returning the wire activity payload,
    /// or `None` if no name can be found.
    pub async fn payload(
        &self,
        session: &Session,
        own: &OwnActivity,
        self_id: &str,
    ) -> Option<Value> {
        self.payload_at(session, own, self_id, Instant::now()).await
    }

    /// Same as [`Self::payload`] with an explicit clock for testing cache expiry.
    pub async fn payload_at(
        &self,
        session: &Session,
        own: &OwnActivity,
        self_id: &str,
        now: Instant,
    ) -> Option<Value> {
        if own.is_spotify() {
            let party_id = if !own.party_id.is_empty() {
                Some(own.party_id.to_string())
            } else if !self_id.is_empty() {
                Some(format!("spotify:{self_id}"))
            } else {
                None
            };
            let large_image = (!own.large_image.is_empty()).then(|| own.large_image.to_string());
            return Some(activity_payload(
                own,
                &ResolvedActivity {
                    name: "Spotify".to_owned(),
                    large_image,
                    small_image: None,
                    party_id,
                },
            ));
        }

        let app_id = own.app_id.as_deref().filter(|s| !s.is_empty());
        let name = if !own.name.is_empty() {
            own.name.to_string()
        } else {
            let app_id = app_id?;
            let info = self.application_at(session, app_id, now).await?;
            if info.name.is_empty() {
                return None;
            }
            info.name.to_string()
        };

        let large_kind = classify_image(&own.large_image);
        let small_kind = classify_image(&own.small_image);

        let needs_assets = matches!(large_kind, ImageKind::AssetKey(_))
            || matches!(small_kind, ImageKind::AssetKey(_));
        let assets = if needs_assets && let Some(app_id) = app_id {
            self.assets_at(session, app_id, now).await
        } else {
            None
        };

        let mut proxy_urls: Vec<&str> = Vec::new();
        if let ImageKind::ExternalUrl(url) = large_kind {
            proxy_urls.push(url);
        }
        if let ImageKind::ExternalUrl(url) = small_kind {
            proxy_urls.push(url);
        }
        let proxied = if !proxy_urls.is_empty()
            && let Some(app_id) = app_id
        {
            self.proxy_urls_at(session, app_id, &proxy_urls, now).await
        } else {
            HashMap::new()
        };

        let resolve_one = |kind: ImageKind<'_>| -> Option<String> {
            match kind {
                ImageKind::None => None,
                ImageKind::Passthrough(s) => Some(s.to_owned()),
                ImageKind::ExternalUrl(url) => proxied.get(url).cloned().flatten(),
                ImageKind::AssetKey(key) => assets
                    .as_ref()
                    .and_then(|map| map.get(&key.to_ascii_lowercase()))
                    .cloned(),
            }
        };

        let resolved = ResolvedActivity {
            name,
            large_image: resolve_one(large_kind),
            small_image: resolve_one(small_kind),
            party_id: None,
        };
        Some(activity_payload(own, &resolved))
    }
}

/// Chooses the inviter's current activity matching `invite`, or `None` if it has ended.
pub fn matching_activity<'a>(
    presences: &'a PresenceStore,
    inviter_id: &str,
    invite: &ActivityInvite,
) -> Option<&'a Activity> {
    if invite.party_id.is_empty() {
        return None;
    }
    let presence = presences.get(inviter_id)?;
    presence.activities.iter().find(|activity| {
        if activity.party_id != invite.party_id {
            return false;
        }
        match &invite.app_id {
            Some(app_id) => activity.application_id == *app_id,
            None => activity.application_id.is_empty(),
        }
    })
}
