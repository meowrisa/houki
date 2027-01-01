//! Anonymous GitHub requests. No Discord transport, identity, cookies or credentials
//! are shared with GitHub. Never display reqwest errors (signed CDN URLs).
use super::{InstallKind, Result, UpdateError, verify::verify_checksum};
use aaacord_net::transport::{Body, Headers, HttpRequest, HttpResponse, Method};
use aaacord_session::{TransportGuard, TransportMode};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs, io::Write, path::Path, time::Duration};
use url::Url;

pub const REPO: &str = "meowrisa/houki";
pub const LATEST: &str = "https://api.github.com/repos/meowrisa/houki/releases/latest";
pub const RELEASES: &str = "https://github.com/meowrisa/houki/releases";
pub const CHECKSUMS: &str = "SHA256SUMS.txt";
const MAX_REDIRECTS: usize = 5;
const METADATA_LIMIT: usize = 512 * 1024;
const SUMS_LIMIT: usize = 64 * 1024;
const ASSET_LIMIT: usize = 256 * 1024 * 1024;
const UNSAFE_URL: UpdateError = UpdateError::Invalid("GitHub returned an unsafe update URL.");
const TOO_LARGE: UpdateError = UpdateError::Invalid("The GitHub response is too large.");
const INVALID_SUMS: UpdateError = UpdateError::Invalid("Invalid SHA256SUMS.txt.");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Update {
    pub version: Version,
    pub url: String,
    pub unavailable_reason: Option<&'static str>,
    pub download: Option<Download>,
}

#[derive(Clone)]
pub(crate) struct Download {
    pub name: String,
    url: String,
    sha256: String,
}

fn secure(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

fn initial_url(raw: &str, metadata: bool) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| UNSAFE_URL)?;
    let valid = if metadata {
        url.as_str() == LATEST
    } else {
        url.host_str() == Some("github.com")
            && url.path().starts_with("/meowrisa/houki/releases/download/")
    };
    if secure(&url) && valid {
        Ok(url)
    } else {
        Err(UNSAFE_URL)
    }
}

fn redirect(url: &Url, location: &str) -> Result<Url> {
    let next = url.join(location).map_err(|_| UNSAFE_URL)?;
    if secure(&next)
        && matches!(
            next.host_str(),
            Some(
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
    {
        Ok(next)
    } else {
        Err(UNSAFE_URL)
    }
}

enum Response {
    Bytes(HttpResponse),
    Stream(reqwest::Response),
}

impl Response {
    fn status(&self) -> u16 {
        match self {
            Self::Bytes(r) => r.status,
            Self::Stream(r) => r.status().as_u16(),
        }
    }

    fn location(&self) -> Option<&str> {
        match self {
            Self::Bytes(r) => r.headers.get("location"),
            Self::Stream(r) => r.headers().get("location")?.to_str().ok(),
        }
    }

    async fn consume(
        self,
        limit: usize,
        mut write: impl FnMut(&[u8], u64, Option<u64>) -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Bytes(r) => {
                if r.body.len() > limit {
                    return Err(TOO_LARGE);
                }
                let size = r.body.len() as u64;
                write(&r.body, size, Some(size))
            }
            Self::Stream(mut r) => {
                let total = r.content_length();
                if total.is_some_and(|n| n > limit as u64) {
                    return Err(TOO_LARGE);
                }
                let mut count = 0;
                while let Some(chunk) = r.chunk().await.map_err(|_| UpdateError::Network)? {
                    count += chunk.len() as u64;
                    if count > limit as u64 {
                        return Err(TOO_LARGE);
                    }
                    write(&chunk, count, total)?;
                }
                Ok(())
            }
        }
    }
}

fn online(guard: &TransportGuard) -> Result<()> {
    if guard.is_offline() {
        let _ = guard.resolve();
        return Err(UpdateError::Offline);
    }
    Ok(())
}

async fn request(
    guard: &TransportGuard,
    raw: &str,
    metadata: bool,
    limit: usize,
) -> Result<Response> {
    online(guard)?;
    let mut url = initial_url(raw, metadata)?;
    let mut headers = Headers::new();
    headers.add("User-Agent", concat!("houki/", env!("CARGO_PKG_VERSION")));
    headers.add("Accept", "application/vnd.github+json");
    headers.add("X-GitHub-Api-Version", "2022-11-28");
    let client = if matches!(guard.mode(), TransportMode::Live) {
        Some(
            reqwest::Client::builder()
                .tls_backend_native()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .referer(false)
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(60))
                .build()
                .map_err(|_| UpdateError::Network)?,
        )
    } else {
        None
    };
    for hop in 0..=MAX_REDIRECTS {
        let response = match guard.mode() {
            TransportMode::Offline => return Err(UpdateError::Offline),
            TransportMode::Injected(t) => Response::Bytes(
                t.http
                    .send(
                        HttpRequest {
                            method: Method::Get,
                            url: url.to_string(),
                            headers: headers.clone(),
                            body: Body::Empty,
                        },
                        limit,
                    )
                    .await
                    .map_err(|_| UpdateError::Network)?,
            ),
            TransportMode::Live => {
                let mut request = client.as_ref().expect("live client").get(url.clone());
                for (name, value) in headers.iter() {
                    request = request.header(name, value);
                }
                Response::Stream(request.send().await.map_err(|_| UpdateError::Network)?)
            }
        };
        match response.status() {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 if hop < MAX_REDIRECTS => {
                url = redirect(&url, response.location().ok_or(UNSAFE_URL)?)?;
            }
            301 | 302 | 303 | 307 | 308 => {
                return Err(UpdateError::Invalid("Too many GitHub redirects."));
            }
            _ => return Err(UpdateError::Network),
        }
    }
    unreachable!()
}

