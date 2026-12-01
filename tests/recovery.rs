mod support;

use std::{fs, io::Write, path::Path, process::Stdio, sync::atomic::AtomicBool};

use patchfolio::git::{
    operations::{
        ConflictFile, ConflictMode, ConflictStage, MergeResult, Operation, OperationKind,
        OperationProgress, OperationRequest, RebaseAction, RecoveryAction, ResetMode,
    },
    repository::{RefreshQueue, Worktree, WriteError},
};
use support::GitFixture;

fn commit_file(fixture: &GitFixture, path: &str, content: &str, subject: &str) {
    fs::write(fixture.repo.join(path), content).unwrap();
    fixture.git(&fixture.repo, ["add", "--", path]);
    fixture.git(&fixture.repo, ["commit", "-m", subject]);
}

fn index_info(fixture: &GitFixture, cwd: &Path, records: &[u8]) {
    let mut git = fixture
        .command(cwd)
        .args(["update-index", "-z", "--index-info"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    git.stdin.take().unwrap().write_all(records).unwrap();
    let output = git.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn resolves_selected_conflict_stages_without_touching_other_changes() {
    let f = GitFixture::new();
    let repo = &f.repo;
    let shared = "- shared.txt";
    commit_file(
        &f,
        ".gitattributes",
        "*.txt text eol=lf\n",
        "Text attributes",
    );
    commit_file(&f, shared, "base\n", "Base file");
    commit_file(&f, "removed.txt", "base removal\n", "Base removal");
    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, shared, "topic\n", "Topic file");
    commit_file(&f, "added.txt", "topic added\n", "Topic addition");
    f.git(repo, ["rm", "--", "removed.txt"]);
    f.git(repo, ["commit", "-m", "Topic deletion"]);
    f.git(repo, ["switch", "main"]);
    commit_file(&f, shared, "main\n", "Main file");
    commit_file(&f, "added.txt", "main added\n", "Main addition");
    commit_file(&f, "removed.txt", "main removal\n", "Main edit");
    let merge = f.command(repo).args(["merge", "topic"]).output().unwrap();
    assert!(!merge.status.success());

    let tree = Worktree::discover(repo).unwrap();
    let cancel = AtomicBool::new(false);
    let conflicts = tree.conflicts(&cancel).unwrap();
    assert_eq!(conflicts.len(), 3);
    let review = |path: &str| {
        conflicts
            .iter()
            .find(|c| c.path() == Path::new(path))
            .unwrap()
            .review(&cancel)
            .unwrap()
            .unwrap()
    };
    let file = review(shared);
    assert_eq!(file.operation(), OperationKind::Merge);
    assert_eq!(
        file.conflict()
            .stages()
            .get(ConflictStage::Base)
            .unwrap()
            .mode,
        ConflictMode::File { executable: false }
    );
    assert!(
        matches!(file.worktree(), ConflictFile::File { bytes, .. } if bytes.starts_with(b"<<<<<<<"))
    );
    assert_eq!(file.blob(ConflictStage::Base), Some(b"base\n".as_slice()));
    assert_eq!(
        file.blob(ConflictStage::Current),
        Some(b"main\n".as_slice())
    );
    assert_eq!(
        file.blob(ConflictStage::Incoming),
        Some(b"topic\n".as_slice())
    );

    let added = review("added.txt");
    let removed = review("removed.txt");
    assert!(added.conflict().stages().get(ConflictStage::Base).is_none());
    assert!(
        removed
            .conflict()
            .stages()
            .get(ConflictStage::Incoming)
            .is_none()
    );
    fs::write(repo.join("other.txt"), b"staged\n").unwrap();
    f.git(repo, ["add", "--", "other.txt"]);
    fs::write(repo.join("other.txt"), b"unstaged\n").unwrap();

    let (queue, _) = RefreshQueue::channel();
    file.resolve(
        MergeResult::Edit {
            bytes: b"resolved\r\n".to_vec(),
            executable: true,
        },
        &queue,
    )
    .unwrap();
    assert_eq!(fs::read(repo.join(shared)).unwrap(), b"resolved\r\n");
    assert_eq!(f.git(repo, ["show", &format!(":{shared}")]), b"resolved\n");
    assert!(
        f.git(repo, ["ls-files", "--stage", "--", shared])
            .starts_with(b"100755 ")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(repo.join(shared))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
    }
    assert_eq!(tree.operation().unwrap().unwrap().conflicts, 2);
    added
        .resolve(MergeResult::Take(ConflictStage::Incoming), &queue)
        .unwrap();
    removed
        .resolve(MergeResult::Take(ConflictStage::Incoming), &queue)
        .unwrap();
    assert_eq!(fs::read(repo.join("added.txt")).unwrap(), b"topic added\n");
    assert!(!repo.join("removed.txt").exists());
    assert!(f.git(repo, ["ls-files", "--unmerged"]).is_empty());
    assert!(tree.operation().unwrap().unwrap().can_continue());
    assert_eq!(f.git(repo, ["show", ":other.txt"]), b"staged\n");
    assert_eq!(fs::read(repo.join("other.txt")).unwrap(), b"unstaged\n");
    assert!(queue.drain().worktrees.contains(&tree));
}

#[test]
fn conflict_resolution_rejects_external_edits_staging_and_index_locks() {
    let f = GitFixture::new();
    let repo = &f.repo;
    commit_file(&f, "file", "base\n", "Base");
    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, "file", "topic\n", "Topic");
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "file", "main\n", "Main");
    let merge = f.command(repo).args(["merge", "topic"]).output().unwrap();
    assert!(!merge.status.success());
    let tree = Worktree::discover(repo).unwrap();
    let cancel = AtomicBool::new(false);
    let entry = tree.conflicts(&cancel).unwrap().pop().unwrap();
    let (queue, _) = RefreshQueue::channel();
    let resolve = |review: &patchfolio::git::operations::ConflictReview| {
        review.resolve(MergeResult::Take(ConflictStage::Current), &queue)
    };
    let before = f.git(repo, ["ls-files", "--unmerged", "-z"]);
    let path = repo.join("file");
    let review = entry.review(&cancel).unwrap().unwrap();
    fs::write(&path, b"user draft\n").unwrap();
    assert!(matches!(resolve(&review), Err(WriteError::Stale)));

    let review = entry.review(&cancel).unwrap().unwrap();
    let lock = tree.git_dir.join("index.lock");
    fs::write(&lock, b"other writer").unwrap();
    assert!(matches!(resolve(&review), Err(WriteError::Git(_))));
    assert_eq!(fs::read(&lock).unwrap(), b"other writer");
    assert_eq!(fs::read(&path).unwrap(), b"user draft\n");
    assert_eq!(f.git(repo, ["ls-files", "--unmerged", "-z"]), before);
    fs::remove_file(&lock).unwrap();

    f.git(repo, ["add", "--", "file"]);
    assert!(matches!(resolve(&review), Err(WriteError::Stale)));
    assert_eq!(fs::read(&path).unwrap(), b"user draft\n");
    assert_eq!(f.git(repo, ["show", ":file"]), b"user draft\n");
    assert!(!lock.exists());
    assert!(queue.drain().worktrees.contains(&tree));
}

