//! Houki presents itself as a Chrome browser client on Windows.
//! The same property object is sent as `X-Super-Properties` on REST and as `properties` in the
//! gateway Identify.
//!
//! Creating an [`Identity`] reads the OS locale and time zone and sends nothing. The two
//! unauthenticated probes ([`Identity::ensure_build_number`] and
//! [`Identity::ensure_fingerprint`]) run only when called.

use crate::transport::{Body, Headers, HttpRequest, HttpTransport, Method};
use aaacord_types::json::Json;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

pub const ORIGIN: &str = "https://discord.com";
pub const LOGIN_REFERER: &str = "https://discord.com/login";
pub const CHANNELS_REFERER: &str = "https://discord.com/channels/@me";
pub const CDN_REFERER: &str = "https://discord.com/";
pub const APP_REFERER: &str = "https://discord.com/app";
pub const CDN_ACCEPT: &str = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";
pub const DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8";
pub const JSON_ACCEPT: &str = "application/json";
pub const REST_ACCEPT: &str = "*/*";
pub const PRIORITY: &str = "u=1, i";
pub const EXPERIMENTS_URL: &str = "https://discord.com/api/v9/experiments";
pub const APP_URL: &str = "https://discord.com/app";

pub const FALLBACK_BUILD_NUMBER: u32 = 600_539;
pub const BROWSER_VERSION: &str = "158.0.0.0";
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36";
pub const SEC_CH_UA: &str =
    "\"Chromium\";v=\"158\", \"Not.A/Brand\";v=\"24\", \"Google Chrome\";v=\"158\"";

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// The browser property object, in the field order the C# client serializes it.
#[derive(Clone, Debug, Serialize)]
pub struct Properties {
    pub os: &'static str,
    pub browser: &'static str,
    pub device: &'static str,
    pub system_locale: String,
    pub has_client_mods: bool,
    pub browser_user_agent: &'static str,
    pub browser_version: &'static str,
    pub os_version: &'static str,
    pub referrer: &'static str,
    pub referring_domain: &'static str,
    pub referrer_current: &'static str,
    pub referring_domain_current: &'static str,
    pub release_channel: &'static str,
    pub client_build_number: u32,
    /// Always `null`.
    pub client_event_source: Option<()>,
    pub client_launch_id: String,
    pub launch_signature: String,
    pub client_app_state: &'static str,
}

/// One identity per process run; share it through [`Identity::shared`].
pub struct Identity {
    system_locale: String,
    system_timezone: String,
    accept_language: String,
    launch_id: String,
    launch_signature: String,
    focused: AtomicBool,
    build_number: AtomicU32,
    fingerprint: Mutex<String>,
    cached_super: Mutex<Option<(bool, u32, Arc<str>)>>,
    refresh: Mutex<Option<watch::Receiver<bool>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Identity {
    fn default() -> Self {
        Self::new()
    }
}

impl Identity {
    /// Reads the OS locale and time zone.
    pub fn new() -> Self {
        let locale = usable_locale(sys_locale::get_locale());
        let timezone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        Self::with_system(locale, timezone)
    }

    /// Same as [`Identity::new`] with the two OS values supplied.
    pub fn with_system(locale: String, timezone: String) -> Self {
        Self {
            accept_language: accept_language(&locale),
            system_locale: locale,
            system_timezone: timezone,
            launch_id: uuid::Uuid::new_v4().to_string(),
            launch_signature: launch_signature(),
            focused: AtomicBool::new(true),
            build_number: AtomicU32::new(FALLBACK_BUILD_NUMBER),
            fingerprint: Mutex::new(String::new()),
            cached_super: Mutex::new(None),
            refresh: Mutex::new(None),
        }
    }

    /// The process-wide identity.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<Identity>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Identity::new())).clone()
    }

    pub fn system_locale(&self) -> &str {
        &self.system_locale
    }

    pub fn system_timezone(&self) -> &str {
        &self.system_timezone
    }

    pub fn accept_language(&self) -> &str {
        &self.accept_language
    }

