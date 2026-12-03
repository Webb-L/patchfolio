use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use patchfolio::git::{
    Mode,
    maintenance::{
        MaintenanceBlock, MaintenanceOutcome, MaintenancePhase, MaintenanceState, MaintenanceTask,
    },
    repository::{RefreshQueue, Worktree, WriteError, WriteScope},
};

use crate::support::GitFixture;

const FILES: [&str; 3] = ["tracked.txt", "untracked.txt", "ignored.cache"];

struct MaintenanceFixture {
    git: GitFixture,
    tree: Worktree,
    peer: Worktree,
    refresh: RefreshQueue,
}

impl MaintenanceFixture {
    fn new() -> Self {
        let git = GitFixture::new();
        fs::write(git.repo.join(".gitignore"), "*.cache\n").unwrap();
        fs::write(git.repo.join(FILES[0]), "committed").unwrap();
        git.git(&git.repo, ["add", "--", "."]);
        git.git(&git.repo, ["commit", "-m", "Track a file"]);
        git.git(&git.repo, ["tag", "-a", "kept", "-m", "Keep this tag"]);
        let peer = git.add_worktree("peer");
        let tree = Worktree::discover(&git.repo).unwrap();
        let peer = Worktree::discover(&peer).unwrap();
        let refresh = RefreshQueue::channel().0;
        for (worktree, prefix) in [(&tree, "main"), (&peer, "peer")] {
            let path = &worktree.root_path;
            fs::write(path.join(FILES[0]), format!("{prefix} staged")).unwrap();
            git.git(path, ["add", "--", FILES[0]]);
            for (file, suffix) in FILES.into_iter().zip(["local", "untracked", "ignored"]) {
                fs::write(path.join(file), format!("{prefix} {suffix}")).unwrap();
            }
        }
        Self {
            git,
            tree,
            peer,
            refresh,
        }
    }

    fn state(&self) -> MaintenanceState {
        MaintenanceState::read(&self.tree, Mode::OfflineRead).unwrap()
    }

    fn run(&self, task: MaintenanceTask) -> MaintenanceOutcome {
        self.state().apply(task, &self.refresh, |_| {}).unwrap()
    }

    fn git(&self, args: &[&str]) -> Vec<u8> {
        self.git.git(&self.git.repo, args)
    }

    fn local_state(&self, tree: &Worktree) -> Vec<Vec<u8>> {
        let files = FILES.map(|name| fs::read(tree.root_path.join(name)).unwrap());
        let status = self.git.git(
            &tree.root_path,
            [
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--ignored",
            ],
        );
        Vec::from_iter(
            [fs::read(tree.git_dir.join("index")).unwrap(), status]
                .into_iter()
                .chain(files),
        )
    }
}

fn oid(output: Vec<u8>) -> String {
    String::from_utf8(output).unwrap().trim_end().to_owned()
}

fn loose_path(tree: &Worktree, oid: &str) -> PathBuf {
    tree.common_git_dir
        .join("objects")
        .join(&oid[..2])
        .join(&oid[2..])
}