#[test]
fn conflict_resolution_does_not_replace_a_staged_descendant() {
    let f = GitFixture::new();
    let repo = &f.repo;
    let directory = repo.join("file");
    fs::create_dir(&directory).unwrap();
    commit_file(&f, "file/child", "staged content\n", "Staged path");
    let object = f.git(repo, ["rev-parse", ":file/child"]);
    let object = std::str::from_utf8(&object).unwrap().trim_end();
    index_info(&f, repo, format!("100644 {object} 2\tfile\0").as_bytes());
    fs::remove_file(directory.join("child")).unwrap();
    fs::remove_dir(&directory).unwrap();

    let tree = Worktree::discover(repo).unwrap();
    let before = f.git(repo, ["ls-files", "--stage", "-z"]);
    let cancel = AtomicBool::new(false);
    let review = tree
        .conflicts(&cancel)
        .unwrap()
        .pop()
        .unwrap()
        .review(&cancel)
        .unwrap()
        .unwrap();
    assert_eq!(review.operation(), OperationKind::Unknown);
    let (queue, _) = RefreshQueue::channel();
    assert!(matches!(
        review.resolve(MergeResult::Take(ConflictStage::Current), &queue),
        Err(WriteError::Git(_))
    ));
    assert!(!directory.exists());
    assert_eq!(f.git(repo, ["ls-files", "--stage", "-z"]), before);
    assert!(!tree.git_dir.join("index.lock").exists());
}

