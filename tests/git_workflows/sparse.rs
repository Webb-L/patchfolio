use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use patchfolio::git::{
    Mode,
    repository::{RefreshQueue, Worktree, WriteError},
    sparse::{SparseChange, SparseFailure, SparseMode, SparseState},
};

use crate::support::GitFixture;

struct SparseFixture {
    git: GitFixture,
    tree: Worktree,
    peer: PathBuf,
}

impl SparseFixture {
    fn new() -> Self {
        let git = GitFixture::new();
        for (path, content) in [
            (".gitignore", "*.cache\n"),
            (".gitattributes", "right/restore.txt filter=sparse-test\n"),
            ("root.txt", "root\n"),
            ("left/ancestor.txt", "ancestor\n"),
            ("left/[keep]/keep.txt", "left\n"),
            ("left/k/sibling.txt", "sibling\n"),
            ("right/restore.txt", "right\n"),
        ] {
            let path = git.repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git.git(&git.repo, ["add", "--", "."]);
        git.git(&git.repo, ["commit", "-m", "Sparse fixture"]);
        let peer = git.add_worktree("peer");
        let tree = Worktree::discover(&git.repo).unwrap();
        Self { git, tree, peer }
    }

    fn state(&self) -> SparseState {
        SparseState::read(&self.tree, Mode::OfflineRead).unwrap()
    }

    fn git(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Vec<u8> {
        self.git.git(&self.tree.root_path, args)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tree.root_path.join(name)
    }

    fn apply(&self, change: SparseChange) -> SparseState {
        let plan = self.state().plan(change, Mode::OfflineRead).unwrap();
        assert!(plan.blockers().is_empty(), "{:?}", plan.blockers());
        let outcome = plan.apply(true, &RefreshQueue::channel().0).unwrap();
        outcome.result.unwrap();
        outcome.state.unwrap()
    }
}

fn directories(paths: &[&str]) -> SparseChange {
    SparseChange::Directories(paths.iter().map(PathBuf::from).collect())
}

#[test]
fn sparse_scope_preserves_roots_ancestors_and_the_other_worktree() {
    let f = SparseFixture::new();
    let peer_index = f.git.git(&f.peer, ["ls-files", "-t", "-z"]);
    let baseline = f.state();
    assert_eq!(baseline.mode(), SparseMode::Disabled);
    let plan = baseline
        .plan(directories(&["left/[keep]"]), Mode::OfflineRead)
        .unwrap();
    assert!(plan.migrates_config());
    let refused = plan.apply(false, &RefreshQueue::channel().0).unwrap();
    assert!(refused.result.is_err());
    assert_eq!(refused.state.unwrap().mode(), SparseMode::Disabled);

    let active = f.apply(directories(&["left/[keep]"]));
    assert_eq!(active.mode(), SparseMode::Cone);
    assert!(active.directories().contains(Path::new("left/[keep]")));
    assert_eq!(f.git(["sparse-checkout", "list"]), b"left/[keep]\n");
    for name in ["root.txt", "left/ancestor.txt", "left/[keep]/keep.txt"] {
        assert!(f.path(name).is_file(), "{name}");
    }
    assert!(!f.path("left/k/sibling.txt").exists());
    assert!(!f.path("right/restore.txt").exists());

    f.apply(directories(&["left", "right"]));
    assert!(f.path("left/k/sibling.txt").is_file());
    assert!(f.path("right/restore.txt").is_file());
    assert_eq!(f.apply(SparseChange::Disable).mode(), SparseMode::Disabled);
    assert_eq!(f.git(["ls-files", "-t", "-z"]), peer_index);
    assert_eq!(f.git.git(&f.peer, ["ls-files", "-t", "-z"]), peer_index);
    assert_eq!(
        fs::read(f.peer.join("right/restore.txt")).unwrap(),
        b"right\n"
    );
    let peer = Worktree::discover(&f.peer).unwrap();
    assert_eq!(
        SparseState::read(&peer, Mode::OfflineRead).unwrap().mode(),
        SparseMode::Disabled
    );
    assert!(!peer.git_dir.join("config.worktree").exists());
}

#[test]
fn sparse_narrowing_and_disabling_keep_local_files_and_directories() {
    let f = SparseFixture::new();
    f.apply(directories(&["left", "right"]));
    for (path, bytes) in [
        ("right/restore.txt", b"modified".as_slice()),
        ("right/local.txt", b"untracked"),
        ("right/data.cache", b"ignored"),
    ] {
        fs::write(f.path(path), bytes).unwrap();
    }
    let plan = f
        .state()
        .plan(directories(&["left"]), Mode::OfflineRead)
        .unwrap();
    for path in ["right/restore.txt", "right/local.txt", "right/data.cache"] {
        assert!(
            plan.blockers()
                .iter()
                .any(|item| item.path() == Some(Path::new(path))),
            "{path}: {:?}",
            plan.blockers()
        );
    }
    assert!(
        plan.apply(true, &RefreshQueue::channel().0)
            .unwrap()
            .result
            .is_err()
    );
    assert_eq!(fs::read(f.path("right/restore.txt")).unwrap(), b"modified");
    assert_eq!(fs::read(f.path("right/local.txt")).unwrap(), b"untracked");
    assert_eq!(fs::read(f.path("right/data.cache")).unwrap(), b"ignored");

    f.git(["restore", "--", "right/restore.txt"]);
    fs::remove_file(f.path("right/local.txt")).unwrap();
    fs::remove_file(f.path("right/data.cache")).unwrap();
    f.apply(directories(&["left"]));
    fs::create_dir_all(f.path("right/restore.txt")).unwrap();
    fs::write(f.path("right/restore.txt/local"), b"inside").unwrap();
    let plan = f
        .state()
        .plan(SparseChange::Disable, Mode::OfflineRead)
        .unwrap();
    assert!(
        plan.blockers()
            .iter()
            .any(|item| item.path() == Some(Path::new("right/restore.txt")))
    );
    assert!(
        plan.apply(true, &RefreshQueue::channel().0)
            .unwrap()
            .result
            .is_err()
    );
    assert_eq!(
        fs::read(f.path("right/restore.txt/local")).unwrap(),
        b"inside"
    );
    fs::remove_dir_all(f.path("right/restore.txt")).unwrap();
    fs::write(f.path("right/restore.txt"), b"same name").unwrap();
    let plan = f
        .state()
        .plan(SparseChange::Disable, Mode::OfflineRead)
        .unwrap();
    assert!(
        plan.blockers()
            .iter()
            .any(|item| item.path() == Some(Path::new("right/restore.txt")))
    );
    assert_eq!(fs::read(f.path("right/restore.txt")).unwrap(), b"same name");
    fs::remove_file(f.path("right/restore.txt")).unwrap();
    f.apply(SparseChange::Disable);
    assert_eq!(fs::read(f.path("right/restore.txt")).unwrap(), b"right\n");
}

#[test]
fn sparse_custom_rules_require_confirmation_and_external_rule_edits_make_it_stale() {
    let f = SparseFixture::new();
    f.git(["sparse-checkout", "set", "--no-cone", "/root.txt", "/left/"]);
    let state = f.state();
    assert_eq!(state.mode(), SparseMode::Custom);
    assert_eq!(state.rules(), Some(b"/root.txt\n/left/\n".as_slice()));
    let plan = state
        .plan(directories(&["left"]), Mode::OfflineRead)
        .unwrap();
    assert!(plan.replaces_custom_rules());
    let denied = plan.apply(false, &RefreshQueue::channel().0).unwrap();
    assert!(denied.result.is_err());
    assert_eq!(denied.state.unwrap().mode(), SparseMode::Custom);
    fs::write(f.tree.git_dir.join("info/sparse-checkout"), b"/left/\n").unwrap();
    assert!(matches!(
        plan.apply(true, &RefreshQueue::channel().0),
        Err(WriteError::Stale)
    ));
    assert_eq!(f.state().rules(), Some(b"/left/\n".as_slice()));
}

#[test]
fn sparse_migration_does_not_activate_dormant_peer_settings() {
    let f = SparseFixture::new();
    let peer = Worktree::discover(&f.peer).unwrap();
    let dormant = peer.git_dir.join("config.worktree");
    fs::write(&dormant, b"[core]\n\tsparseCheckout = true\n").unwrap();
    let plan = f
        .state()
        .plan(directories(&["left"]), Mode::OfflineRead)
        .unwrap();
    assert!(!plan.blockers().is_empty());
    assert!(
        plan.apply(true, &RefreshQueue::channel().0)
            .unwrap()
            .result
            .is_err()
    );
    assert_eq!(
        fs::read(dormant).unwrap(),
        b"[core]\n\tsparseCheckout = true\n"
    );
    assert!(f.path("right/restore.txt").is_file());
    assert_eq!(
        SparseState::read(&peer, Mode::OfflineRead).unwrap().mode(),
        SparseMode::Disabled
    );
}

#[test]
fn sparse_rechecks_a_new_collision_after_preview() {
    let f = SparseFixture::new();
    f.apply(directories(&["left"]));
    let plan = f
        .state()
        .plan(SparseChange::Disable, Mode::OfflineRead)
        .unwrap();
    assert!(plan.blockers().is_empty());
    fs::create_dir(f.path("right")).unwrap();
    fs::write(f.path("right/restore.txt"), b"new local file").unwrap();
    let outcome = plan.apply(true, &RefreshQueue::channel().0).unwrap();
    let Err(SparseFailure::Blocked(blockers)) = outcome.result else {
        panic!("expected a new collision after preview");
    };
    assert!(
        blockers
            .iter()
            .any(|item| item.path() == Some(Path::new("right/restore.txt")))
    );
    assert_eq!(outcome.state.unwrap().mode(), SparseMode::Cone);
    assert_eq!(
        fs::read(f.path("right/restore.txt")).unwrap(),
        b"new local file"
    );
}

#[test]
fn sparse_can_restore_skip_worktree_entries_after_an_external_disable() {
    let f = SparseFixture::new();
    f.apply(directories(&["left", "right"]));
    f.apply(directories(&["left"]));
    f.git(["config", "--worktree", "core.sparseCheckout", "false"]);
    let state = f.state();
    assert_eq!(state.mode(), SparseMode::Disabled);
    assert!(state.can_disable());
    let restored = f.apply(SparseChange::Disable);
    assert!(!restored.can_disable());
    assert_eq!(fs::read(f.path("right/restore.txt")).unwrap(), b"right\n");
}

#[test]
fn sparse_write_keeps_another_sparse_worktree_and_its_own_sparse_index_setting() {
    let f = SparseFixture::new();
    f.git(["sparse-checkout", "set", "--sparse-index", "left"]);
    let index = f.git(["ls-files", "-t", "-z"]);
    let peer = Worktree::discover(&f.peer).unwrap();
    let peer_state = SparseState::read(&peer, Mode::OfflineRead).unwrap();
    let plan = peer_state
        .plan(directories(&["right"]), Mode::OfflineRead)
        .unwrap();
    assert!(!plan.migrates_config());
    assert!(plan.blockers().is_empty(), "{:?}", plan.blockers());
    plan.apply(true, &RefreshQueue::channel().0)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(f.git(["ls-files", "-t", "-z"]), index);
    assert_eq!(f.git(["sparse-checkout", "list"]), b"left\n");
    assert_eq!(f.git.git(&f.peer, ["sparse-checkout", "list"]), b"right\n");
    assert!(!f.peer.join("left/[keep]/keep.txt").exists());
    assert!(f.path("left/[keep]/keep.txt").is_file());
    f.apply(directories(&["left", "right"]));
    assert_eq!(
        f.git(["config", "--worktree", "--get", "index.sparse"]),
        b"true\n"
    );
    assert_eq!(f.git.git(&f.peer, ["sparse-checkout", "list"]), b"right\n");
}

#[test]
fn sparse_rejects_a_replaced_tracked_file_even_with_identical_bytes() {
    let f = SparseFixture::new();
    let plan = f
        .state()
        .plan(directories(&["left"]), Mode::OfflineRead)
        .unwrap();
    assert!(plan.blockers().is_empty());
    let replacement = f.git.root().join("replacement");
    fs::write(&replacement, fs::read(f.path("right/restore.txt")).unwrap()).unwrap();
    fs::rename(replacement, f.path("right/restore.txt")).unwrap();
    assert!(matches!(
        plan.apply(true, &RefreshQueue::channel().0),
        Err(WriteError::Stale)
    ));
    assert_eq!(fs::read(f.path("right/restore.txt")).unwrap(), b"right\n");
}

#[cfg(unix)]
#[test]
fn sparse_mode_write_failure_reports_the_rules_already_applied() {
    let f = SparseFixture::new();
    f.apply(directories(&["left"]));
    let lock = f.tree.git_dir.join("config.worktree.lock");
    let filter = format!("touch '{}'; cat", lock.display());
    f.git(["config", "filter.sparse-test.smudge", &filter]);
    let plan = f
        .state()
        .plan(directories(&["left", "right"]), Mode::OfflineRead)
        .unwrap();
    assert!(plan.blockers().is_empty(), "{:?}", plan.blockers());
    let outcome = plan.apply(true, &RefreshQueue::channel().0).unwrap();
    assert!(outcome.result.is_err());
    let state = outcome.state.unwrap();
    assert_eq!(state.mode(), SparseMode::Custom);
    assert_eq!(
        state.rules(),
        Some(b"/*\n!/*/\n/left/\n/right/\n".as_slice())
    );
    assert!(f.path("right/restore.txt").is_file());
    assert!(
        f.git(["ls-files", "-t"])
            .split(|byte| *byte == b'\n')
            .all(|line| !line.starts_with(b"S "))
    );
    fs::remove_file(lock).unwrap();
    assert_eq!(
        f.apply(directories(&["left", "right"])).mode(),
        SparseMode::Cone
    );
}
