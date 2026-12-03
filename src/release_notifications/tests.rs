use super::*;
use gpui_pre_reqwest::header::HeaderValue;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

fn version(value: &str) -> ReleaseVersion {
    ReleaseVersion::parse(value).unwrap()
}

fn page(json: &str, next: Option<u64>) -> ReleasePage {
    ReleasePage {
        entries: serde_json::from_str(json).unwrap(),
        next,
    }
}

#[test]
fn version_requires_three_canonical_ascii_components() {
    for invalid in [
        "0.1", "0.1.0.1", "v0.1.0", "0.1.00", "0.１.0", "0..0", "0.1.-1",
    ] {
        assert!(ReleaseVersion::parse(invalid).is_none(), "{invalid}");
    }
    assert!(version("0.1.10") > version("0.1.9"));
    assert!(version("1.0.0") > version("0.18446744073709551616.0"));
    assert!(version("0.18446744073709551617.0") > version("0.18446744073709551616.0"));
}

#[test]
fn validated_source_builds_official_urls() {
    let repo = ReleaseRepository::parse("Example-Org/Patchfolio.dev_1").unwrap();
    assert_eq!(
        repo.endpoint().unwrap().as_str(),
        "https://api.github.com/repos/Example-Org/Patchfolio.dev_1/releases"
    );
    assert_eq!(
        repo.releases_page().unwrap().as_str(),
        "https://github.com/Example-Org/Patchfolio.dev_1/releases"
    );
    assert_eq!(
        repo.release_url(&version("0.1.10")).unwrap().as_str(),
        "https://github.com/Example-Org/Patchfolio.dev_1/releases/tag/v0.1.10"
    );
    for invalid in [
        "",
        "owner/..",
        "owner/repo/extras",
        "owner/repo?x",
        "owner/r%2feo",
        "https://example.com/owner/repo",
    ] {
        assert!(check_repository(Some(invalid), "0.1.9").is_none());
    }
    assert!(check_repository(None, "0.1.9").is_none());
    assert!(check_repository(Some("org/application"), "0.1.9-alpha").is_none());
}

#[test]
fn largest_stable_version_can_be_on_a_later_page() {
    let mut pages = [
        page(
            r#"[
                {"tag_name":"v0.1.8","draft":false,"prerelease":false},
                {"tag_name":"v0.1.11","draft":true,"prerelease":false},
                {"tag_name":"v0.1.12","draft":false,"prerelease":true},
                {"tag_name":"v0.01.13","draft":false,"prerelease":false},
                {"tag_name":"0.1.14","draft":false,"prerelease":false}
            ]"#,
            Some(2),
        ),
        page(
            r#"[
                {"tag_name":"v0.1.10","draft":false,"prerelease":false},
                {"tag_name":"v0.1.9","draft":false,"prerelease":false}
            ]"#,
            None,
        ),
    ]
    .into_iter()
    .enumerate();
    let result = newest_release(
        &version("0.1.9"),
        Instant::now() + CHECK_TIMEOUT,
        |number, _| {
            let (index, page) = pages.next().unwrap();
            assert_eq!(number, index as u64 + 1);
            Ok(page)
        },
    );
    assert_eq!(result.unwrap(), Some(version("0.1.10")));
    assert!(pages.next().is_none());
}

#[test]
fn failed_page_discards_versions_seen_before_it() {
    let result = newest_release(
        &version("0.1.9"),
        Instant::now() + CHECK_TIMEOUT,
        |number, _| {
            if number == 1 {
                Ok(page(
                    r#"[{"tag_name":"v0.1.10","draft":false,"prerelease":false}]"#,
                    Some(2),
                ))
            } else {
                Err(io::ErrorKind::ConnectionRefused.into())
            }
        },
    );
    assert_eq!(
        result.err().unwrap().kind(),
        io::ErrorKind::ConnectionRefused
    );
}

#[test]
fn empty_list_and_versions_at_or_below_running_version_do_not_update() {
    for json in [
        "[]",
        r#"[
            {"tag_name":"v0.1.8","draft":false,"prerelease":false},
            {"tag_name":"v0.1.9","draft":false,"prerelease":false}
        ]"#,
    ] {
        let result = newest_release(&version("0.1.9"), Instant::now() + CHECK_TIMEOUT, |_, _| {
            Ok(page(json, None))
        });
        assert_eq!(result.unwrap(), None);
    }
}

#[test]
fn shared_deadline_stops_an_expired_check() {
    let result = newest_release(&version("0.1.9"), Instant::now(), |_, _| {
        panic!("expired checks must not fetch a page")
    });
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
}

#[test]
fn next_links_validate_the_origin_path_and_consecutive_page() {
    let endpoint = ReleaseRepository::parse("Example/Patchfolio")
        .unwrap()
        .endpoint()
        .unwrap();
    let mut headers = HeaderMap::new();
    assert_eq!(next_page(&headers, &endpoint, 1).unwrap(), None);
    headers.insert(LINK, HeaderValue::from_static(
        r#"<https://api.github.com/repositories/123/releases?per_page=100&page=2>; rel="next", <https://api.github.com/repositories/123/releases?per_page=100&page=3>; rel="last""#,
    ));
    assert_eq!(next_page(&headers, &endpoint, 1).unwrap(), Some(2));
    assert!(next_page(&headers, &endpoint, 2).is_err());
    for target in [
        "https://example.net/repositories/123/releases?page=2",
        "http://api.github.com/repositories/123/releases?page=2",
        "https://api.github.com/repos/Elsewhere/Patchfolio/releases?page=2",
        "https://api.github.com/repositories/123/releases?page=2&page=3",
        "https://api.github.com/repositories/123/releases?page=2&per_page=50",
        "https://api.github.com/repositories/123/releases",
    ] {
        headers.insert(
            LINK,
            HeaderValue::from_str(&format!(r#"<{target}>; rel="next""#)).unwrap(),
        );
        assert!(next_page(&headers, &endpoint, 1).is_err(), "{target}");
    }
    headers.insert(LINK, HeaderValue::from_static("malformed"));
    assert!(next_page(&headers, &endpoint, 1).is_err());
}

fn fetch_fixture(status: &str, body: &str) -> io::Result<ReleasePage> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Url::parse(&format!(
        "http://{}/releases",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let client = Client::builder()
        .user_agent("Patchfolio")
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .unwrap();
    thread::scope(|scope| {
        let response = scope.spawn(|| {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(CHECK_TIMEOUT)).unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&stream);
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(
                request.starts_with("GET /releases?per_page=100&page=1 HTTP/1.1\r\n"),
                "{request}"
            );
            let headers = request.to_ascii_lowercase();
            assert!(headers.contains("accept: application/vnd.github+json\r\n"));
            assert!(headers.contains("user-agent: patchfolio\r\n"));
            assert!(!headers.contains("authorization:"));
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let result = fetch_page(&client, &endpoint, 1, CHECK_TIMEOUT);
        response.join().unwrap();
        result
    })
}

#[test]
fn response_status_and_required_fields_are_checked() {
    assert!(fetch_fixture("200 OK", "[]").unwrap().entries.is_empty());
    assert!(fetch_fixture("200 OK", r#"[{"tag_name":"v0.1.10","draft":false}]"#).is_err());
    for status in [
        "302 Found",
        "403 Forbidden",
        "429 Too Many Requests",
        "503 Service Unavailable",
    ] {
        assert!(fetch_fixture(status, "[]").is_err(), "{status}");
    }
}