#[test]
fn conflict_resolution_preserves_binary_blob_bytes_in_a_linked_worktree() {
    let f = GitFixture::new();
    let repo = &f.repo;
    let linked = f.add_worktree("linked");
    let file = f.root().join("binary-input");
    let name = "- bytes.bin";
    let mut records = Vec::new();
    let versions: [&[u8]; 3] = [b"\0base", b"\0\xffcurrent", b"\0\xfeincoming"];
    for (index, bytes) in versions.iter().enumerate() {
        fs::write(&file, bytes).unwrap();
        let object = f.git(
            repo,
            [
                "hash-object".as_ref(),
                "-w".as_ref(),
                "--".as_ref(),
                file.as_os_str(),
            ],
        );
        let object = std::str::from_utf8(&object).unwrap().trim_end();
        write!(records, "100644 {object} {}\t{name}\0", index + 1).unwrap();
    }
    index_info(&f, &linked, &records);
    let tree = Worktree::discover(&linked).unwrap();
    let cancel = AtomicBool::new(false);
    let review = tree
        .conflicts(&cancel)
        .unwrap()
        .pop()
        .unwrap()
        .review(&cancel)
        .unwrap()
        .unwrap();
    assert_eq!(review.blob(ConflictStage::Current), Some(versions[1]));
    assert_eq!(review.blob(ConflictStage::Incoming), Some(versions[2]));
    assert_eq!(review.worktree(), &ConflictFile::Missing);
    let (queue, _) = RefreshQueue::channel();
    review
        .resolve(MergeResult::Take(ConflictStage::Incoming), &queue)
        .unwrap();
    assert_eq!(fs::read(linked.join(name)).unwrap(), versions[2]);
    assert_eq!(f.git(&linked, ["show", &format!(":{name}")]), versions[2]);
    assert!(!repo.join(name).exists());
    assert!(f.git(repo, ["ls-files", "--", name]).is_empty());
}

#[cfg(unix)]
#[test]
fn conflict_resolution_rejects_a_parent_symlink_and_can_take_a_symlink_stage() {
    use std::os::unix::fs::symlink;

    let f = GitFixture::new();
    let repo = &f.repo;
    let parent = repo.join("nested");
    let outside = f.root().join("outside");
    fs::create_dir(&parent).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("link"), b"keep this outside the worktree").unwrap();
    let object = f.git(
        repo,
        [
            "hash-object".as_ref(),
            "-w".as_ref(),
            "--".as_ref(),
            outside.join("link").as_os_str(),
        ],
    );
    let object = std::str::from_utf8(&object).unwrap().trim_end();
    index_info(
        &f,
        repo,
        format!("120000 {object} 3\tnested/link\0").as_bytes(),
    );
    let tree = Worktree::discover(repo).unwrap();
    let cancel = AtomicBool::new(false);
    let review = tree
        .conflicts(&cancel)
        .unwrap()
        .pop()
        .unwrap()
        .review(&cancel)
        .unwrap()
        .unwrap();
    assert_eq!(
        review
            .conflict()
            .stages()
            .get(ConflictStage::Incoming)
            .unwrap()
            .mode,
        ConflictMode::Symlink
    );
    let (queue, _) = RefreshQueue::channel();
    fs::remove_dir(&parent).unwrap();
    symlink(&outside, &parent).unwrap();
    assert!(
        review
            .resolve(MergeResult::Take(ConflictStage::Incoming), &queue)
            .is_err()
    );
    assert_eq!(
        fs::read(outside.join("link")).unwrap(),
        b"keep this outside the worktree"
    );
    fs::remove_file(&parent).unwrap();
    fs::create_dir(&parent).unwrap();
    f.git(repo, ["config", "core.symlinks", "true"]);
    review
        .resolve(MergeResult::Take(ConflictStage::Incoming), &queue)
        .unwrap();
    assert_eq!(
        fs::read_link(parent.join("link")).unwrap(),
        Path::new("keep this outside the worktree")
    );
    assert!(
        f.git(repo, ["ls-files", "--stage", "--", "nested/link"])
            .starts_with(b"120000 ")
    );
}

