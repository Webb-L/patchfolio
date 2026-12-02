use std::{
    ffi::OsStr,
    fs, io,
    sync::{Barrier, atomic::AtomicBool},
    thread,
};

use patchfolio::git::{
    GitError,
    export::{ArchiveFormat, ArchiveVersion},
    repository::Worktree,
};

use crate::support::GitFixture;

#[test]
fn archive_zip_and_tar_match_the_fixed_version_and_native_export_attributes() {
    let fixture = GitFixture::new();
    let repo = &fixture.repo;
    fs::write(
        repo.join("report.txt"),
        b"versioned\n$Format:%H$\n$Format:%D$\n",
    )
    .unwrap();
    fs::write(repo.join("private.txt"), b"ignored by the version").unwrap();
    fs::write(repo.join("local.txt"), b"ignored by repository attributes").unwrap();
    fs::write(
        repo.join("configured.txt"),
        b"ignored by configured attributes",
    )
    .unwrap();
    fs::write(
        repo.join(".gitattributes"),
        b"report.txt export-subst filter=archive-test\nprivate.txt export-ignore\nlocal.txt -export-ignore\n",
    )
    .unwrap();
    fixture.git(repo, ["add", "--", "."]);
    let initial = String::from_utf8(fixture.git(repo, ["rev-parse", "HEAD"])).unwrap();
    fixture.git(
        repo,
        [
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},deps/widget", initial.trim_end()),
        ],
    );
    fixture.git(repo, ["commit", "-m", "Shippable version"]);
    fixture.git(repo, ["tag", "-a", "ship", "-m", "Shippable version"]);
    let peer = fixture.add_worktree("peer");
    let attributes = fixture.root().join("configured-attributes");
    fs::write(&attributes, b"configured.txt export-ignore\n").unwrap();
    fixture.git(
        repo,
        [
            OsStr::new("config"),
            OsStr::new("core.attributesFile"),
            attributes.as_os_str(),
        ],
    );
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::write(
        repo.join(".git/info/attributes"),
        b"local.txt export-ignore\n",
    )
    .unwrap();
    let tree = Worktree::discover(&peer).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("refs/tags/ship"), &cancel).unwrap();
    assert_eq!(
        version.commit_id(),
        String::from_utf8(fixture.git(repo, ["rev-parse", "HEAD"]))
            .unwrap()
            .trim_end()
    );
    fs::write(peer.join("report.txt"), b"staged").unwrap();
    fs::write(peer.join(".gitattributes"), b"report.txt export-ignore\n").unwrap();
    fixture.git(&peer, ["add", "--", "report.txt", ".gitattributes"]);
    fs::write(peer.join("report.txt"), b"worktree").unwrap();
    fs::write(peer.join(".gitattributes"), b"report.txt export-ignore\n").unwrap();
    fs::create_dir_all(peer.join("deps/widget")).unwrap();
    fs::write(peer.join("deps/widget/internal.txt"), b"submodule data").unwrap();
    fixture.git(repo, ["tag", "-f", "ship", initial.trim_end()]);

    let formats = [(ArchiveFormat::Zip, "zip"), (ArchiveFormat::Tar, "tar")];
    let expected = formats.map(|(_, extension)| {
        fixture.git(
            &peer,
            [
                "archive",
                &format!("--format={extension}"),
                version.commit_id(),
            ],
        )
    });
    fixture.git(repo, ["config", "tar.zip.command", "false"]);
    fixture.git(repo, ["config", "tar.tar.command", "false"]);
    fixture.git(repo, ["config", "filter.archive-test.smudge", "false"]);
    fixture.git(repo, ["config", "filter.archive-test.required", "true"]);
    for ((format, extension), expected) in formats.into_iter().zip(expected) {
        let path = fixture.root().join(format!("version.{extension}"));
        version
            .prepare(format, &path)
            .unwrap()
            .export(&cancel)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), expected);
    }
}

#[test]
fn archive_ignores_global_and_invocation_archive_configuration() {
    use std::{env, process::Command};

    const CHILD: &str = "PATCHFOLIO_TEST_ARCHIVE_CONFIG_CHILD";
    let fixture = GitFixture::new();
    if env::var_os(CHILD).is_some() {
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let cancel = AtomicBool::new(false);
        let version = ArchiveVersion::resolve(&tree, OsStr::new("HEAD"), &cancel).unwrap();
        let path = fixture.root().join("version.zip");
        version
            .prepare(ArchiveFormat::Zip, &path)
            .unwrap()
            .export(&cancel)
            .unwrap();
        assert_eq!(
            fs::read(path).unwrap(),
            fixture.git(&fixture.repo, ["archive", "--format=zip", "HEAD"])
        );
        return;
    }

    let config = fixture.root().join("global-config");
    fs::write(&config, b"[tar \"zip\"]\n\tcommand = false\n").unwrap();
    for global in [true, false] {
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "archive::archive_ignores_global_and_invocation_archive_configuration",
            ])
            .env(CHILD, "1")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS");
        if global {
            child.env("GIT_CONFIG_GLOBAL", &config);
        } else {
            child
                .env_remove("GIT_CONFIG_GLOBAL")
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "tar.zip.command")
                .env("GIT_CONFIG_VALUE_0", "false");
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn archive_preserves_an_existing_file_and_allows_only_one_concurrent_publication() {
    let fixture = GitFixture::new();
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("main"), &cancel).unwrap();
    let path = fixture.root().join("version.tar");
    fs::write(&path, b"existing").unwrap();
    assert_eq!(
        version
            .prepare(ArchiveFormat::Tar, &path)
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&path).unwrap(), b"existing");
    fs::remove_file(&path).unwrap();

    let first = version.prepare(ArchiveFormat::Zip, &path).unwrap();
    let second = version.prepare(ArchiveFormat::Tar, &path).unwrap();
    let barrier = Barrier::new(2);
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            first.export(&cancel)
        });
        barrier.wait();
        let second = second.export(&cancel);
        (first.join().unwrap(), second)
    });
    let format = match (first, second) {
        (Ok(()), Err(GitError::Io(error))) if error.kind() == io::ErrorKind::AlreadyExists => "zip",
        (Err(GitError::Io(error)), Ok(())) if error.kind() == io::ErrorKind::AlreadyExists => "tar",
        pair => panic!("expected exactly one publication: {pair:?}"),
    };
    assert_eq!(
        fs::read(&path).unwrap(),
        fixture.git(
            &fixture.repo,
            ["archive", &format!("--format={format}"), "HEAD"]
        )
    );
}

