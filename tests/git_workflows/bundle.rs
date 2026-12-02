use std::{ffi::OsStr, fs, io::Write, path::Path, process::Stdio, sync::atomic::AtomicBool};

use patchfolio::git::{
    GitError,
    bundle::{BundleError, BundleExport, BundleImport, export_refs},
    repository::{RefreshQueue, Worktree},
};

use crate::support::GitFixture;

fn git(fixture: &GitFixture, args: &[&str]) -> Vec<u8> {
    fixture.git(&fixture.repo, args)
}

fn export(fixture: &GitFixture, path: &Path, names: &[&str]) -> BundleExport {
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let refs = export_refs(&tree, &AtomicBool::default())
        .unwrap()
        .into_iter()
        .filter(|reference| names.iter().any(|name| reference.name == *name))
        .collect::<Vec<_>>();
    assert_eq!(refs.len(), names.len());
    BundleExport::capture(tree, refs, path).unwrap()
}

fn repo_state(fixture: &GitFixture) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        git(fixture, &["rev-parse", "HEAD"]),
        git(fixture, &["ls-files", "--stage"]),
        git(
            fixture,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname) %(symref)",
            ],
        ),
    )
}

#[test]
fn offline_bundle_round_trip_preserves_exact_branch_and_annotated_tag() {
    let source = GitFixture::new();
    fs::write(source.repo.join("version.txt"), b"source").unwrap();
    git(&source, &["add", "version.txt"]);
    git(&source, &["commit", "-m", "Source history"]);
    git(&source, &["tag", "-am", "Release", "v1"]);
    let receiver = GitFixture::new();
    fs::write(receiver.repo.join("local.txt"), b"index").unwrap();
    git(&receiver, &["add", "local.txt"]);
    let before = repo_state(&receiver);
    let file = source.root().join("离线 history.bundle");
    let (queue, _) = RefreshQueue::channel();
    let cancel = AtomicBool::default();
    export(&source, &file, &["refs/heads/main", "refs/tags/v1"])
        .write(&queue, &cancel)
        .unwrap();
    let listed = source.git(
        &source.repo,
        [
            OsStr::new("bundle"),
            "list-heads".as_ref(),
            file.as_os_str(),
        ],
    );
    let expected_main = git(&source, &["rev-parse", "refs/heads/main"]);
    let expected_tag = git(&source, &["rev-parse", "refs/tags/v1"]);
    for (object, name) in [
        (&expected_main, b"refs/heads/main".as_slice()),
        (&expected_tag, b"refs/tags/v1".as_slice()),
    ] {
        let head = [object.strip_suffix(b"\n").unwrap(), b" ", name].concat();
        assert!(listed.split(|byte| *byte == b'\n').any(|line| line == head));
    }
    assert_eq!(git(&receiver, &["remote"]), b"");

    let target = Worktree::discover(&receiver.repo).unwrap();
    let bundle = BundleImport::preflight(&target, &file, &cancel).unwrap();
    for (from, to, expected) in [
        ("refs/heads/main", "refs/heads/imported", expected_main),
        ("refs/tags/v1", "refs/tags/imported-v1", expected_tag),
    ] {
        bundle
            .import(from.as_ref(), to.as_ref(), &queue, &cancel)
            .unwrap();
        assert_eq!(git(&receiver, &["rev-parse", to]), expected);
    }
    assert_eq!(
        git(&receiver, &["cat-file", "-t", "refs/tags/imported-v1"]),
        b"tag\n"
    );
    assert_eq!(
        git(&receiver, &["show", "refs/heads/imported:version.txt"]),
        b"source"
    );
    let after = repo_state(&receiver);
    assert_eq!((&after.0, &after.1), (&before.0, &before.1));
    assert_eq!(
        git(&receiver, &["symbolic-ref", "HEAD"]),
        b"refs/heads/main\n"
    );
    let source_commit = "refs/heads/main".as_ref();
    assert!(matches!(
        bundle.import(source_commit, "refs/heads/main".as_ref(), &queue, &cancel),
        Err(BundleError::RefExists)
    ));
    for (name, destination) in [
        ("refs/heads/symbolic", "refs/heads/main"),
        ("refs/heads/dangling", "refs/heads/nonexistent"),
    ] {
        git(&receiver, &["symbolic-ref", name, destination]);
        let before = repo_state(&receiver);
        assert!(matches!(
            bundle.import(source_commit, name.as_ref(), &queue, &cancel),
            Err(BundleError::RefExists)
        ));
        assert_eq!(repo_state(&receiver), before);
        assert_eq!(
            git(&receiver, &["symbolic-ref", name]),
            [destination.as_bytes(), b"\n"].concat()
        );
    }
}

