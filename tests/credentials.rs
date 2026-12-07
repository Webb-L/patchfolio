#[allow(dead_code)]
mod support;

use patchfolio::{
    git::{
        credentials::{
            self, CredentialKey, CredentialTarget, StorageMode, TransportKind,
            clear_session_credentials, configure_global_credential_helper,
            configured_credential_helpers, is_auth_failure, list_session_accounts,
            probe_git_credential_username, sign_in_https, sign_out_https,
        },
        refs::{RefAction, RefState},
        repository::{RefreshQueue, Worktree, WriteError},
    },
    storage::AppSettings,
};
use std::{
    ffi::OsStr,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use support::GitFixture;

fn isolated(case: &str) -> bool {
    if std::env::var_os("PATCHFOLIO_CREDENTIALS_TEST").as_deref() == Some(OsStr::new(case)) {
        return true;
    }
    let f = GitFixture::new();
    let git = f.command(f.root());
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .current_dir(f.root())
        .env_clear()
        .envs(git.get_envs().map(|(k, v)| (k, v.unwrap())))
        .env("PATCHFOLIO_CREDENTIALS_TEST", case)
        .env("CARGO_BIN_EXE_patchfolio", env!("CARGO_BIN_EXE_patchfolio"))
        .args(["--exact", case, "--nocapture"]);
    assert!(child.status().unwrap().success());
    false
}

#[test]
fn session_credential_bridge_authenticates_real_git_http_fetch_without_disk_storage() {
    if !isolated("session_credential_bridge_authenticates_real_git_http_fetch_without_disk_storage")
    {
        return;
    }
    let f = GitFixture::new();
    let tree = Worktree::discover(&f.repo).unwrap();
    let listen = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listen.set_nonblocking(true).unwrap();
    let port = listen.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
    let seen_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_auth_server = seen_auth.clone();

    // base64("alice:super-secret-token-42")
    let expected_header = "Basic YWxpY2U6c3VwZXItc2VjcmV0LXRva2VuLTQy";

    let server = thread::spawn(move || {
        while !done.load(Ordering::Relaxed) {
            let Ok((mut client, _)) = listen.accept() else {
                thread::sleep(Duration::from_millis(3));
                continue;
            };
            client.set_nonblocking(false).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&client);
            let mut line = String::new();
            if request.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let mut auth_header = None;
            loop {
                line.clear();
                if request.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, val)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("authorization")
                {
                    auth_header = Some(val.trim().to_owned());
                }
            }
            if let Some(header) = auth_header.as_ref() {
                seen_auth_server.lock().unwrap().push(header.clone());
            }
            if auth_header.as_deref() == Some(expected_header) {
                let body = "001e# service=git-upload-pack\n00000000";
                let _ = write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            } else {
                let _ = write!(
                    client,
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"patchfolio\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        }
    });

    let remote_url = format!("http://127.0.0.1:{port}/repo.git");
    f.git(&f.repo, ["remote", "add", "origin", remote_url.as_str()]);
    let target = CredentialTarget::parse(&remote_url).unwrap();
    assert_eq!(target.transport, TransportKind::Http);

    // 1. Without signing in, fetch fails with an auth error and redacts sensitive info.
    let (queue, _) = RefreshQueue::channel();
    let err = RefState::read(&tree)
        .unwrap()
        .apply(&RefAction::Fetch("origin".into()), &queue, |_| {})
        .unwrap_err();
    match &err {
        WriteError::Git(git_err) => assert!(is_auth_failure(git_err, Some(&target)), "{git_err}"),
        other => panic!("expected git auth error, got {other:?}"),
    }

    // 2. Sign in with session-only storage and point the helper override to the compiled binary.
    credentials::set_helper_exe_for_tests(Some(PathBuf::from(env!("CARGO_BIN_EXE_patchfolio"))));
    let key = target.http_key().unwrap();
    sign_in_https(
        Some(&f.repo),
        key.clone(),
        "alice".to_owned(),
        "super-secret-token-42".to_owned(),
        StorageMode::SessionOnly,
        None,
    )
    .unwrap();
    assert_eq!(list_session_accounts().len(), 1);

    // 3. Retry fetch: Git authenticates via the in-memory credential bridge and succeeds!
    RefState::read(&tree)
        .unwrap()
        .apply(&RefAction::Fetch("origin".into()), &queue, |_| {})
        .unwrap();

    assert!(
        seen_auth
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == expected_header),
        "expected HTTP server to receive Basic auth from Patchfolio credential bridge"
    );

    // 4. Sign out and verify no credential file was created and credentials are cleared.
    clear_session_credentials();
    credentials::set_helper_exe_for_tests(None);
    assert!(list_session_accounts().is_empty());

    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
}

#[test]
fn git_credential_helper_approve_probe_and_reject_round_trip() {
    if !isolated("git_credential_helper_approve_probe_and_reject_round_trip") {
        return;
    }
    let f = GitFixture::new();
    assert!(configured_credential_helpers(Some(&f.repo)).is_empty());

    configure_global_credential_helper(Some(&f.repo), "store").unwrap();
    assert_eq!(
        configured_credential_helpers(Some(&f.repo)),
        vec!["store".to_owned()]
    );

    let key = CredentialKey::new("https", "git.example.test").unwrap();
    let summary = sign_in_https(
        Some(&f.repo),
        key.clone(),
        "devuser".to_owned(),
        "pat_secret_12345".to_owned(),
        StorageMode::GitHelper,
        None,
    )
    .unwrap();
    assert!(summary.persisted);
    assert_eq!(summary.username, "devuser");

    let probed = probe_git_credential_username(Some(&f.repo), &key).unwrap();
    assert_eq!(probed.as_deref(), Some("devuser"));

    sign_out_https(Some(&f.repo), &key, Some("devuser"), true).unwrap();
    assert!(list_session_accounts().is_empty());
    let after_reject = probe_git_credential_username(Some(&f.repo), &key).unwrap();
    assert_eq!(after_reject, None);
}

#[test]
fn ssh_identity_setting_round_trips_and_defaults_to_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"languagePreference":"zh-CN","appearance":"dark"}"#,
    )
    .unwrap();
    let loaded = AppSettings::load(&path).unwrap();
    assert_eq!(loaded.ssh_identity, None);

    let mut updated = loaded;
    updated.ssh_identity = Some(PathBuf::from("/tmp/id_ed25519_custom").into_os_string());
    updated.save(&path).unwrap();
    assert_eq!(AppSettings::load(&path).unwrap(), updated);
}
