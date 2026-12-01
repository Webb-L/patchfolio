mod support;

use patchfolio::git::{
    GitError, Progress,
    refs::{RefAction::*, RefState},
    repository::{RefreshQueue, Worktree, WriteError},
};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use support::GitFixture;

// Library Git calls inherit their process environment, as they do in the desktop app.
// Re-run this case with the fixture's empty HOME and config, including on parallel test runs.
fn isolated(case: &str) -> bool {
    if std::env::var_os("PATCHFOLIO_REMOTES_TEST").as_deref() == Some(OsStr::new(case)) {
        return true;
    }
    let f = GitFixture::new();
    if case == "failed_checkout_preserves_the_cloned_repository" {
        f.git(
            f.root(),
            ["config", "--global", "filter.q05.required", "true"],
        );
        f.git(
            f.root(),
            [
                "config",
                "--global",
                "filter.q05.smudge",
                "git rev-parse --verify refs/heads/absent-fixture-ref",
            ],
        );
    }
    let git = f.command(f.root());
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .current_dir(f.root())
        .env_clear()
        .envs(git.get_envs().map(|(k, v)| (k, v.unwrap())))
        .env("PATCHFOLIO_REMOTES_TEST", case)
        .args(["--exact", case, "--nocapture"]);
    assert!(child.status().unwrap().success());
    false
}

fn apply(tree: &Worktree, action: patchfolio::git::refs::RefAction) {
    RefState::read(tree)
        .unwrap()
        .apply(&action, &RefreshQueue::channel().0, |_| {})
        .unwrap();
}

fn branch(tree: &Worktree) -> String {
    RefState::read(tree)
        .unwrap()
        .current
        .branch
        .unwrap()
        .into_string()
        .unwrap()
}

fn head(f: &GitFixture, repo: &Path) -> Vec<u8> {
    f.git(repo, ["rev-parse", "HEAD"])
}

fn sync(action: &str) -> patchfolio::git::refs::RefAction {
    match action {
        "push" => Push {
            remote: "origin".into(),
            branch: "main".into(),
        },
        "pull" => Pull {
            remote: "origin".into(),
            branch: "main".into(),
        },
        _ => Fetch("origin".into()),
    }
}

#[test]
fn failed_checkout_preserves_the_cloned_repository() {
    if !isolated("failed_checkout_preserves_the_cloned_repository") {
        return;
    }
    let f = GitFixture::new();
    fs::write(f.repo.join(".gitattributes"), b"filtered filter=q05\n").unwrap();
    fs::write(f.repo.join("filtered"), b"original").unwrap();
    f.git(&f.repo, ["add", "--", ".gitattributes", "filtered"]);
    f.git(&f.repo, ["commit", "-m", "required checkout filter"]);
    let target = f.root().join("partial");
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let source = f.repo.canonicalize().unwrap();
    let relative = source.strip_prefix(cwd).unwrap();
    let error = Worktree::clone_from(relative.as_os_str(), &target, |_| {}).unwrap_err();
    assert!(matches!(error, GitError::Exit { .. }));
    let tree = Worktree::discover(&target).unwrap();
    assert_eq!(tree.root_path, target.canonicalize().unwrap());
    assert_eq!(head(&f, &target), head(&f, &f.repo));
    assert_eq!(f.git(&target, ["show", "HEAD:filtered"]), b"original");
    assert!(Worktree::clone_from(f.repo.as_os_str(), &target, |_| {}).is_err());
}