#[test]
fn bundle_prerequisites_are_checked_and_incremental_payload_imports_offline() {
    let source = GitFixture::new();
    let receiver = GitFixture::new();
    let path = source.root().join("delta.bundle");
    git(
        &source,
        &["commit", "--allow-empty", "-m", "Common prerequisite"],
    );
    let base = String::from_utf8(git(&source, &["rev-parse", "HEAD"])).unwrap();
    let base = base.trim();
    let (queue, _) = RefreshQueue::channel();
    let cancel = AtomicBool::default();
    let full_path = source.root().join("base.bundle");
    export(&source, &full_path, &["refs/heads/main"])
        .write(&queue, &cancel)
        .unwrap();
    git(
        &source,
        &["commit", "--allow-empty", "-m", "Incremental history"],
    );
    source.git(
        &source.repo,
        [
            OsStr::new("bundle"),
            "create".as_ref(),
            path.as_os_str(),
            "refs/heads/main".as_ref(),
            OsStr::new(&format!("^{base}")),
        ],
    );
    let tree = Worktree::discover(&receiver.repo).unwrap();
    let before = repo_state(&receiver);
    assert!(matches!(
        BundleImport::preflight(&tree, &path, &cancel),
        Err(BundleError::MissingPrerequisites(ids)) if ids == [base]
    ));
    assert_eq!(repo_state(&receiver), before);
    BundleImport::preflight(&tree, &full_path, &cancel)
        .unwrap()
        .import(
            "refs/heads/main".as_ref(),
            "refs/heads/base".as_ref(),
            &queue,
            &cancel,
        )
        .unwrap();
    BundleImport::preflight(&tree, &path, &cancel)
        .unwrap()
        .import(
            "refs/heads/main".as_ref(),
            "refs/heads/delta".as_ref(),
            &queue,
            &cancel,
        )
        .unwrap();
    assert_eq!(
        git(&receiver, &["rev-parse", "refs/heads/delta"]),
        git(&source, &["rev-parse", "HEAD"])
    );
    let after = repo_state(&receiver);
    assert_eq!((&after.0, &after.1), (&before.0, &before.1));
}