#[test]
fn history_operations_use_native_git_and_keep_the_reviewed_target() {
    let f = GitFixture::new();
    let repo = &f.repo;
    let tree = Worktree::discover(repo).unwrap();
    let (queue, _) = RefreshQueue::channel();
    let run = |request| {
        assert_eq!(
            tree.prepare_operation(request)
                .unwrap()
                .execute(&queue, |_| {})
                .unwrap(),
            None
        );
    };

    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, "topic.txt", "topic\n", "Topic");
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "main.txt", "main\n", "Main");
    let upstream = f.git(repo, ["rev-parse", "HEAD"]);
    f.git(repo, ["switch", "topic"]);
    run(OperationRequest::Rebase("main".into()));
    assert_eq!(f.git(repo, ["rev-parse", "HEAD^"]), upstream);
    let rebased = f.git(repo, ["rev-parse", "HEAD"]);

    f.git(repo, ["switch", "main"]);
    commit_file(&f, "other.txt", "other\n", "Other");
    let before_merge = f.git(repo, ["rev-parse", "HEAD"]);
    run(OperationRequest::Merge("topic".into()));
    assert_eq!(f.git(repo, ["rev-parse", "HEAD^1"]), before_merge);
    assert_eq!(f.git(repo, ["rev-parse", "HEAD^2"]), rebased);

    f.git(repo, ["switch", "-c", "backport", "HEAD^1"]);
    let pick = tree
        .prepare_operation(OperationRequest::CherryPick {
            commit: "topic".into(),
            mainline: None,
        })
        .unwrap();
    assert_eq!(
        pick.target(),
        Some(std::str::from_utf8(&rebased).unwrap().trim_end())
    );
    f.git(repo, ["branch", "--force", "topic", "HEAD"]);
    assert_eq!(pick.execute(&queue, |_| {}).unwrap(), None);
    assert_eq!(f.git(repo, ["show", "HEAD:topic.txt"]), b"topic\n");
    let picked = f.git(repo, ["rev-parse", "HEAD"]);

    run(OperationRequest::Revert {
        commit: "HEAD".into(),
        mainline: None,
    });
    assert!(!repo.join("topic.txt").exists());

    for (target, mode, status) in [
        ("HEAD^", ResetMode::Soft, b"D  topic.txt\0".as_slice()),
        ("HEAD", ResetMode::Mixed, b" D topic.txt\0"),
        ("HEAD", ResetMode::Hard, b""),
    ] {
        run(OperationRequest::Reset {
            target: target.into(),
            mode,
        });
        assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), picked);
        assert_eq!(f.git(repo, ["status", "--porcelain", "-z"]), status);
    }
    assert_eq!(fs::read(repo.join("topic.txt")).unwrap(), b"topic\n");
}