    pub fn focused(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }

    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
    }

    pub fn build_number(&self) -> u32 {
        self.build_number.load(Ordering::Relaxed)
    }

    pub fn set_build_number(&self, build: u32) {
        self.build_number.store(build, Ordering::Relaxed);
    }

    /// The fingerprint Discord issued, or empty. It is never made up.
    pub fn fingerprint(&self) -> String {
        lock(&self.fingerprint).clone()
    }

    /// Stores a fingerprint; an empty value is ignored.
    pub fn set_fingerprint(&self, value: &str) {
        if !value.is_empty() {
            value.clone_into(&mut lock(&self.fingerprint));
        }
    }

    pub fn reset_fingerprint(&self) {
        lock(&self.fingerprint).clear();
    }

    pub fn properties(&self) -> Properties {
        self.properties_for(self.focused(), self.build_number())
    }

    fn properties_for(&self, focused: bool, build: u32) -> Properties {
        Properties {
            os: "Windows",
            browser: "Chrome",
            device: "",
            system_locale: self.system_locale.clone(),
            has_client_mods: false,
            browser_user_agent: BROWSER_USER_AGENT,
            browser_version: BROWSER_VERSION,
            os_version: "10",
            referrer: "",
            referring_domain: "",
            referrer_current: "",
            referring_domain_current: "",
            release_channel: "stable",
            client_build_number: build,
            client_event_source: None,
            client_launch_id: self.launch_id.clone(),
            launch_signature: self.launch_signature.clone(),
            client_app_state: if focused { "focused" } else { "unfocused" },
        }
    }

    /// Base64 of [`Identity::properties`], cached until focus or build number changes.
    pub fn super_properties(&self) -> Arc<str> {
        let (focused, build) = (self.focused(), self.build_number());
        let mut cached = lock(&self.cached_super);
        if let Some((f, b, value)) = cached.as_ref()
            && (*f, *b) == (focused, build)
        {
            return value.clone();
        }
        let json = serde_json::to_vec(&self.properties_for(focused, build)).unwrap_or_default();
        let value: Arc<str> = STANDARD.encode(json).into();
        *cached = Some((focused, build, value.clone()));
        value
    }

    fn client_hints(&self, headers: &mut Headers) {
        headers.add("Sec-CH-UA", SEC_CH_UA);
        headers.add("Sec-CH-UA-Mobile", "?0");
        headers.add("Sec-CH-UA-Platform", "\"Windows\"");
    }

    fn fetch_metadata(headers: &mut Headers, dest: &str, mode: &str, site: &str) {
        headers.add("Sec-Fetch-Dest", dest);
        headers.add("Sec-Fetch-Mode", mode);
        headers.add("Sec-Fetch-Site", site);
    }

    /// Headers shared by REST and sign-in calls.
    pub fn browser_headers(&self) -> Headers {
        let mut h = Headers::new();
        h.add("User-Agent", BROWSER_USER_AGENT);
        self.client_hints(&mut h);
        h.add("Accept-Language", &self.accept_language);
        h.add("X-Debug-Options", "bugReporterEnabled");
        h.add("X-Discord-Locale", &self.system_locale);
        h.add("X-Discord-Timezone", &self.system_timezone);
        h
    }

    /// Signed-in REST calls. `Authorization` is added by the session.
    pub fn rest_headers(&self, non_get: bool) -> Headers {
        let mut h = self.browser_headers();
        h.add("Accept", REST_ACCEPT);
        h.add("Priority", PRIORITY);
        h.add("X-Super-Properties", &*self.super_properties());
        Self::fetch_metadata(&mut h, "empty", "cors", "same-origin");
        if non_get {
            h.add("Origin", ORIGIN);
            h.add("Referer", CHANNELS_REFERER);
        }
        let fingerprint = self.fingerprint();
        if !fingerprint.is_empty() {
            h.add("X-Fingerprint", fingerprint);
        }
        h
    }

    /// Sign-in calls. `None` sends the stored fingerprint, `Some("")` omits it.
    pub fn auth_headers(&self, fingerprint: Option<&str>) -> Headers {
        let mut h = self.browser_headers();
        h.add("X-Super-Properties", &*self.super_properties());
        h.add("Origin", ORIGIN);
        h.add("Referer", LOGIN_REFERER);
        Self::fetch_metadata(&mut h, "empty", "cors", "same-origin");
        h.add("Accept", JSON_ACCEPT);
        h.add("Priority", PRIORITY);
        let value = fingerprint.map_or_else(|| self.fingerprint(), str::to_owned);
        if !value.is_empty() {
            h.add("X-Fingerprint", value);
        }
        h
    }

    /// Unauthenticated image and media downloads.
    pub fn cdn_headers(&self) -> Headers {
        let mut h = Headers::new();
        h.add("User-Agent", BROWSER_USER_AGENT);
        h.add("Accept", CDN_ACCEPT);
        h.add("Accept-Language", &self.accept_language);
        h.add("Referer", CDN_REFERER);
        Self::fetch_metadata(&mut h, "image", "no-cors", "cross-site");
        self.client_hints(&mut h);
        h
    }

    fn document_headers(&self) -> Headers {
        let mut h = Headers::new();
        h.add("User-Agent", BROWSER_USER_AGENT);
        h.add("Accept", DOCUMENT_ACCEPT);
        h.add("Accept-Language", &self.accept_language);
        Self::fetch_metadata(&mut h, "document", "navigate", "none");
        h.add("Sec-Fetch-User", "?1");
        h.add("Upgrade-Insecure-Requests", "1");
        self.client_hints(&mut h);
        h
    }

    fn script_headers(&self) -> Headers {
        let mut h = Headers::new();
        h.add("User-Agent", BROWSER_USER_AGENT);
        h.add("Accept", REST_ACCEPT);
        h.add("Accept-Language", &self.accept_language);
        h.add("Referer", APP_REFERER);
        Self::fetch_metadata(&mut h, "script", "no-cors", "same-origin");
        self.client_hints(&mut h);
        h
    }

    /// WebSocket handshake headers for the gateway, voice and remote-auth sockets.
    pub fn socket_headers(&self) -> Headers {
        let mut h = Headers::new();
        h.add("User-Agent", BROWSER_USER_AGENT);
        h.add("Origin", ORIGIN);
        h.add("Accept-Language", &self.accept_language);
        h.add("Cache-Control", "no-cache");
        h.add("Pragma", "no-cache");
        self.client_hints(&mut h);
        h
    }

    /// Starts the unauthenticated build-number refresh unless one is already running. The
    /// returned receiver turns `true` (or closes) when it finishes. Needs a tokio runtime.
    pub fn start_build_refresh(
        self: &Arc<Self>,
        http: Arc<dyn HttpTransport>,
    ) -> watch::Receiver<bool> {
        let mut slot = lock(&self.refresh);
        if let Some(running) = slot.as_ref()
            && !*running.borrow()
            && running.has_changed().is_ok()
        {
            return running.clone();
        }
        let (done, receiver) = watch::channel(false);
        *slot = Some(receiver.clone());
        let identity = self.clone();
        tokio::spawn(async move {
            identity.read_build_number(&*http).await;
            let _ = done.send(true);
        });
        receiver
    }

    /// Waits for the whole refresh.
    pub async fn refresh_build_number(self: &Arc<Self>, http: Arc<dyn HttpTransport>) {
        let mut running = self.start_build_refresh(http);
        let _ = running.wait_for(|done| *done).await;
    }

    /// Waits at most `limit`; the refresh keeps running in the background after that.
    pub async fn ensure_build_number(
        self: &Arc<Self>,
        http: Arc<dyn HttpTransport>,
        limit: Duration,
    ) {
        let mut running = self.start_build_refresh(http);
        if limit > Duration::ZERO {
            let _ = tokio::time::timeout(limit, running.wait_for(|done| *done)).await;
        }
    }

    async fn read_build_number(&self, http: &dyn HttpTransport) {
        let work = async {
            let page = get_text(http, APP_URL.into(), self.document_headers()).await?;
            let mut build = parse_build_number(&page);
            if build.is_none()
                && let Some(script) = sentry_script(&page)
            {
                let source =
                    get_text(http, format!("{ORIGIN}{script}"), self.script_headers()).await?;
                build = parse_build_number(&source);
            }
            build
        };
        if let Ok(Some(build)) = tokio::time::timeout(PROBE_TIMEOUT, work).await {
            self.set_build_number(build);
        }
    }

    /// Reads Discord's issued fingerprint from `/experiments`. A failed probe is not cached,
    /// so the next call retries. Returns empty on failure.
    pub async fn ensure_fingerprint(&self, http: &dyn HttpTransport) -> String {
        let existing = self.fingerprint();
        if !existing.is_empty() {
            return existing;
        }
        let value = tokio::time::timeout(PROBE_TIMEOUT, self.probe_fingerprint(http))
            .await
            .unwrap_or_default();
        self.set_fingerprint(&value);
        value
    }

    /// One unauthenticated `/experiments` probe that does not touch the stored value.
    pub(crate) async fn probe_fingerprint(&self, http: &dyn HttpTransport) -> String {
        get_text(http, EXPERIMENTS_URL.into(), self.auth_headers(Some("")))
            .await
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .map(|json| json.str_("fingerprint").to_owned())
            .unwrap_or_default()
    }
}

