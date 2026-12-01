use super::*;
use std::fs;
use std::io::{Seek, Write};
use std::time::Instant;

use super::support::GitFixture;

#[test]
fn accepts_supported_system_and_vendor_versions() {
    for version in [
        "git version 2.43.0",
        "git version 2.48.1.windows.1\r\n",
        "git version 2.50.1 (Apple Git-155)",
        "git version 3.0.0",
    ] {
        check_version(version.as_bytes()).unwrap();
    }
    for version in ["git version 2.42.9", "git version ?", "version 2.43"] {
        assert!(matches!(
            check_version(version.as_bytes()),
            Err(GitError::UnsupportedVersion(_))
        ));
    }
    let bytes = run(Path::new("."), &[OsStr::new("--version")]).unwrap();
    check_version(&bytes).unwrap();
}

#[test]
fn literal_path_only_stages_selected_worktree_entry_and_preserves_bytes() {
    let fixture = GitFixture::new();
    let tree = fixture.add_worktree(OsStr::new("linked tree"));
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        if cfg!(target_os = "macos") {
            OsStr::new("-[x]\t\n树.txt")
        } else {
            OsStr::from_bytes(b"-[x]\t\n\xff.txt")
        }
    };
    #[cfg(windows)]
    let path = OsStr::new("-[x] file.txt");
    fs::write(tree.join(path), "one").unwrap();
    #[cfg(unix)]
    let other = {
        use std::os::unix::ffi::OsStrExt;
        if cfg!(target_os = "macos") {
            OsStr::new("-x\t\n树.txt")
        } else {
            OsStr::from_bytes(b"-x\t\n\xff.txt")
        }
    };
    #[cfg(windows)]
    let other = OsStr::new("-x file.txt");
    fs::write(tree.join(other), "two").unwrap();
    let mut command = fixture.command(&tree);
    command
        .env("GIT_DIR", fixture.repo.join(".git"))
        .env("GIT_ICASE_PATHSPECS", "1");
    invoke(
        command,
        &["add".as_ref(), "--".as_ref(), path],
        Mode::Write,
        |_| {},
    )
    .unwrap()
    .checked()
    .unwrap();
    let names = invoke(
        fixture.command(&tree),
        &["ls-files".as_ref(), "-z".as_ref()],
        Mode::Read,
        |_| {},
    )
    .unwrap()
    .checked()
    .unwrap();
    assert_eq!(names, [path.as_encoded_bytes(), b"\0"].concat());
    assert!(fixture.git(&fixture.repo, ["ls-files", "-z"]).is_empty());
}

#[test]
fn modes_keep_signing_and_credentials_and_disable_optional_locks_only_for_queries() {
    let fixture = GitFixture::new();
    let alias = "alias.probe=!printf '%s %s %s %s' \"$GIT_OPTIONAL_LOCKS\" \"$GIT_ASKPASS\" \"$GNUPGHOME\" \"$SSH_AUTH_SOCK\"";
    for (mode, expected) in [(Mode::Write, b'1'), (Mode::Read, b'0')] {
        let mut git = fixture.command(&fixture.repo);
        git.env("GIT_OPTIONAL_LOCKS", "1")
            .env("GIT_ASKPASS", "askpass-probe")
            .env("GNUPGHOME", "signer-probe")
            .env("SSH_AUTH_SOCK", "agent-probe");
        let bytes = invoke(
            git,
            &["-c".as_ref(), alias.as_ref(), "probe".as_ref()],
            mode,
            |_| {},
        )
        .unwrap()
        .checked()
        .unwrap();
        assert_eq!(
            bytes,
            [&[expected][..], b" askpass-probe signer-probe agent-probe"].concat()
        );
    }
}

#[test]
fn real_pack_emits_progress_and_keeps_binary_stdout_separate() {
    let fixture = GitFixture::new();
    let mut events = Vec::new();
    let args = ["pack-objects", "--all", "--stdout", "--all-progress"].map(OsStr::new);
    let pack = invoke(fixture.command(&fixture.repo), &args, Mode::Read, |p| {
        events.push(p)
    })
    .unwrap()
    .checked()
    .unwrap();
    assert!(pack.starts_with(b"PACK"));
    assert!(
        events
            .iter()
            .any(|p| p.stage == "Writing objects" && p.percent == Some(100))
    );
}