#[test]
fn interactive_rebase_reorders_and_squashes_the_reviewed_commits() {
    let f = GitFixture::new();
    let repo = &f.repo;
    f.git(repo, ["branch", "base"]);
    commit_file(&f, "a", "a\n", "A");
    commit_file(&f, "b", "b\n", "B");
    commit_file(&f, "c", "c\n", "C");
    let tree = Worktree::discover(repo).unwrap();
    let mut plan = tree
        .prepare_operation(OperationRequest::InteractiveRebase("base".into()))
        .unwrap();
    let mut steps = plan.rebase_steps().unwrap().to_vec();
    let commits = f.git(repo, ["rev-list", "--reverse", "base..HEAD"]);
    assert_eq!(
        steps
            .iter()
            .map(|step| step.commit.as_str())
            .collect::<Vec<_>>(),
        std::str::from_utf8(&commits)
            .unwrap()
            .lines()
            .collect::<Vec<_>>()
    );

    let mut invalid = steps.clone();
    invalid[0].action = RebaseAction::Squash;
    assert!(plan.set_rebase_steps(invalid).is_err());
    let mut invalid = steps.clone();
    invalid[0] = invalid[1].clone();
    assert!(plan.set_rebase_steps(invalid).is_err());

    steps.swap(0, 1);
    steps[2].action = RebaseAction::Squash;
    plan.set_rebase_steps(steps).unwrap();
    let (queue, _) = RefreshQueue::channel();
    let mut progress = Vec::new();
    assert_eq!(
        plan.execute(&queue, |event| progress.push(event)).unwrap(),
        None
    );
    assert!(progress.iter().any(|event| event.stage == "Rebasing"));
    assert_eq!(
        f.git(repo, ["log", "--reverse", "--format=%s", "base..HEAD"]),
        b"B\nA\n"
    );
    assert_eq!(
        f.git(repo, ["diff", "--name-only", "HEAD^", "HEAD"]),
        b"a\nc\n"
    );
    assert_eq!(f.git(repo, ["show", "HEAD:c"]), b"c\n");
    assert!(f.git(repo, ["status", "--porcelain"]).is_empty());
}

#[test]
fn external_merge_is_scoped_to_its_worktree_and_can_continue_after_staging() {
    let f = GitFixture::new();
    let repo = &f.repo;
    commit_file(&f, "shared.txt", "base\n", "Base");
    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, "shared.txt", "topic\n", "Topic");
    let topic = f.git(repo, ["rev-parse", "HEAD"]);
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "shared.txt", "main\n", "Main");
    let original = f.git(repo, ["rev-parse", "HEAD"]);
    let linked = f.add_worktree("linked worktree");
    let conflict = f
        .command(&linked)
        .args(["merge", "--no-edit", "topic"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());

    assert_eq!(Worktree::discover(repo).unwrap().operation().unwrap(), None);
    let tree = Worktree::discover(&linked).unwrap();
    let operation = tree.operation().unwrap().unwrap();
    assert_eq!(operation.kind, OperationKind::Merge);
    assert_eq!(operation.conflicts, 1);
    assert!(operation.can_abort());
    assert!(!operation.can_continue());
    assert!(tree.prepare_recovery(RecoveryAction::Continue).is_err());

    let abort = tree.prepare_recovery(RecoveryAction::Abort).unwrap();
    fs::write(linked.join("shared.txt"), b"resolved\n").unwrap();
    f.git(&linked, ["add", "--", "shared.txt"]);
    let (queue, _) = RefreshQueue::channel();
    assert!(matches!(
        abort.execute(&queue, |_| {}),
        Err(WriteError::Stale)
    ));
    assert!(tree.operation().unwrap().unwrap().can_continue());
    assert_eq!(
        tree.prepare_recovery(RecoveryAction::Continue)
            .unwrap()
            .execute(&queue, |_| {})
            .unwrap(),
        None
    );
    assert_eq!(f.git(&linked, ["rev-parse", "HEAD^1"]), original);
    assert_eq!(f.git(&linked, ["rev-parse", "HEAD^2"]), topic);
    assert_eq!(f.git(&linked, ["show", "HEAD:shared.txt"]), b"resolved\n");
    assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), original);
    assert!(queue.drain().worktrees.contains(&tree));
}