#[test]
fn maintenance_preserves_refs_reflogs_indexes_objects_and_all_registrations() {
    let f = MaintenanceFixture::new();
    let expired = f.git.add_worktree("expired-registration");
    fs::remove_dir_all(&expired).unwrap();
    let recovery = oid(f.git(&["hash-object", "-w", FILES[1]]));
    let recovery_commit = oid(f.git(&[
        "commit-tree",
        "HEAD^{tree}",
        "-m",
        "Recoverable only from reflog",
    ]));
    f.git(&["branch", "recovery", &recovery_commit]);
    f.git(&["branch", "-f", "recovery", "HEAD"]);
    for key in [
        "gc.reflogExpire",
        "gc.reflogExpireUnreachable",
        "gc.pruneExpire",
        "gc.worktreePruneExpire",
    ] {
        f.git(&["config", key, "now"]);
    }
    for key in [
        "maintenance.gc.enabled",
        "maintenance.reflog-expire.enabled",
        "maintenance.worktree-prune.enabled",
        "maintenance.prefetch.enabled",
    ] {
        f.git(&["config", key, "true"]);
    }
    let hook = "echo ran > maintenance-hook-invoked";
    f.git(&[
        "config",
        "hook.fixture-audit.event",
        "reference-transaction",
    ]);
    f.git(&["config", "hook.fixture-audit.command", hook]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let traditional = f.tree.common_git_dir.join("hooks/reference-transaction");
        fs::create_dir_all(traditional.parent().unwrap()).unwrap();
        fs::write(&traditional, format!("#!/bin/sh\n{hook}\n")).unwrap();
        fs::set_permissions(traditional, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let refs = f.git(&["for-each-ref", "--format=%(refname) %(objectname)"]);
    let reflogs = f.git(&["reflog", "--all", "--format=%gD %H %gs"]);
    let registrations = f.git(&["worktree", "list", "--porcelain", "-z"]);
    let main = f.local_state(&f.tree);
    let peer = f.local_state(&f.peer);

    let state = MaintenanceState::read(&f.peer, Mode::OfflineRead).unwrap();
    // Git can report a different spelling of the temporary directory for this missing path.
    assert!(
        state
            .worktrees()
            .iter()
            .any(|entry| entry.path.file_name() == expired.file_name() && entry.prunable),
        "expected a prunable registration for {expired:?} in {:?}",
        String::from_utf8_lossy(&registrations),
    );
    for task in MaintenanceTask::ALL {
        assert_eq!(
            state.apply(task, &f.refresh, |_| {}).unwrap(),
            MaintenanceOutcome::Completed,
            "{task:?}"
        );
    }
    // A second run may remove the loose copy only after it is already packed.
    assert_eq!(
        f.run(MaintenanceTask::LooseObjects),
        MaintenanceOutcome::Completed
    );
    assert!(!loose_path(&f.tree, &recovery).exists());
    assert!(f.tree.common_git_dir.join("packed-refs").is_file());
    assert!(
        f.tree
            .common_git_dir
            .join("objects/info/commit-graphs/commit-graph-chain")
            .is_file()
    );
    assert_eq!(f.git(&["cat-file", "blob", &recovery]), b"main untracked");
    assert_eq!(f.git(&["cat-file", "-t", &recovery_commit]), b"commit\n");
    assert_eq!(
        f.git(&["for-each-ref", "--format=%(refname) %(objectname)"]),
        refs
    );
    assert_eq!(f.git(&["reflog", "--all", "--format=%gD %H %gs"]), reflogs);
    assert_eq!(
        f.git(&["worktree", "list", "--porcelain", "-z"]),
        registrations
    );
    assert_eq!(f.local_state(&f.tree), main);
    assert_eq!(f.local_state(&f.peer), peer);
    assert!(!f.tree.root_path.join("maintenance-hook-invoked").exists());
}

#[test]
fn maintenance_refuses_a_replacement_repository_at_the_same_path() {
    let git = GitFixture::new();
    let tree = Worktree::discover(&git.repo).unwrap();
    let state = MaintenanceState::read(&tree, Mode::OfflineRead).unwrap();
    fs::rename(&git.repo, git.root().join("reviewed-repo")).unwrap();
    fs::create_dir(&git.repo).unwrap();
    git.git(&git.repo, ["init", "--template=", "-b", "main"]);
    assert_eq!(Worktree::discover(&git.repo).unwrap(), tree);
    assert!(matches!(
        state.apply(
            MaintenanceTask::PackRefs,
            &RefreshQueue::channel().0,
            |_| {}
        ),
        Err(WriteError::Stale)
    ));
    assert!(!tree.common_git_dir.join("packed-refs").exists());
}

#[test]
fn maintenance_rechecks_external_state_and_recognizes_gits_zero_exit_skip() {
    let f = MaintenanceFixture::new();
    let state = f.state();
    let operation = f.peer.git_dir.join("MERGE_HEAD");
    fs::write(&operation, f.git(&["rev-parse", "HEAD"])).unwrap();
    assert_eq!(
        state
            .apply(MaintenanceTask::PackRefs, &f.refresh, |_| {})
            .unwrap(),
        MaintenanceOutcome::Busy(MaintenanceBlock::Operation(f.peer.root_path.clone()))
    );
    fs::remove_file(operation).unwrap();
    for lock in [
        f.peer.git_dir.join("index.lock"),
        f.tree.common_git_dir.join("refs/heads/main.lock"),
        f.tree.common_git_dir.join("objects/maintenance.lock"),
    ] {
        fs::write(&lock, []).unwrap();
        assert_eq!(
            state
                .apply(MaintenanceTask::PackRefs, &f.refresh, |phase| {
                    assert_ne!(phase, MaintenancePhase::Running);
                })
                .unwrap(),
            MaintenanceOutcome::Busy(MaintenanceBlock::GitLock(lock.clone()))
        );
        if lock.ends_with(Path::new("objects/maintenance.lock")) {
            let output = f
                .git
                .command(&f.git.repo)
                .env("LC_ALL", "C")
                .args(["maintenance", "run", "--no-quiet", "--task=pack-refs"])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("skipping maintenance"));
        }
        assert!(lock.is_file());
        fs::remove_file(lock).unwrap();
    }
    assert!(!f.tree.common_git_dir.join("packed-refs").exists());
    f.git.add_worktree("new-peer");
    assert!(matches!(
        state.apply(MaintenanceTask::PackRefs, &f.refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    assert_eq!(
        f.run(MaintenanceTask::PackRefs),
        MaintenanceOutcome::Completed
    );
}

#[test]
fn maintenance_and_linked_worktree_writes_exclude_each_other() {
    let f = MaintenanceFixture::new();
    let state = f.state();
    f.peer
        .selection(())
        .write(
            WriteScope::Worktree,
            &f.refresh,
            |_| Ok(()),
            |_| {
                assert_eq!(
                    f.run(MaintenanceTask::PackRefs),
                    MaintenanceOutcome::Busy(MaintenanceBlock::AppWrite)
                );
                Ok(())
            },
        )
        .unwrap();

    thread::scope(|scope| {
        let (enter, entered) = channel();
        let (resume, finish) = channel();
        let (attempt, attempted) = channel();
        let (done, completed) = channel();
        let refresh = &f.refresh;
        let peer = &f.peer;
        scope.spawn(move || {
            assert_eq!(
                state
                    .apply(MaintenanceTask::PackRefs, refresh, |phase| {
                        if phase == MaintenancePhase::Running {
                            enter.send(()).unwrap();
                            finish.recv().unwrap();
                        }
                    })
                    .unwrap(),
                MaintenanceOutcome::Completed
            );
        });
        entered.recv().unwrap();
        scope.spawn(move || {
            attempt.send(()).unwrap();
            peer.selection(())
                .write(
                    WriteScope::Worktree,
                    refresh,
                    |_| Ok(()),
                    |_| {
                        done.send(()).unwrap();
                        Ok(())
                    },
                )
                .unwrap();
        });
        attempted.recv().unwrap();
        let blocked = completed.recv_timeout(Duration::from_millis(100));
        resume.send(()).unwrap();
        assert_eq!(blocked, Err(RecvTimeoutError::Timeout));
        completed.recv().unwrap();
    });
}

#[test]
fn loose_object_maintenance_keeps_objects_borrowed_from_an_alternate() {
    let donor = GitFixture::new();
    let f = MaintenanceFixture::new();
    fs::write(donor.repo.join("borrowed"), "borrowed contents").unwrap();
    donor.git(&donor.repo, ["add", "borrowed"]);
    donor.git(&donor.repo, ["commit", "-m", "Donor object"]);
    let object = oid(donor.git(&donor.repo, ["rev-parse", "HEAD:borrowed"]));
    donor.git(&donor.repo, ["repack", "-ad"]);
    fs::write(f.git.repo.join("borrowed"), "borrowed contents").unwrap();
    assert_eq!(oid(f.git(&["hash-object", "-w", "borrowed"])), object);
    let local = loose_path(&f.tree, &object);
    let original = fs::read(&local).unwrap();
    let alternate = f.tree.common_git_dir.join("objects/info/alternates");
    let state = f.state();
    fs::write(
        &alternate,
        format!("{}\n", donor.repo.join(".git/objects").display()),
    )
    .unwrap();
    assert_eq!(
        state
            .apply(MaintenanceTask::LooseObjects, &f.refresh, |_| {})
            .unwrap(),
        MaintenanceOutcome::Unavailable(MaintenanceBlock::Alternates(alternate.clone()))
    );
    assert_eq!(fs::read(&local).unwrap(), original);
    assert_eq!(
        f.run(MaintenanceTask::PackRefs),
        MaintenanceOutcome::Completed
    );
    #[cfg(unix)]
    {
        fs::remove_file(alternate).unwrap();
        let packs = f.tree.common_git_dir.join("objects/pack");
        for entry in fs::read_dir(donor.repo.join(".git/objects/pack")).unwrap() {
            let entry = entry.unwrap();
            std::os::unix::fs::symlink(entry.path(), packs.join(entry.file_name())).unwrap();
        }
        assert!(matches!(
            f.run(MaintenanceTask::LooseObjects),
            MaintenanceOutcome::Unavailable(MaintenanceBlock::SharedObjects(path)) if path.starts_with(packs)
        ));
        assert_eq!(fs::read(local).unwrap(), original);
    }
    assert_eq!(
        donor.git(&donor.repo, ["cat-file", "blob", &object]),
        b"borrowed contents"
    );
}
