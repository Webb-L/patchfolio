use gpui_pre_reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, HeaderMap, LINK},
    redirect::Policy,
};
use serde::Deserialize;
use std::{
    cmp::Ordering,
    io::{self, Read},
    time::{Duration, Instant},
};
use url::Url;

const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PAGE_BYTES: u64 = 16 * 1024 * 1024;
const RELEASES_PER_PAGE: &str = "100";
const RELEASE_REPOSITORY: Option<&str> = option_env!("PATCHFOLIO_RELEASE_REPOSITORY");

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseVersion(String);

impl ReleaseVersion {
    pub(crate) fn parse(version: &str) -> Option<Self> {
        let mut parts = version.split('.');
        for _ in 0..3 {
            let part = parts.next()?;
            if part.is_empty()
                || (part.len() > 1 && part.starts_with('0'))
                || !part.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
        }
        parts.next().is_none().then(|| Self(version.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl Ord for ReleaseVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        for (left, right) in self.0.split('.').zip(other.0.split('.')) {
            let order = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
            if order != Ordering::Equal {
                return order;
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for ReleaseVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) struct Release {
    pub(crate) version: ReleaseVersion,
    pub(crate) url: Url,
}

struct ReleaseRepository<'a>(&'a str);

impl<'a> ReleaseRepository<'a> {
    fn parse(source: &'a str) -> Option<Self> {
        let (owner, name) = source.split_once('/')?;
        let valid_segment = |segment: &str| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        };
        (valid_segment(owner) && valid_segment(name)).then_some(Self(source))
    }

    fn endpoint(&self) -> Result<Url, url::ParseError> {
        Url::parse(&format!("https://api.github.com/repos/{}/releases", self.0))
    }

    fn releases_page(&self) -> Result<Url, url::ParseError> {
        Url::parse(&format!("https://github.com/{}/releases", self.0))
    }

    fn release_url(&self, version: &ReleaseVersion) -> Result<Url, url::ParseError> {
        Url::parse(&format!(
            "https://github.com/{}/releases/tag/v{}",
            self.0,
            version.as_str()
        ))
    }
}

#[derive(Deserialize)]
struct ReleaseEntry {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

struct ReleasePage {
    entries: Vec<ReleaseEntry>,
    next: Option<u64>,
}

pub(crate) fn releases_page() -> Option<Url> {
    ReleaseRepository::parse(RELEASE_REPOSITORY?)?
        .releases_page()
        .ok()
}

pub(crate) fn check_for_update() -> Option<Release> {
    check_repository(RELEASE_REPOSITORY, env!("CARGO_PKG_VERSION"))
}

fn check_repository(source: Option<&str>, running_version: &str) -> Option<Release> {
    let repository = ReleaseRepository::parse(source?)?;
    let current = ReleaseVersion::parse(running_version)?;
    let endpoint = repository.endpoint().ok()?;
    let deadline = Instant::now() + CHECK_TIMEOUT;
    let client = Client::builder()
        .user_agent("Patchfolio")
        .https_only(true)
        .redirect(Policy::none())
        .build()
        .ok()?;
    let version = newest_release(&current, deadline, |page, timeout| {
        fetch_page(&client, &endpoint, page, timeout)
    })
    .ok()??;
    Some(Release {
        url: repository.release_url(&version).ok()?,
        version,
    })
}

fn newest_release(
    current: &ReleaseVersion,
    deadline: Instant,
    mut fetch: impl FnMut(u64, Duration) -> io::Result<ReleasePage>,
) -> io::Result<Option<ReleaseVersion>> {
    let mut newest = None;
    let mut page = 1;
    loop {
        let result = fetch(page, remaining_time(deadline)?)?;
        for entry in result.entries {
            if entry.draft || entry.prerelease {
                continue;
            }
            let Some(version) = entry
                .tag_name
                .strip_prefix('v')
                .and_then(ReleaseVersion::parse)
            else {
                continue;
            };
            if &version > current && newest.as_ref().is_none_or(|best| &version > best) {
                newest = Some(version);
            }
        }
        let Some(next) = result.next else {
            remaining_time(deadline)?;
            return Ok(newest);
        };
        page = next;
    }
}

fn remaining_time(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Release check timed out"))
}

fn fetch_page(
    client: &Client,
    endpoint: &Url,
    page: u64,
    timeout: Duration,
) -> io::Result<ReleasePage> {
    let response = client
        .get(endpoint.clone())
        .query(&[("per_page", RELEASES_PER_PAGE), ("page", &page.to_string())])
        .header(ACCEPT, "application/vnd.github+json")
        .timeout(timeout)
        .send()
        .map_err(io::Error::other)?;
    if response.status() != StatusCode::OK {
        return Err(io::Error::other(format!(
            "Release list returned {}",
            response.status()
        )));
    }
    let next = next_page(response.headers(), endpoint, page)?;
    let mut bytes = Vec::new();
    response.take(MAX_PAGE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Release list exceeded the response size limit",
        ));
    }
    Ok(ReleasePage {
        entries: serde_json::from_slice(&bytes)?,
        next,
    })
}

fn next_page(headers: &HeaderMap, endpoint: &Url, page: u64) -> io::Result<Option<u64>> {
    let invalid_link = || io::Error::new(io::ErrorKind::InvalidData, "Invalid release page link");
    let mut next = None;
    for header in headers.get_all(LINK) {
        for link in header.to_str().map_err(io::Error::other)?.split(',') {
            let (target, relation) = link.trim().split_once(';').ok_or_else(invalid_link)?;
            let target = target
                .trim()
                .strip_prefix('<')
                .and_then(|value| value.strip_suffix('>'))
                .ok_or_else(invalid_link)?;
            let relation = relation
                .trim()
                .strip_prefix("rel=\"")
                .and_then(|value| value.strip_suffix('"'))
                .filter(|value| !value.is_empty() && !value.contains('"'))
                .ok_or_else(invalid_link)?;
            if !relation
                .split_ascii_whitespace()
                .any(|value| value == "next")
            {
                continue;
            }
            let url = Url::parse(target).map_err(io::Error::other)?;
            let numeric_repository = url
                .path()
                .strip_prefix("/repositories/")
                .and_then(|path| path.strip_suffix("/releases"))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
            if next.is_some()
                || url.origin() != endpoint.origin()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || !(url.path().eq_ignore_ascii_case(endpoint.path()) || numeric_repository)
            {
                return Err(invalid_link());
            }
            let mut page_numbers = url
                .query_pairs()
                .filter_map(|(key, value)| (key == "page").then_some(value));
            let linked_page = page_numbers
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(invalid_link)?;
            if Some(linked_page) != page.checked_add(1)
                || page_numbers.next().is_some()
                || url
                    .query_pairs()
                    .any(|(key, value)| key == "per_page" && value != RELEASES_PER_PAGE)
            {
                return Err(invalid_link());
            }
            next = Some(linked_page);
        }
    }
    Ok(next)
}

#[cfg(test)]
mod tests;