#[test]
fn failure_status_and_diagnostics_exclude_credentials_from_all_text() {
    let fixture = GitFixture::new();
    let alias = "alias.deny=!printf '%s\\r%s\\n%s\\n%s' 'remote: Counting objects: 42% secret-progress' 'fatal: Authentication failed for https://alice:secret-url@example.invalid/' 'Authorization: Bearer secret-token' 'secret-hook' >&2; exit 23";
    let mut events = Vec::new();
    let output = invoke(
        fixture.command(&fixture.repo),
        &["-c".as_ref(), alias.as_ref(), "deny".as_ref()],
        Mode::Write,
        |event| events.push(event),
    )
    .unwrap();
    assert_eq!(
        events,
        [Progress {
            stage: "Counting objects",
            percent: Some(42)
        }]
    );
    assert_eq!(output.status.code(), Some(23));
    assert!(output.diagnostic.contains("Authentication failed"));
    let error = output.checked().unwrap_err();
    assert!(matches!(&error, GitError::Exit { status, .. } if status.code() == Some(23)));
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{events:?}"),
    ] {
        assert!(!text.contains("secret") && !text.contains("alice"));
    }
}

#[test]
fn cancelling_live_read_kills_helpers_reaps_git_and_drains_pipes() {
    let fixture = GitFixture::new();
    // The helper and sleep both inherit the pipes. Killing only Git would block their readers.
    let alias =
        "alias.slow=!echo $PPID > leader; sleep 15 & printf 'Counting objects: 1%%\\r' >&2; wait";
    let cancelled = AtomicBool::new(false);
    let start = Instant::now();
    let result = invoke(
        fixture.command(&fixture.repo),
        &["-c".as_ref(), alias.as_ref(), "slow".as_ref()],
        Mode::BackgroundRead(&cancelled),
        |_| cancelled.store(true, Ordering::Relaxed),
    );
    assert!(matches!(result, Err(GitError::Cancelled)));
    assert!(start.elapsed() < Duration::from_secs(8));
    #[cfg(target_os = "linux")]
    assert_leader_reaped(&fixture.repo);
    let unstarted = invoke(
        Command::new("missing-patchfolio-executable"),
        &[],
        Mode::BackgroundRead(&cancelled),
        |_| {},
    );
    assert!(matches!(unstarted, Err(GitError::Cancelled)));
}

#[cfg(target_os = "linux")]
fn assert_leader_reaped(repo: &Path) {
    let leader = fs::read_to_string(repo.join("leader")).unwrap();
    let pid: u32 = leader.trim().parse().unwrap();
    assert!(!Path::new("/proc").join(pid.to_string()).exists());
}

#[test]
fn stream_reads_git_log_tips_from_stdin_and_checks_status_at_empty_eof() {
    let fixture = GitFixture::new();
    let head = fixture.git(&fixture.repo, ["rev-parse", "HEAD"]);
    let mut tips = tempfile::tempfile().unwrap();
    tips.write_all(&head).unwrap();
    tips.rewind().unwrap();
    let cancel = AtomicBool::new(false);
    let args = [
        "log",
        "--no-show-signature",
        "--no-notes",
        "--format=%H",
        "-z",
        "--stdin",
    ]
    .map(OsStr::new);
    let mut record = Vec::new();
    stream(&fixture.repo, &args, tips.into(), &cancel, |stdout| {
        stdout.read_until(0, &mut record)?;
        assert!(stdout.fill_buf()?.is_empty());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        record.strip_suffix(b"\0").unwrap(),
        head.strip_suffix(b"\n").unwrap()
    );

    let args = ["rev-parse", "--verify", "HEAD~99"].map(OsStr::new);
    let error = stream(&fixture.repo, &args, Stdio::null(), &cancel, |stdout| {
        assert!(stdout.fill_buf()?.is_empty());
        Ok(())
    })
    .unwrap_err();
    assert!(
        matches!(error, GitError::Exit { status, diagnostic } if !status.success() && !diagnostic.is_empty())
    );
}

#[test]
fn live_stream_reaps_on_parse_error_and_on_cancellation_with_a_blocked_reader() {
    let fixture = GitFixture::new();
    let alias = "alias.records=!echo $PPID > leader; sleep 15 & printf 'first-%s\\000' \"$GIT_FLUSH\"; wait";
    let args = ["-c", alias, "records"].map(OsStr::new);
    for request_cancel in [false, true] {
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let mut first = Vec::new();
        let result = stream(&fixture.repo, &args, Stdio::null(), &cancel, |stdout| {
            stdout.read_until(0, &mut first)?;
            if request_cancel {
                cancel.store(true, Ordering::Relaxed);
                assert!(stdout.fill_buf()?.is_empty());
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::InvalidData, "invalid history record").into())
            }
        });
        assert_eq!(first, b"first-1\0");
        if request_cancel {
            assert!(matches!(result, Err(GitError::Cancelled)));
        } else {
            assert!(
                matches!(result, Err(GitError::Io(e)) if e.kind() == io::ErrorKind::InvalidData)
            );
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        #[cfg(target_os = "linux")]
        assert_leader_reaped(&fixture.repo);
    }
}