#[test]
fn bundle_rejects_changed_input_wrong_format_and_corrupt_payload_before_creating_a_ref() {
    let source = GitFixture::new();
    let receiver = GitFixture::new();
    git(
        &source,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "Object unique to the bundle",
        ],
    );
    let (queue, _) = RefreshQueue::channel();
    let cancel = AtomicBool::default();
    let full = source.root().join("full.bundle");
    export(&source, &full, &["refs/heads/main"])
        .write(&queue, &cancel)
        .unwrap();
    let tree = Worktree::discover(&receiver.repo).unwrap();
    let bundle = BundleImport::preflight(&tree, &full, &cancel).unwrap();
    let before = repo_state(&receiver);
    let bytes = fs::read(&full).unwrap();
    let renamed = source.root().join("displaced.bundle");
    fs::rename(&full, &renamed).unwrap();
    fs::write(&full, &bytes).unwrap();
    assert!(matches!(
        bundle.import(
            "refs/heads/main".as_ref(),
            "refs/heads/new".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::StaleFile)
    ));
    let same_file = BundleImport::preflight(&tree, &full, &cancel).unwrap();
    let mut changed = bytes.clone();
    *changed.last_mut().unwrap() ^= 1;
    let modified = full.metadata().unwrap().modified().unwrap();
    fs::write(&full, changed).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&full)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert!(matches!(
        same_file.import(
            "refs/heads/main".as_ref(),
            "refs/heads/new".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::StaleFile)
    ));
    let corrupt = source.root().join("truncated.bundle");
    fs::write(&corrupt, &bytes[..bytes.len() - 12]).unwrap();
    let bundle = BundleImport::preflight(&tree, &corrupt, &cancel).unwrap();
    assert!(matches!(
        bundle.import(
            "refs/heads/main".as_ref(),
            "refs/heads/new".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::Payload(_))
    ));
    assert_eq!(repo_state(&receiver), before);

    let sha256 = receiver.root().join("sha256");
    fs::create_dir(&sha256).unwrap();
    receiver.git(
        &sha256,
        [
            "init",
            "--template=",
            "--object-format=sha256",
            "-b",
            "main",
        ],
    );
    let sha256 = Worktree::discover(&sha256).unwrap();
    assert!(matches!(
        BundleImport::preflight(&sha256, &full, &cancel),
        Err(BundleError::UnsupportedFormat)
    ));
    assert_eq!(receiver.git(&sha256.root_path, ["for-each-ref"]), b"");
}

#[test]
fn bundle_export_keeps_existing_file_and_discards_cancelled_or_stale_exports() {
    let source = GitFixture::new();
    let (queue, _) = RefreshQueue::channel();
    let existing = source.root().join("existing.bundle");
    let pending = export(&source, &existing, &["refs/heads/main"]);
    fs::write(&existing, b"keep me").unwrap();
    assert!(matches!(
        pending.write(&queue, &AtomicBool::default()),
        Err(BundleError::OutputExists)
    ));
    assert_eq!(fs::read(&existing).unwrap(), b"keep me");
    let tree = Worktree::discover(&source.repo).unwrap();
    let refs = export_refs(&tree, &AtomicBool::default()).unwrap();
    assert!(matches!(
        BundleExport::capture(tree, refs, &existing),
        Err(BundleError::OutputExists)
    ));

    let cancelled = source.root().join("cancelled.bundle");
    let pending = export(&source, &cancelled, &["refs/heads/main"]);
    assert!(matches!(
        pending.write(&queue, &AtomicBool::new(true)),
        Err(BundleError::Git(GitError::Cancelled))
    ));
    assert!(!cancelled.exists());

    let stale = source.root().join("stale.bundle");
    let pending = export(&source, &stale, &["refs/heads/main"]);
    git(
        &source,
        &["commit", "--allow-empty", "-m", "Moved after selection"],
    );
    assert!(matches!(
        pending.write(&queue, &AtomicBool::default()),
        Err(BundleError::StaleRefs)
    ));
    assert!(!stale.exists());
}

#[test]
fn bundle_rejects_repositories_replaced_at_the_same_paths_after_confirmation() {
    let source = GitFixture::new();
    let receiver = GitFixture::new();
    let cancel = AtomicBool::default();
    let (queue, _) = RefreshQueue::channel();
    let complete = source.root().join("full.bundle");
    export(&source, &complete, &["refs/heads/main"])
        .write(&queue, &cancel)
        .unwrap();
    let pending_path = source.root().join("pending.bundle");
    let pending = export(&source, &pending_path, &["refs/heads/main"]);
    let receiver_tree = Worktree::discover(&receiver.repo).unwrap();
    let import = BundleImport::preflight(&receiver_tree, &complete, &cancel).unwrap();
    for fixture in [&source, &receiver] {
        let before = repo_state(fixture);
        let old = fixture.root().join("old-repo");
        let tree = Worktree::discover(&fixture.repo).unwrap();
        fs::rename(&fixture.repo, &old).unwrap();
        fixture.git(
            fixture.root(),
            [
                OsStr::new("clone"),
                OsStr::new("--local"),
                OsStr::new("--"),
                old.as_os_str(),
                fixture.repo.as_os_str(),
            ],
        );
        assert_eq!(Worktree::discover(&fixture.repo).unwrap(), tree);
        assert_eq!(repo_state(fixture).0, before.0);
    }
    assert!(matches!(
        pending.write(&queue, &cancel),
        Err(BundleError::StaleRepository)
    ));
    assert!(!pending_path.exists());
    let before = repo_state(&receiver);
    assert!(matches!(
        import.import(
            "refs/heads/main".as_ref(),
            "refs/heads/imported".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::StaleRepository)
    ));
    assert_eq!(repo_state(&receiver), before);
}

