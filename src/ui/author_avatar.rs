use gpui_kit::{
    App, EntityId, Global, IntoElement, RenderImage, RenderOnce, SharedString, Window,
    component::{Sizable, avatar::Avatar},
};
use gpui_pre_reqwest::{StatusCode, blocking::Client, header::ACCEPT, redirect::Policy};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

const SIZE: u32 = 64;
const MAX_SIDE: u32 = 512;
const MAX_BYTES: u64 = 256 * 1024;
const MAX_CACHED: usize = 512;
const MAX_IN_FLIGHT: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(3);
const GITHUB_CDN: &str = "avatars.githubusercontent.com";

#[derive(Clone, IntoElement)]
pub(super) struct AuthorAvatar {
    name: SharedString,
    source: Option<AvatarSource>,
}

impl AuthorAvatar {
    pub(super) fn new(name: impl Into<SharedString>, email: &str) -> Self {
        Self {
            name: name.into(),
            source: AvatarSource::from_email(email),
        }
    }
}

impl RenderOnce for AuthorAvatar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let avatar = Avatar::new().xsmall().name(self.name);
        match self
            .source
            .and_then(|source| avatar_image(source, window, cx))
        {
            Some(image) => avatar.src(image),
            None => avatar,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum AvatarSource {
    GitHubId(u64),
    GitHubLogin(SharedString),
    Gravatar([u8; 32]),
}

impl AvatarSource {
    fn from_email(email: &str) -> Option<Self> {
        let email = email.trim();
        if email.len() > 320 || email.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        let (local, host) = email.rsplit_once('@')?;
        if local.is_empty() || host.is_empty() || local.contains('@') {
            return None;
        }
        if host.eq_ignore_ascii_case("users.noreply.github.com") {
            if let Some((id, login)) = local.split_once('+') {
                if !github_login(login.strip_suffix("[bot]").unwrap_or(login)) {
                    return None;
                }
                let id = id.parse::<u64>().ok().filter(|id| *id != 0)?;
                return Some(Self::GitHubId(id));
            }
            return github_login(local)
                .then(|| Self::GitHubLogin(local.to_ascii_lowercase().into()));
        }
        Some(Self::Gravatar(
            Sha256::digest(email.to_lowercase().as_bytes()).into(),
        ))
    }

    fn url(&self) -> String {
        match self {
            Self::GitHubId(id) => format!("https://{GITHUB_CDN}/u/{id}?s={SIZE}"),
            Self::GitHubLogin(login) => format!("https://github.com/{login}.png?size={SIZE}"),
            Self::Gravatar(hash) => {
                let mut url = String::from("https://secure.gravatar.com/avatar/");
                for byte in hash {
                    write!(url, "{byte:02x}").expect("writing to a String cannot fail");
                }
                write!(url, "?d=404&s={SIZE}").expect("writing to a String cannot fail");
                url
            }
        }
    }
}

fn github_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && login
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Default)]
struct AvatarCache {
    entries: HashMap<AvatarSource, CacheEntry>,
    waiting_views: HashSet<EntityId>,
    in_flight: usize,
    clock: u64,
}

impl Global for AvatarCache {}

enum CacheEntry {
    Loading,
    Ready {
        image: Option<Arc<RenderImage>>,
        last_used: u64,
    },
}

fn avatar_image(source: AvatarSource, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let cache = cx.default_global::<AvatarCache>();
    cache.clock += 1;
    if let Some(CacheEntry::Ready { image, last_used }) = cache.entries.get_mut(&source) {
        *last_used = cache.clock;
        return image.clone();
    }
    cache.waiting_views.insert(window.current_view());
    // A newly visible row can try again when a slot opens, without queueing scrolled-away rows.
    if cache.in_flight >= MAX_IN_FLIGHT || cache.entries.contains_key(&source) {
        return None;
    }
    let evicted = if cache.entries.len() >= MAX_CACHED {
        let oldest = cache
            .entries
            .iter()
            .filter_map(|(source, entry)| match entry {
                CacheEntry::Ready { last_used, .. } => Some((last_used, source)),
                CacheEntry::Loading => None,
            })
            .min_by_key(|&(last_used, _)| last_used)
            .map(|(_, source)| source.clone());
        match oldest.and_then(|source| cache.entries.remove(&source)) {
            Some(CacheEntry::Ready { image, .. }) => image,
            _ => None,
        }
    } else {
        None
    };
    cache.in_flight += 1;
    cache.entries.insert(source.clone(), CacheEntry::Loading);
    if let Some(image) = evicted {
        cx.defer(move |cx| cx.drop_image(image, None));
    }
    // Blocking network waits must not occupy GPUI workers needed by local previews and Git.
    let (send, result) = async_channel::bounded(1);
    let requested = source.clone();
    let _ = std::thread::Builder::new()
        .name("patchfolio-avatar".into())
        .spawn(move || {
            let _ = send.try_send(fetch_avatar(&requested));
        });
    cx.spawn(async move |cx| {
        let image = result.recv().await.unwrap_or(None);
        cx.update(|cx| {
            let cache = cx.global_mut::<AvatarCache>();
            cache.in_flight -= 1;
            cache.entries.insert(
                source,
                CacheEntry::Ready {
                    image,
                    last_used: cache.clock,
                },
            );
            for view in std::mem::take(&mut cache.waiting_views) {
                cx.notify(view);
            }
        });
    })
    .detach();
    None
}