#[test]
fn bare_remote_round_trip_and_safe_branches() {
    if !isolated("bare_remote_round_trip_and_safe_branches") {
        return;
    }
    let f = GitFixture::new();
    let bare = f.root().join("bare 树 #%.git");
    f.git(
        f.root(),
        [
            OsStr::new("clone"),
            "--bare".as_ref(),
            "--".as_ref(),
            f.repo.as_os_str(),
            bare.as_os_str(),
        ],
    );
    let target = f.root().join("-empty 仓库 [x]");
    let empty = Worktree::init(&target).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let raw = f.root().join(if cfg!(target_os = "macos") {
            OsStr::new("-raw 树\n[*]")
        } else {
            OsStr::from_bytes(b"-raw \xff\n[*]")
        });
        assert_eq!(
            Worktree::init(&raw).unwrap().root_path,
            raw.canonicalize().unwrap()
        );
    }
    assert_eq!(empty.root_path, target.canonicalize().unwrap());
    assert!(RefState::read(&empty).unwrap().current.head.is_none());
    let initial = f.git(&target, ["symbolic-ref", "--short", "HEAD"]);
    apply(
        &empty,
        RenameBranch {
            name: String::from_utf8(initial).unwrap().trim_end().into(),
            new_name: "renamed-before-first-commit".into(),
        },
    );
    assert_eq!(branch(&empty), "refs/heads/renamed-before-first-commit");
    assert!(
        matches!(Worktree::init(&target), Err(GitError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert!(Worktree::clone_from(OsStr::new("ext::unused"), &target, |_| {}).is_err());

    // Use the file transport to exercise real pack transfer and stderr progress.
    let source = url::Url::from_file_path(&bare).unwrap();
    let mut events = Vec::<Progress>::new();
    let local = Worktree::clone_from(
        source.as_str().as_ref(),
        &f.root().join("-克隆 [0]"),
        |event| events.push(event),
    )
    .unwrap();
    assert!(!events.is_empty());
    assert_eq!(head(&f, &local.root_path), head(&f, &bare));
    let refs = RefState::read(&local).unwrap();
    assert_eq!(refs.remotes().collect::<Vec<_>>(), [OsStr::new("origin")]);
    apply(
        &local,
        CreateBranch {
            name: "topic/树".into(),
            start: "refs/remotes/origin/main".into(),
        },
    );
    apply(&local, SwitchBranch("topic/树".into()));
    assert_eq!(branch(&local), "refs/heads/topic/树");
    apply(
        &local,
        RenameBranch {
            name: "topic/树".into(),
            new_name: "renamed".into(),
        },
    );
    assert_eq!(branch(&local), "refs/heads/renamed");
    assert!(
        RefState::read(&local)
            .unwrap()
            .apply(
                &DeleteBranch("renamed".into()),
                &RefreshQueue::channel().0,
                |_| {}
            )
            .is_err()
    );
    apply(&local, SwitchBranch("main".into()));
    apply(&local, DeleteBranch("renamed".into()));
    apply(
        &local,
        AddRemote {
            name: "backup".into(),
            address: f.repo.as_os_str().into(),
        },
    );
    apply(
        &local,
        SetRemote {
            name: "backup".into(),
            address: bare.canonicalize().unwrap().into_os_string(),
        },
    );
    assert_eq!(
        f.git(&local.root_path, ["remote", "get-url", "backup"]),
        [
            dunce::simplified(&bare.canonicalize().unwrap())
                .as_os_str()
                .as_encoded_bytes(),
            b"\n"
        ]
        .concat()
    );
    apply(&local, RemoveRemote("backup".into()));
    assert_eq!(RefState::read(&local).unwrap().remotes().count(), 1);

    f.git(
        &f.repo,
        [
            OsStr::new("remote"),
            "add".as_ref(),
            "origin".as_ref(),
            bare.as_os_str(),
        ],
    );
    f.git(&f.repo, ["commit", "--allow-empty", "-m", "peer commit"]);
    apply(&Worktree::discover(&f.repo).unwrap(), sync("push"));
    let before = head(&f, &local.root_path);
    apply(&local, sync("fetch"));
    assert_eq!(head(&f, &local.root_path), before);
    assert_eq!(
        f.git(&local.root_path, ["rev-parse", "refs/remotes/origin/main"]),
        head(&f, &bare)
    );
    apply(&local, sync("pull"));
    assert_eq!(head(&f, &local.root_path), head(&f, &bare));

    let linked = Worktree::discover(&f.add_worktree("linked [x]")).unwrap();
    let selected = RefState::read(&linked).unwrap();
    f.git(&f.repo, ["remote", "set-url", "origin", "different-path"]);
    let (queue, wake) = RefreshQueue::channel();
    assert!(matches!(
        selected.apply(&sync("fetch"), &queue, |_| {}),
        Err(WriteError::Stale)
    ));
    wake.recv_timeout(Duration::from_secs(2)).unwrap();
    let refresh = queue.drain();
    assert!(
        refresh.worktrees.contains(&linked)
            && refresh.repositories.contains(&linked.common_git_dir)
    );
}

#[test]
fn divergent_push_and_partial_pull_refresh_real_state() {
    if !isolated("divergent_push_and_partial_pull_refresh_real_state") {
        return;
    }
    let f = GitFixture::new();
    f.git(f.root(), ["clone", "--bare", "--", "repo", "server.git"]);
    let bare = f.root().join("server.git");
    let destination = f.root().canonicalize().unwrap().join("local");
    let local = Worktree::clone_from(
        bare.canonicalize().unwrap().as_os_str(),
        &destination,
        |_| {},
    )
    .unwrap();
    f.git(&local.root_path, ["config", "user.name", "Local"]);
    f.git(
        &local.root_path,
        ["config", "user.email", "local@example.invalid"],
    );
    f.git(&local.root_path, ["config", "pull.rebase", "false"]);
    f.git(&f.repo, ["remote", "add", "origin", "../server.git"]);
    for (path, content) in [(&local.root_path, "local"), (&f.repo, "peer")] {
        fs::write(path.join("conflict"), content).unwrap();
        f.git(path, ["add", "--", "conflict"]);
        f.git(path, ["commit", "-m", content]);
    }
    apply(&Worktree::discover(&f.repo).unwrap(), sync("push"));
    let before = head(&f, &local.root_path);
    let remote_head = head(&f, &bare);
    let (queue, _) = RefreshQueue::channel();
    let error = RefState::read(&local)
        .unwrap()
        .apply(&sync("push"), &queue, |_| {})
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("fetch first") || error.contains("non-fast-forward"),
        "{error}"
    );
    assert_eq!(head(&f, &bare), remote_head);
    assert!(
        RefState::read(&local)
            .unwrap()
            .apply(&sync("pull"), &queue, |_| {})
            .is_err()
    );
    assert_eq!(head(&f, &local.root_path), before);
    assert_eq!(
        f.git(&local.root_path, ["rev-parse", "refs/remotes/origin/main"]),
        remote_head
    );
    assert!(RefState::read(&local).unwrap().conflicts);
    assert!(queue.drain().worktrees.contains(&local));
    f.git(&local.root_path, ["merge", "--abort"]);
    assert!(!RefState::read(&local).unwrap().conflicts);
}

#[test]
fn local_http_authentication_and_permission_errors_are_safe_to_retry() {
    if !isolated("local_http_authentication_and_permission_errors_are_safe_to_retry") {
        return;
    }
    let f = GitFixture::new();
    let tree = Worktree::discover(&f.repo).unwrap();
    let listen = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listen.set_nonblocking(true).unwrap();
    let port = listen.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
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
            request.read_line(&mut line).unwrap();
            let status = if line.contains("/denied/") {
                "403 Forbidden"
            } else {
                "401 Unauthorized"
            };
            loop {
                line.clear();
                if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let _ = write!(
                client,
                "HTTP/1.1 {status}\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    let source = format!("http://fixture-user:fixture-password@127.0.0.1:{port}/private-marker");
    let path = f.root().join("retry target");
    let error = Worktree::clone_from(source.as_ref(), &path, |_| {})
        .unwrap_err()
        .to_string();
    assert!(
        error.to_ascii_lowercase().contains("authentication failed"),
        "{error}"
    );
    for secret in [
        "fixture-user",
        "fixture-password",
        "private-marker",
        "127.0.0.1",
    ] {
        assert!(!error.contains(secret));
    }
    apply(
        &tree,
        AddRemote {
            name: "origin".into(),
            address: format!("{source}/denied/repo").into(),
        },
    );
    let (queue, _) = RefreshQueue::channel();
    let error = RefState::read(&tree)
        .unwrap()
        .apply(&sync("fetch"), &queue, |_| {})
        .unwrap_err()
        .to_string();
    assert!(error.contains("403"), "{error}");
    for secret in [
        "fixture-user",
        "fixture-password",
        "private-marker",
        "127.0.0.1",
    ] {
        assert!(!error.contains(secret));
    }
    assert!(queue.drain().repositories.contains(&tree.common_git_dir));
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    let local = Worktree::clone_from(f.repo.as_os_str(), &path, |_| {}).unwrap();
    apply(
        &tree,
        SetRemote {
            name: "origin".into(),
            address: local.root_path.into_os_string(),
        },
    );
    apply(&tree, sync("fetch"));
}