#[test]
fn bundle_does_not_populate_the_receiving_worktrees_unborn_head() {
    let source = GitFixture::new();
    let receiver = GitFixture::new();
    let path = source.root().join("full.bundle");
    let cancel = AtomicBool::default();
    let (queue, _) = RefreshQueue::channel();
    export(&source, &path, &["refs/heads/main"])
        .write(&queue, &cancel)
        .unwrap();
    let target = receiver.root().join("unborn");
    fs::create_dir(&target).unwrap();
    receiver.git(&target, ["init", "--template=", "-b", "unborn"]);
    let tree = Worktree::discover(&target).unwrap();
    let bundle = BundleImport::preflight(&tree, &path, &cancel).unwrap();
    assert!(matches!(
        bundle.import(
            "refs/heads/main".as_ref(),
            "refs/heads/unborn".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::CheckedOut)
    ));
    assert_eq!(
        receiver.git(&target, ["symbolic-ref", "HEAD"]),
        b"refs/heads/unborn\n"
    );
    assert!(receiver.git(&target, ["for-each-ref"]).is_empty());
}

#[test]
fn bundle_does_not_fetch_a_missing_reachable_blob_from_a_promisor_remote() {
    let source = GitFixture::new();
    let receiver = GitFixture::new();
    fs::write(source.repo.join("omitted.txt"), b"payload required").unwrap();
    git(&source, &["add", "omitted.txt"]);
    git(&source, &["commit", "-m", "History with a blob"]);
    let object = |revision| String::from_utf8(git(&source, &["rev-parse", revision])).unwrap();
    let tip = object("HEAD");
    let missing_blob = object("HEAD:omitted.txt");
    let objects = git(
        &source,
        &["rev-list", "--objects", "--no-object-names", "HEAD"],
    );
    let mut pack = source
        .command(&source.repo)
        .args(["pack-objects", "--stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = pack.stdin.take().unwrap();
    for oid in objects.split_inclusive(|byte| *byte == b'\n') {
        if oid != missing_blob.as_bytes() {
            input.write_all(oid).unwrap();
        }
    }
    drop(input);
    let pack = pack.wait_with_output().unwrap();
    assert!(pack.status.success());
    let path = source.root().join("missing-blob.bundle");
    let header = format!("# v2 git bundle\n{} refs/heads/main\n\n", tip.trim());
    fs::write(&path, [header.as_bytes(), &pack.stdout].concat()).unwrap();
    receiver.git(
        &receiver.repo,
        [
            OsStr::new("config"),
            "remote.promisor.url".as_ref(),
            source.repo.as_os_str(),
        ],
    );
    git(&receiver, &["config", "remote.promisor.promisor", "true"]);

    let tree = Worktree::discover(&receiver.repo).unwrap();
    let before = repo_state(&receiver);
    let cancel = AtomicBool::default();
    let (queue, _) = RefreshQueue::channel();
    let bundle = BundleImport::preflight(&tree, &path, &cancel).unwrap();
    assert!(matches!(
        bundle.import(
            "refs/heads/main".as_ref(),
            "refs/heads/imported".as_ref(),
            &queue,
            &cancel
        ),
        Err(BundleError::Payload(_))
    ));
    assert_eq!(repo_state(&receiver), before);
    let check = receiver
        .command(&receiver.repo)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["cat-file", "-e", missing_blob.trim()])
        .output()
        .unwrap();
    assert!(!check.status.success());
}
