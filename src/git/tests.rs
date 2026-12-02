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
fn controlled_input_preserves_binary_protocol_bytes() {
    let fixture = GitFixture::new();
    let payload = b"-literal\0\xff\r\n";
    let args = ["hash-object", "-w", "--stdin"].map(OsStr::new);
    let oid = execute_with_input(&fixture.repo, &args, Mode::Write, payload, |_| {})
        .unwrap()
        .checked()
        .unwrap();
    let oid = OsStr::new(std::str::from_utf8(&oid).unwrap().trim());
    assert_eq!(
        fixture.git(&fixture.repo, ["cat-file".as_ref(), "blob".as_ref(), oid]),
        payload
    );
}

#[test]
fn maintenance_skip_diagnostic_redacts_lock_path() {
    let warning = b"warning: lock file '/secret/repo/objects/maintenance.lock' exists, skipping maintenance\n";
    let diagnostic = diagnostics::read(&warning[..], |_| {}).unwrap();
    assert_eq!(diagnostic.trim_end(), "warning: […] skipping maintenance");
}

#[test]
fn notes_override_uses_source_objects_without_publishing_source_refs() {
    let fixture = GitFixture::new();
    let private = fixture.root().join("private");
    fixture.git(
        &fixture.repo,
        ["init".as_ref(), "--bare".as_ref(), private.as_os_str()],
    );
    let source_objects = fixture.repo.join(".git/objects");
    let head = fixture.git(&fixture.repo, ["rev-parse", "HEAD"]);
    let oid = std::str::from_utf8(&head).unwrap().trim();
    let args = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "notes",
        "--ref=patchfolio",
        "add",
        "-F",
        "-",
        oid,
    ]
    .map(OsStr::new);
    let mut polluted = fixture.command(&private);
    polluted
        .env("GIT_OBJECT_DIRECTORY", &source_objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &source_objects);
    assert!(
        !invoke(
            polluted,
            &["cat-file".as_ref(), "-e".as_ref(), oid.as_ref()],
            Mode::Read,
            |_| {}
        )
        .unwrap()
        .status
        .success()
    );
    execute_notes(&private, &args, &source_objects, b"Private note\n", |_| {})
        .unwrap()
        .checked()
        .unwrap();
    let args = ["notes", "--ref=patchfolio", "show", oid].map(OsStr::new);
    assert_eq!(
        execute_notes(&private, &args, &source_objects, b"", |_| {})
            .unwrap()
            .checked()
            .unwrap(),
        b"Private note\n"
    );
    assert!(
        fixture
            .git(&fixture.repo, ["for-each-ref", "refs/notes"])
            .is_empty()
    );
}

#[test]
fn archive_streams_to_file_and_reports_cancellation() {
    let fixture = GitFixture::new();
    let args = ["archive", "--format=tar", "HEAD"].map(OsStr::new);
    let cancel = AtomicBool::new(true);
    let mode = Mode::OfflineBackgroundRead(&cancel);
    let mut file = tempfile::tempfile().unwrap();
    assert!(matches!(
        execute_to_file(&fixture.repo, &args, mode, &mut file, |_| {}),
        Err(GitError::Cancelled)
    ));
    assert_eq!(file.metadata().unwrap().len(), 0);
    cancel.store(false, Ordering::Relaxed);
    let expected = fixture.git(&fixture.repo, args);
    let written = execute_to_file(&fixture.repo, &args, mode, &mut file, |_| {})
        .unwrap()
        .checked()
        .unwrap();
    let mut actual = Vec::new();
    file.rewind().unwrap();
    std::io::Read::read_to_end(&mut file, &mut actual).unwrap();
    assert_eq!(written as usize, expected.len());
    assert_eq!(actual, expected);
}

#[test]
fn offline_modes_override_explicit_transport_allowlist() {
    let fixture = GitFixture::new();
    let cancel = AtomicBool::new(false);
    let args = [
        "ls-remote".as_ref(),
        fixture.repo.as_os_str(),
        "HEAD".as_ref(),
    ];
    for (mode, allowed) in [
        (Mode::Read, true),
        (Mode::OfflineRead, false),
        (Mode::OfflineBackgroundRead(&cancel), false),
        (Mode::OfflineWrite, false),
    ] {
        let mut command = fixture.command(&fixture.repo);
        command.env("GIT_ALLOW_PROTOCOL", "file");
        let output = invoke(command, &args, mode, |_| {}).unwrap();
        assert_eq!(output.status.success(), allowed);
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
        Mode::OfflineBackgroundRead(&cancelled),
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