async fn bytes(guard: &TransportGuard, raw: &str, metadata: bool, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    request(guard, raw, metadata, limit)
        .await?
        .consume(limit, |chunk, _, _| {
            data.extend_from_slice(chunk);
            Ok(())
        })
        .await?;
    Ok(data)
}

pub(super) fn parse_sums(bytes: &[u8]) -> Result<HashMap<&str, String>> {
    let mut entries = HashMap::new();
    for line in std::str::from_utf8(bytes)
        .map_err(|_| INVALID_SUMS)?
        .lines()
        .map(str::trim)
    {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (hash, name) = line.split_once(char::is_whitespace).ok_or(INVALID_SUMS)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        let name = name.strip_prefix("./").unwrap_or(name);
        if name.is_empty() || hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(INVALID_SUMS);
        }
        if entries
            .insert(name, hash.to_ascii_lowercase())
            .is_some_and(|old| !old.eq_ignore_ascii_case(hash))
        {
            return Err(INVALID_SUMS);
        }
    }
    Ok(entries)
}

fn check_digest(asset: &Asset, expected: &str) -> Result<()> {
    if let Some(digest) = &asset.digest {
        verify_checksum(
            digest.strip_prefix("sha256:").ok_or(INVALID_SUMS)?,
            expected,
        )?;
    }
    Ok(())
}

pub(crate) async fn check(guard: &TransportGuard, kind: &InstallKind) -> Result<Option<Update>> {
    let data = bytes(guard, LATEST, true, METADATA_LIMIT).await?;
    let release: Release = serde_json::from_slice(&data)
        .map_err(|_| UpdateError::Invalid("Invalid GitHub release."))?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let tag = release
        .tag_name
        .strip_prefix(['v', 'V'])
        .unwrap_or(&release.tag_name);
    let version =
        Version::parse(tag).map_err(|_| UpdateError::Invalid("Invalid release version."))?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version");
    if !version.pre.is_empty() || !version.cmp_precedence(&current).is_gt() {
        return Ok(None);
    }
    let url = release
        .html_url
        .filter(|raw| {
            raw.starts_with("https://github.com/meowrisa/houki/releases/")
                && Url::parse(raw).is_ok_and(|url| {
                    secure(&url) && url.path().starts_with("/meowrisa/houki/releases/")
                })
        })
        .unwrap_or_else(|| RELEASES.to_owned());
    let mut update = Update {
        version,
        url,
        download: None,
        unavailable_reason: None,
    };
    if !kind.can_self_update() {
        update.unavailable_reason = Some(if kind.is_nix() {
            "Updates are managed by Nix."
        } else {
            "Update this installation manually."
        });
        return Ok(Some(update));
    }
    let find = |name: &str| release.assets.iter().find(|asset| asset.name == name);
    let Some(sums) = find(CHECKSUMS) else {
        update.unavailable_reason =
            Some("SHA256SUMS.txt is missing. This release can’t be verified.");
        return Ok(Some(update));
    };
    let Some(asset) = kind
        .preferred_asset_names(&update.version)
        .iter()
        .find_map(|name| find(name))
    else {
        update.unavailable_reason = Some("No download is available for this installation.");
        return Ok(Some(update));
    };
    initial_url(&asset.browser_download_url, false)?;
    let data = bytes(guard, &sums.browser_download_url, false, SUMS_LIMIT).await?;
    if sums.digest.is_some() {
        check_digest(sums, &format!("{:x}", Sha256::digest(&data)))?;
    }
    let entries = parse_sums(&data)?;
    let expected = entries
        .get(asset.name.as_str())
        .ok_or(UpdateError::Invalid(
            "No checksum for this download in SHA256SUMS.txt.",
        ))?;
    check_digest(asset, expected)?;
    update.download = Some(Download {
        name: asset.name.clone(),
        url: asset.browser_download_url.clone(),
        sha256: expected.clone(),
    });
    Ok(Some(update))
}

pub(super) async fn download(
    guard: &TransportGuard,
    asset: &Download,
    path: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<()> {
    let response = request(guard, &asset.url, false, ASSET_LIMIT).await?;
    let mut file = fs::File::create_new(path)?;
    let mut hash = Sha256::new();
    let result = response
        .consume(ASSET_LIMIT, |chunk, count, total| {
            file.write_all(chunk)?;
            hash.update(chunk);
            progress(count, total);
            Ok(())
        })
        .await
        .and_then(|()| {
            file.sync_all()?;
            verify_checksum(&format!("{:x}", hash.finalize()), &asset.sha256)
        });
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}