#[test]
fn reopening_recovers_an_external_merge_after_discarding_abort_confirmation() {
    let f = GitFixture::new();
    let repo = &f.repo;
    commit_file(&f, "shared.txt", "base\n", "Base");
    f.git(repo, ["switch", "-c", "topic"]);
    f.git(repo, ["rm", "shared.txt"]);
    f.git(repo, ["commit", "-m", "Delete on topic"]);
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "shared.txt", "main\n", "Main");
    let snapshot = || {
        (
            f.git(repo, ["rev-parse", "HEAD"]),
            f.git(repo, ["ls-files", "--stage", "-z"]),
            fs::read(repo.join("shared.txt")).unwrap(),
        )
    };
    let original = snapshot();
    let output = f.command(repo).args(["merge", "topic"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let conflicted = snapshot();
    let operation = {
        let tree = Worktree::discover(repo).unwrap();
        let operation = tree.operation().unwrap().unwrap();
        assert!(!operation.can_continue());
        drop(tree.prepare_recovery(RecoveryAction::Abort).unwrap());
        operation
    };
    assert_eq!(snapshot(), conflicted);

    let reopened = Worktree::discover(repo).unwrap();
    assert_eq!(reopened.operation().unwrap(), Some(operation));
    let (queue, _) = RefreshQueue::channel();
    assert_eq!(
        reopened
            .prepare_recovery(RecoveryAction::Abort)
            .unwrap()
            .execute(&queue, |_| {})
            .unwrap(),
        None
    );
    assert_eq!(snapshot(), original);
}

#[test]
fn rebase_and_mailbox_conflicts_restore_their_original_head_on_abort() {
    let f = GitFixture::new();
    let repo = &f.repo;
    commit_file(&f, "shared.txt", "base\n", "Base");
    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, "shared.txt", "topic\n", "Topic");
    let topic = f.git(repo, ["rev-parse", "HEAD"]);
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "shared.txt", "main\n", "Main");
    let main = f.git(repo, ["rev-parse", "HEAD"]);
    f.git(repo, ["switch", "topic"]);

    let tree = Worktree::discover(repo).unwrap();
    let (queue, _) = RefreshQueue::channel();
    let abort = |kind, head, contents| {
        assert_eq!(
            tree.operation().unwrap(),
            Some(Operation {
                kind,
                progress: Some(OperationProgress {
                    current: 1,
                    total: 1
                }),
                conflicts: 1,
            })
        );
        assert_eq!(
            tree.prepare_recovery(RecoveryAction::Abort)
                .unwrap()
                .execute(&queue, |_| {})
                .unwrap(),
            None
        );
        assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(repo.join("shared.txt")).unwrap(), contents);
        assert!(f.git(repo, ["status", "--porcelain"]).is_empty());
    };

    let rebase = tree
        .prepare_operation(OperationRequest::Rebase("main".into()))
        .unwrap();
    assert!(matches!(
        rebase.execute(&queue, |_| {}),
        Err(WriteError::Git(_))
    ));
    assert!(queue.drain().worktrees.contains(&tree));
    abort(OperationKind::Rebase, topic.clone(), b"topic\n".as_slice());

    let conflict = f
        .command(repo)
        .args(["rebase", "--apply", "main"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    abort(OperationKind::Rebase, topic, b"topic\n");

    let patch = f.root().join("topic.patch");
    fs::write(
        &patch,
        f.git(repo, ["format-patch", "-1", "--stdout", "topic"]),
    )
    .unwrap();
    f.git(repo, ["switch", "main"]);
    let conflict = f
        .command(repo)
        .args(["am", "--3way", "--"])
        .arg(&patch)
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    abort(OperationKind::ApplyMailbox, main, b"main\n");

    f.git(repo, ["switch", "--orphan", "empty"]);
    let conflict = f
        .command(repo)
        .args(["am", "--3way", "--"])
        .arg(patch)
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert_eq!(
        tree.operation().unwrap().unwrap().kind,
        OperationKind::ApplyMailbox
    );
    assert_eq!(
        tree.prepare_recovery(RecoveryAction::Abort)
            .unwrap()
            .execute(&queue, |_| {})
            .unwrap(),
        None
    );
    assert_eq!(
        f.git(repo, ["status", "--porcelain=v2", "--branch"]),
        b"# branch.oid (initial)\n# branch.head empty\n"
    );
}

#[test]
fn external_single_pick_and_revert_are_recoverable_with_both_ref_formats() {
    for reftable in [false, true] {
        let f = GitFixture::new();
        let repo = &f.repo;
        if reftable {
            let help = f.command(repo).args(["refs", "-h"]).output().unwrap();
            if !String::from_utf8_lossy(&help.stdout).contains("migrate")
                && !String::from_utf8_lossy(&help.stderr).contains("migrate")
            {
                continue;
            }
            f.git(repo, ["refs", "migrate", "--ref-format=reftable"]);
        }
        commit_file(&f, "file", "base\n", "Base");
        f.git(repo, ["branch", "base"]);
        f.git(repo, ["switch", "-c", "topic"]);
        commit_file(&f, "file", "topic\n", "Topic");
        f.git(repo, ["switch", "main"]);
        commit_file(&f, "file", "main\n", "Main");
        f.git(repo, ["branch", "CHERRY_PICK_HEAD"]);
        f.git(repo, ["branch", "REVERT_HEAD"]);
        let original = f.git(repo, ["rev-parse", "HEAD"]);
        let tree = Worktree::discover(repo).unwrap();
        let (queue, _) = RefreshQueue::channel();
        assert_eq!(tree.operation().unwrap(), None);
        for (command, target, kind) in [
            ("cherry-pick", "topic", OperationKind::CherryPick),
            ("revert", "base", OperationKind::Revert),
        ] {
            let conflict = f
                .command(repo)
                .args([command, "--no-edit", target])
                .output()
                .unwrap();
            assert!(!conflict.status.success());
            assert_eq!(tree.operation().unwrap().unwrap().kind, kind);
            assert_eq!(
                tree.prepare_recovery(RecoveryAction::Abort)
                    .unwrap()
                    .execute(&queue, |_| {})
                    .unwrap(),
                None
            );
            assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), original);
            assert_eq!(fs::read(repo.join("file")).unwrap(), b"main\n");
        }
    }
}