#[test]
fn archive_cancellation_leaves_no_output() {
    let fixture = GitFixture::new();
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("HEAD"), &cancel).unwrap();
    let output = fixture.root().join("out");
    fs::create_dir(&output).unwrap();
    let export = version
        .prepare(ArchiveFormat::Tar, &output.join("version.tar"))
        .unwrap();
    assert!(matches!(
        export.export(&AtomicBool::new(true)),
        Err(GitError::Cancelled)
    ));
    assert_eq!(output.read_dir().unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn archive_discards_partial_output_when_cancelled() {
    use std::sync::atomic::Ordering;
    use std::{
        env,
        os::unix::fs::PermissionsExt,
        process::Command,
        time::{Duration, Instant},
    };

    const CHILD: &str = "PATCHFOLIO_TEST_ARCHIVE_CANCEL_CHILD";
    let fixture = GitFixture::new();
    if env::var_os(CHILD).is_none() {
        let bin = fixture.root().join("bin");
        fs::create_dir(&bin).unwrap();
        let git = bin.join("git");
        fs::write(&git, b"#!/bin/sh\nfor arg do\n  if [ \"$arg\" = archive ]; then\n    printf 'partial output'\n    exec sleep 20\n  fi\ndone\nPATH=${PATH#*:}\nexport PATH\nexec git \"$@\"\n").unwrap();
        fs::set_permissions(git, fs::Permissions::from_mode(0o700)).unwrap();
        let path = env::var_os("PATH").unwrap();
        let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path))).unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "archive::archive_discards_partial_output_when_cancelled",
            ])
            .env(CHILD, "1")
            .env("PATH", path)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("HEAD"), &cancel).unwrap();
    let output = fixture.root().join("out");
    fs::create_dir(&output).unwrap();
    let export = version
        .prepare(ArchiveFormat::Zip, &output.join("version.zip"))
        .unwrap();
    thread::scope(|scope| {
        let task = scope.spawn(|| export.export(&cancel));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut partial = false;
        while Instant::now() < deadline && !partial && !task.is_finished() {
            partial = output
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .filter_map(|entry| entry.path().read_dir().ok())
                .flatten()
                .filter_map(Result::ok)
                .any(|entry| {
                    entry
                        .metadata()
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
                });
            thread::sleep(Duration::from_millis(10));
        }
        cancel.store(true, Ordering::Release);
        assert!(
            partial,
            "Git must have written temporary bytes before cancellation"
        );
        assert!(matches!(task.join().unwrap(), Err(GitError::Cancelled)));
    });
    assert_eq!(output.read_dir().unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn archive_rejects_a_repository_replaced_at_the_same_path() {
    let fixture = GitFixture::new();
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("HEAD"), &cancel).unwrap();
    let path = fixture.root().join("version.tar");
    let export = version.prepare(ArchiveFormat::Tar, &path).unwrap();
    let moved = fixture.root().join("moved");
    fs::rename(&fixture.repo, &moved).unwrap();
    fixture.git(
        fixture.root(),
        [
            OsStr::new("clone"),
            moved.as_os_str(),
            fixture.repo.as_os_str(),
        ],
    );
    assert_eq!(Worktree::discover(&fixture.repo).unwrap(), tree);
    assert!(
        matches!(export.export(&cancel), Err(GitError::Io(error)) if error.kind() == io::ErrorKind::InvalidInput)
    );
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn archive_reports_a_destination_without_write_permission() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = GitFixture::new();
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::new(false);
    let version = ArchiveVersion::resolve(&tree, OsStr::new("HEAD"), &cancel).unwrap();
    let output = fixture.root().join("out");
    fs::create_dir(&output).unwrap();
    let export = version
        .prepare(ArchiveFormat::Tar, &output.join("version.tar"))
        .unwrap();
    fs::set_permissions(&output, fs::Permissions::from_mode(0o500)).unwrap();
    let write_denied = fs::File::create(output.join("permission-check")).is_err();
    let result = export.export(&cancel);
    fs::set_permissions(&output, fs::Permissions::from_mode(0o700)).unwrap();
    if !write_denied {
        return;
    }
    assert!(
        matches!(result, Err(GitError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(output.read_dir().unwrap().count(), 0);
}