async fn get_text(http: &dyn HttpTransport, url: String, headers: Headers) -> Option<String> {
    let request = HttpRequest {
        method: Method::Get,
        url,
        headers,
        body: Body::Empty,
    };
    let response = http.send(request, PROBE_MAX_BYTES).await.ok()?;
    response
        .is_success()
        .then(|| String::from_utf8_lossy(&response.body).into_owned())
}

fn usable_locale(found: Option<String>) -> String {
    found
        .map(|name| name.replace('_', "-"))
        .filter(|name| {
            !name.is_empty() && name != "C" && !name.to_ascii_lowercase().starts_with("iv-")
        })
        .filter(|name| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .unwrap_or_else(|| "en-US".into())
}

fn accept_language(locale: &str) -> String {
    let mut languages: Vec<&str> = Vec::new();
    for value in [
        locale,
        locale.split('-').next().unwrap_or(""),
        "en-US",
        "en",
    ] {
        if !value.is_empty() && value != "C" && !languages.contains(&value) {
            languages.push(value);
        }
    }
    let parts: Vec<String> = languages
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                (*l).to_owned()
            } else {
                format!("{l};q=0.{}", 10usize.saturating_sub(i).max(1))
            }
        })
        .collect();
    parts.join(",")
}

fn launch_signature() -> String {
    const MASK: [u8; 16] = [
        0xff, 0x7f, 0xef, 0xef, 0xf7, 0xef, 0xf7, 0xff, 0xdf, 0x7e, 0xff, 0xbf, 0xfe, 0xff, 0xf7,
        0xff,
    ];
    // `to_bytes_le` is the byte layout of .NET's `Guid.ToByteArray`.
    let mut bytes = uuid::Uuid::new_v4().to_bytes_le();
    for (byte, mask) in bytes.iter_mut().zip(MASK) {
        *byte &= mask;
    }
    uuid::Uuid::from_bytes_le(bytes).to_string()
}

static BUILD_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r#"(?i)buildNumber["']?\s*[:=]\s*["']?([0-9]{5,8})"#,
        r#"(?i)BUILD_NUMBER["']?\s*[:=]\s*["']?([0-9]{5,8})"#,
    ]
    .iter()
    .filter_map(|p| Regex::new(p).ok())
    .collect()
});
static SENTRY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"/assets/sentry[^"'\s<>]*?\.js"#).ok());

/// The web build number embedded in the app page or its sentry script.
pub fn parse_build_number(page: &str) -> Option<u32> {
    BUILD_PATTERNS.iter().find_map(|pattern| {
        let value: u32 = pattern.captures(page)?.get(1)?.as_str().parse().ok()?;
        (100_000..10_000_000).contains(&value).then_some(value)
    })
}

pub fn sentry_script(page: &str) -> Option<&str> {
    Some(SENTRY.as_ref()?.find(page)?.as_str())
}

#[cfg(test)]
mod tests;