#[test]
fn history_operations_and_rebase_abort_preserve_ignored_drafts_in_their_way() {
    let f = GitFixture::new();
    let repo = &f.repo;
    let draft = repo.join("protected");
    commit_file(&f, "file", "base\n", "Base");
    f.git(repo, ["switch", "-c", "topic"]);
    commit_file(&f, "file", "topic\n", "Conflicting change");
    commit_file(&f, "protected", "historical\n", "Add protected path");
    f.git(repo, ["branch", "added"]);
    f.git(repo, ["switch", "-c", "removed"]);
    f.git(repo, ["rm", "--", "protected"]);
    f.git(repo, ["commit", "-m", "Remove protected path"]);
    f.git(repo, ["switch", "main"]);
    commit_file(&f, "file", "main\n", "Main");
    let main = f.git(repo, ["rev-parse", "HEAD"]);
    let tree = Worktree::discover(repo).unwrap();
    let exclude = tree.git_dir.join("info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(exclude, b"protected\n").unwrap();
    let (queue, _) = RefreshQueue::channel();
    let requests = [
        OperationRequest::Merge("topic".into()),
        OperationRequest::Rebase("topic".into()),
        OperationRequest::InteractiveRebase("topic".into()),
        OperationRequest::CherryPick {
            commit: "added".into(),
            mainline: None,
        },
        OperationRequest::Revert {
            commit: "removed".into(),
            mainline: None,
        },
    ];
    let plans: Vec<_> = requests
        .iter()
        .map(|request| tree.prepare_operation(request.clone()).unwrap())
        .collect();
    fs::write(&draft, b"ignored draft\n").unwrap();
    for (request, plan) in requests.into_iter().zip(plans) {
        assert!(matches!(
            plan.execute(&queue, |_| {}),
            Err(WriteError::Git(_))
        ));
        assert!(tree.prepare_operation(request).is_err());
        assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), main);
        assert_eq!(fs::read(&draft).unwrap(), b"ignored draft\n");
        assert_eq!(tree.operation().unwrap(), None);
    }
    fs::rename(&draft, f.root().join("draft-before-rebase")).unwrap();

    f.git(repo, ["switch", "topic"]);
    let topic = f.git(repo, ["rev-parse", "HEAD"]);
    let conflict = f.command(repo).args(["rebase", "main"]).output().unwrap();
    assert!(!conflict.status.success());
    assert!(!draft.exists());
    let abort = tree.prepare_recovery(RecoveryAction::Abort).unwrap();
    fs::write(&draft, b"new ignored draft\n").unwrap();
    assert!(matches!(
        abort.execute(&queue, |_| {}),
        Err(WriteError::Git(_))
    ));
    assert_eq!(fs::read(&draft).unwrap(), b"new ignored draft\n");
    assert_eq!(
        tree.operation().unwrap().unwrap().kind,
        OperationKind::Rebase
    );
    fs::rename(&draft, f.root().join("draft-during-rebase")).unwrap();
    assert_eq!(abort.execute(&queue, |_| {}).unwrap(), None);
    assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), topic);
    assert_eq!(fs::read(draft).unwrap(), b"historical\n");
}

