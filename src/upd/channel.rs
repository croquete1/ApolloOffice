//! Independently configured update sources, isolated from the dashboard's
//! general-purpose HTTP client. Never log temporary GitHub download URLs.
use super::distribution;
use reqwest::{header, Client, StatusCode, Url};
use std::path::PathBuf;
use std::time::Duration;

const LATEST: &str = "https://github.com/croquete1/ApolloOffice/releases/latest/download";
const TAGGED: &str = "https://github.com/croquete1/ApolloOffice/releases/download/fork-v";
const CONTENT: &str = "/github-production-release-asset/1449932956/";

enum Source {
    Directory(PathBuf),
    Https(String),
}

pub(super) struct Channel {
    source: Source,
    pub(super) key: String,
    tag: Option<String>,
}

fn signing_key(key: Option<&str>) -> Result<String, String> {
    let key = key
        .filter(|s| s.len() == 64)
        .ok_or("Missing or invalid APOLLO_OFFICE_UPDATE_PUBKEY")?;
    let decoded: [u8; 32] = hex::decode(key)
        .map_err(|_| "Invalid fork signing key")?
        .try_into()
        .map_err(|_| "Invalid fork signing key")?;
    super::verification_key(&decoded)?;
    Ok(key.to_ascii_lowercase())
}

pub(super) fn key() -> Result<String, String> {
    signing_key(std::env::var("APOLLO_OFFICE_UPDATE_PUBKEY").ok().as_deref())
}

fn tag(base: &str) -> Option<&str> {
    let version = base.strip_prefix(TAGGED)?;
    let v = semver::Version::parse(version).ok()?;
    (v.pre.is_empty() && v.build.is_empty() && version.len() <= 20).then_some(version)
}

pub(super) fn trusted_channel_inputs(
    url: Option<&str>,
    key: Option<&str>,
) -> Result<(String, String), String> {
    let url = url
        .filter(|u| !u.is_empty())
        .ok_or("No trusted fork update source configured (APOLLO_OFFICE_UPDATE_URL)")?;
    let base = url.strip_suffix('/').unwrap_or(url);
    let parsed = Url::parse(url).map_err(|_| "Invalid fork update URL")?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || url.len() > 2048
        || url.contains(['\\', '%', '@'])
        || parsed.path().contains("//")
        || parsed.as_str().trim_end_matches('/') != base
        || (parsed.host_str() == Some("github.com") && base != LATEST && tag(base).is_none())
    {
        return Err("Invalid HTTPS update source".into());
    }
    Ok((base.to_owned(), signing_key(key)?))
}

fn environment(name: &str) -> Result<Option<String>, String> {
    std::env::var_os(name)
        .map(|v| {
            v.into_string()
                .map_err(|_| "invalid release configuration".to_string())
        })
        .transpose()
}

pub(super) fn channel() -> Result<Channel, String> {
    Channel::new(
        environment("APOLLO_OFFICE_UPDATE_DIR")?,
        environment("APOLLO_OFFICE_UPDATE_URL")?,
        key()?,
    )
}

impl Channel {
    fn new(dir: Option<String>, url: Option<String>, key: String) -> Result<Self, String> {
        let (source, tag) = match (dir, url) {
            (Some(path), None) => {
                let dir = PathBuf::from(path);
                distribution::directory(&dir)?;
                (Source::Directory(dir), None)
            }
            (None, url) => {
                let (base, _) = trusted_channel_inputs(url.as_deref(), Some(&key))?;
                let tag = tag(&base).map(str::to_owned);
                (Source::Https(base), tag)
            }
            _ => return Err("Only one update source may be configured".into()),
        };
        Ok(Self { source, key, tag })
    }

    pub(super) fn id(&self) -> String {
        match &self.source {
            Source::Directory(path) => {
                super::channel_id(&format!("dir:{}", path.display()), &self.key)
            }
            Source::Https(base) => super::channel_id(base, &self.key),
        }
    }

    pub(super) fn offline(&self) -> bool {
        matches!(self.source, Source::Directory(_))
    }

    pub(super) fn inventory(&self) -> Result<(), String> {
        if let Source::Directory(dir) = &self.source {
            distribution::inventory(dir, true)?;
        }
        Ok(())
    }

    pub(super) fn bind(&self, version: &str) -> Result<(), String> {
        if self.tag.as_deref().is_none_or(|t| t == version) {
            Ok(())
        } else {
            Err("GitHub release version mismatch".into())
        }
    }