fn avatar_redirect(from: &[url::Url], to: &url::Url) -> bool {
    matches!(from, [from] if from.host_str() == Some("github.com"))
        && to.scheme() == "https"
        && to.host_str() == Some(GITHUB_CDN)
        && to.port().is_none()
        && to.username().is_empty()
        && to.password().is_none()
}

fn fetch_avatar(source: &AvatarSource) -> Option<Arc<RenderImage>> {
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent("Patchfolio")
                .https_only(true)
                .connect_timeout(Duration::from_secs(2))
                .timeout(TIMEOUT)
                .redirect(Policy::custom(|attempt| {
                    if avatar_redirect(attempt.previous(), attempt.url()) {
                        attempt.follow()
                    } else {
                        attempt.stop()
                    }
                }))
                .build()
                .ok()
        })
        .as_ref()?;
    let deadline = Instant::now() + TIMEOUT;
    let response = client
        .get(source.url())
        .header(ACCEPT, "image/png, image/jpeg, image/gif")
        .send()
        .ok()?;
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|n| n > MAX_BYTES)
    {
        return None;
    }
    let mut response = response.take(MAX_BYTES + 1);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let count = response.read(&mut chunk).ok()?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    decode_avatar(&bytes)
}

fn decode_avatar(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    use ::image::{ImageFormat, ImageReader, Limits};

    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format()?,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.into_rgba8();
    Some(super::preview::raster_render_image(rgba, SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_sources_use_only_validated_identifiers_and_hashed_emails() {
        let url = |email| AvatarSource::from_email(email).unwrap().url();
        assert_eq!(
            url("41898282+github-actions[bot]@users.noreply.github.com"),
            "https://avatars.githubusercontent.com/u/41898282?s=64"
        );
        assert_eq!(
            url("OctoCat@users.noreply.github.com"),
            "https://github.com/octocat.png?size=64"
        );
        assert_eq!(
            url(" MyEmailAddress@example.com "),
            "https://secure.gravatar.com/avatar/84059b07d4be67b806386c0aad8070a23f18836bbaae342275dc0a83414c32ee?d=404&s=64"
        );
        for invalid in [
            "",
            "foo",
            "../foo@users.noreply.github.com",
            "x+foo@users.noreply.github.com",
        ] {
            assert!(AvatarSource::from_email(invalid).is_none());
        }
    }

    #[test]
    fn avatar_redirects_only_from_legacy_github_to_its_cdn() {
        let legacy = [url::Url::parse("https://github.com/octocat.png").unwrap()];
        let cdn = url::Url::parse("https://avatars.githubusercontent.com/u/583231").unwrap();
        assert!(avatar_redirect(&legacy, &cdn));
        assert!(!avatar_redirect(std::slice::from_ref(&cdn), &cdn));
        for target in [
            "https://avatars.githubusercontent.com.example.org/u/583231",
            "http://avatars.githubusercontent.com/u/583231",
            "https://avatars.githubusercontent.com:8080/u/583231",
            "https://name@avatars.githubusercontent.com/u/583231",
        ] {
            assert!(!avatar_redirect(&legacy, &url::Url::parse(target).unwrap()));
        }
    }

    #[test]
    fn avatar_decoder_rejects_oversized_dimensions_and_invalid_images() {
        use ::image::{ImageFormat, RgbaImage};

        let png = |width| {
            let mut bytes = Cursor::new(Vec::new());
            RgbaImage::from_pixel(width, 1, ::image::Rgba([20, 40, 60, 80]))
                .write_to(&mut bytes, ImageFormat::Png)
                .unwrap();
            bytes.into_inner()
        };
        let avatar = decode_avatar(&png(SIZE * 2)).unwrap();
        assert_eq!(avatar.size(0).width.0, SIZE as i32);
        assert_eq!(&avatar.as_bytes(0).unwrap()[..4], &[60, 40, 20, 80]);
        assert!(decode_avatar(&png(MAX_SIDE + 1)).is_none());
        assert!(decode_avatar(b"<html>not an avatar</html>").is_none());
        assert!(decode_avatar(&vec![0; MAX_BYTES as usize + 1]).is_none());
    }
}