#[test]
fn hard_reset_rechecks_tracked_content_and_late_ignored_paths() {
    let f = GitFixture::new();
    let repo = &f.repo;
    commit_file(&f, ".gitignore", "protected.txt\n", "Ignore drafts");
    commit_file(&f, "tracked.txt", "original\n", "Original");
    fs::write(repo.join("protected.txt"), b"historical\n").unwrap();
    f.git(repo, ["add", "-f", "--", "protected.txt"]);
    f.git(repo, ["commit", "-m", "Historical file"]);
    f.git(repo, ["rm", "--", "protected.txt"]);
    f.git(repo, ["commit", "-m", "Remove historical file"]);
    let head = f.git(repo, ["rev-parse", "HEAD"]);
    let tree = Worktree::discover(repo).unwrap();
    let (queue, _) = RefreshQueue::channel();
    let prepare = || {
        tree.prepare_operation(OperationRequest::Reset {
            target: "HEAD^".into(),
            mode: ResetMode::Hard,
        })
    };

    let tracked = repo.join("tracked.txt");
    fs::write(&tracked, b"draft one\n").unwrap();
    let status = f.git(repo, ["status", "--porcelain", "-z"]);
    drop(prepare().unwrap());
    assert_eq!(f.git(repo, ["status", "--porcelain", "-z"]), status);
    assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(&tracked).unwrap(), b"draft one\n");

    let stale = prepare().unwrap();
    fs::write(&tracked, b"draft two\n").unwrap();
    assert_eq!(f.git(repo, ["status", "--porcelain", "-z"]), status);
    assert!(matches!(
        stale.execute(&queue, |_| {}),
        Err(WriteError::Stale)
    ));

    let guarded = prepare().unwrap();
    let ignored = repo.join("protected.txt");
    fs::write(&ignored, b"untracked draft\n").unwrap();
    assert!(matches!(
        guarded.execute(&queue, |_| {}),
        Err(WriteError::Git(_))
    ));
    assert!(prepare().is_err());
    assert_eq!(f.git(repo, ["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(tracked).unwrap(), b"draft two\n");
    assert_eq!(fs::read(ignored).unwrap(), b"untracked draft\n");
}