    pub(super) async fn get(&mut self, name: &str, limit: usize) -> Result<Vec<u8>, String> {
        match &self.source {
            Source::Directory(dir) => distribution::read(dir, name, limit),
            Source::Https(base) => {
                let client = Client::builder()
                    .https_only(true)
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .timeout(Duration::from_secs(300))
                    .connect_timeout(Duration::from_secs(15))
                    .user_agent(concat!("ApolloOffice/", env!("CARGO_PKG_VERSION")))
                    .build()
                    .map_err(|_| "update transport unavailable")?;
                let mut url = format!("{base}/{name}");
                for hop in 0..=2 {
                    let mut r = client
                        .get(&url)
                        .send()
                        .await
                        .map_err(|_| "update request failed")?;
                    if r.status() == StatusCode::FOUND && hop < 2 {
                        let mut locations = r.headers().get_all(header::LOCATION).iter();
                        let location = locations
                            .next()
                            .and_then(|v| v.to_str().ok())
                            .filter(|_| locations.next().is_none())
                            .ok_or("ambiguous release redirect")?;
                        url = redirect(&url, location, name, &mut self.tag)?;
                        continue;
                    }
                    if r.status() == StatusCode::NOT_FOUND {
                        return Err("no signed fork release published".into());
                    }
                    if r.status() != StatusCode::OK
                        || r.headers().contains_key(header::CONTENT_RANGE)
                        || r.headers().contains_key(header::CONTENT_ENCODING)
                        || (base == LATEST && self.tag.is_none())
                    {
                        return Err("unexpected release response".into());
                    }
                    let expected = r.content_length();
                    if expected.is_some_and(|size| size > limit as u64) {
                        return Err("update download exceeds size limit".into());
                    }
                    let mut bytes = Vec::new();
                    while let Some(chunk) =
                        r.chunk().await.map_err(|_| "incomplete release response")?
                    {
                        if chunk.len() > limit.saturating_sub(bytes.len()) {
                            return Err("update download exceeds size limit".into());
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    if bytes.is_empty() || expected.is_some_and(|size| size != bytes.len() as u64) {
                        return Err("incomplete release response".into());
                    }
                    return Ok(bytes);
                }
                Err("too many release redirects".into())
            }
        }
    }
}

fn redirect(
    current: &str,
    location: &str,
    name: &str,
    version: &mut Option<String>,
) -> Result<String, String> {
    let error = "untrusted release redirect";
    let tail = format!("/{name}");
    let from = current.strip_suffix(&tail).ok_or(error)?;
    let url = Url::parse(location).map_err(|_| error)?;
    if location.len() > 8192
        || location != url.as_str()
        || url.scheme() != "https"
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(error.into());
    }
    if from == LATEST {
        let selected = location.strip_suffix(&tail).and_then(tag).ok_or(error)?;
        if version.as_deref().is_some_and(|t| t != selected) {
            return Err(error.into());
        }
        *version = Some(selected.to_owned());
    } else {
        let selected = tag(from).ok_or(error)?;
        let object = url.path().strip_prefix(CONTENT).ok_or(error)?;
        if !matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        ) || !object
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || object.is_empty()
            || version.as_deref() != Some(selected)
            || url.query().is_none()
        {
            return Err(error.into());
        }
    }
    Ok(location.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_redirects_keep_the_exact_fork_asset_and_version() {
        let name = distribution::INDEX;
        let latest = format!("{LATEST}/{name}");
        let tagged = format!("{TAGGED}0.10.16/{name}");
        let asset = format!("https://release-assets.githubusercontent.com{CONTENT}abc-def?opaque");
        let mut v = None;
        assert!(redirect(&latest, &asset, name, &mut v).is_err());
        assert_eq!(redirect(&latest, &tagged, name, &mut v).unwrap(), tagged);
        assert_eq!(v.as_deref(), Some("0.10.16"));
        assert_eq!(redirect(&tagged, &asset, name, &mut v).unwrap(), asset);
        for bad in [
            tagged.replace("croquete1", "elsewhere"),
            tagged.replace(name, "extra"),
            tagged.replace("0.10.16", "0.10.17"),
            tagged.replace("/fork-", "/../fork-"),
            tagged.replace("https:", "http:"),
        ] {
            assert!(redirect(&latest, &bad, name, &mut v).is_err());
        }
        for bad in [
            asset.replace("1449932956", "1"),
            asset.replace(".com", ".com.evil.test"),
            asset.replace("https:", "http:"),
            asset.replace("https://", "https://user@"),
            asset.replace("abc-def", "a/b"),
            asset.replace("com/", "com:1234/"),
        ] {
            assert!(redirect(&tagged, &bad, name, &mut v).is_err());
        }
        assert!(redirect("https://updates.test/latest.json", &tagged, name, &mut v).is_err());
        assert!(redirect(&asset, &asset, name, &mut v).is_err());
    }
    #[test]
    fn ambiguous_sources_and_untrusted_keys_fail_closed() {
        use ed25519_dalek::SigningKey;
        let key = hex::encode(SigningKey::from_bytes(&[3; 32]).verifying_key().to_bytes());
        assert!(Channel::new(Some("".into()), Some(LATEST.into()), key.clone()).is_err());
        assert!(Channel::new(Some("relative".into()), None, key.clone()).is_err());
        assert!(trusted_channel_inputs(Some(LATEST), Some(&"0".repeat(64))).is_err());
        for url in [
            "https://github.com/other/ApolloOffice/releases/latest/download",
            "https://example.test/../a",
            "https://example.test/%2e",
            "https://@example.test/",
            "https://example.test/a//b",
            "https://example.test/\\b",
        ] {
            assert!(trusted_channel_inputs(Some(url), Some(&key)).is_err());
        }
        let github = Channel::new(None, Some(LATEST.to_owned()), key.clone()).unwrap();
        assert_eq!(github.id(), super::super::channel_id(LATEST, &key));
        let pinned = Channel::new(None, Some(format!("{TAGGED}0.10.16")), key).unwrap();
        assert!(pinned.bind("0.10.16").is_ok());
        assert!(pinned.bind("0.10.17").is_err());
    }
}
