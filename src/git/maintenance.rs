//! Explicit, offline maintenance of a shared repository.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::repository::{RefreshQueue, Worktree, WorktreeIdentity, WriteError, git_string};
use super::{GitError, GitOutput, Mode, execute};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceTask {
    CommitGraph,
    PackRefs,
    LooseObjects,
}

impl MaintenanceTask {
    pub const ALL: [Self; 3] = [Self::CommitGraph, Self::PackRefs, Self::LooseObjects];

    fn argument(self) -> &'static str {
        match self {
            Self::CommitGraph => "--task=commit-graph",
            Self::PackRefs => "--task=pack-refs",
            Self::LooseObjects => "--task=loose-objects",
        }
    }

    fn run(self, tree: &Worktree) -> Result<GitOutput, GitError> {
        let mut args = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"]
            .map(OsString::from)
            .to_vec();
        let no_hooks = (self == Self::PackRefs)
            .then(tempfile::tempdir)
            .transpose()?;
        if let Some(empty) = &no_hooks {
            // Packing refs uses reference transactions even though their targets do not change.
            let mut hooks_path = OsString::from("core.hooksPath=");
            hooks_path.push(dunce::simplified(empty.path()));
            args.extend([
                "-c".into(),
                hooks_path,
                "-c".into(),
                "hook.reference-transaction.enabled=false".into(),
            ]);
            // Git 2.54 supports configured hooks but only disables them by name.
            let names = read_git(
                tree,
                &[
                    "config",
                    "-z",
                    "--name-only",
                    "--get-regexp",
                    r"^hook\..*\.event$",
                ],
                Mode::OfflineRead,
            )?;
            if names.status.code() != Some(1) {
                for key in names.checked()?.split(|&byte| byte == 0) {
                    if let Some(name) = key.strip_suffix(b".event") {
                        let mut disable = git_string(name)?;
                        disable.push(".enabled=false");
                        args.extend(["-c".into(), disable]);
                    }
                }
            }
        }
        if self == Self::CommitGraph {
            args.extend(["-c".into(), "core.commitGraph=true".into()]);
        }
        args.extend(["maintenance", "run", "--no-quiet", self.argument()].map(OsString::from));
        let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
        execute(&tree.root_path, &args, Mode::OfflineWrite, |_| {})
    }

    fn verify(self, tree: &Worktree) -> Result<(), GitError> {
        let args: &[&str] = match self {
            Self::CommitGraph => &["commit-graph", "verify", "--shallow"],
            Self::PackRefs => &["for-each-ref", "--format=%(objectname) %(refname)"],
            Self::LooseObjects => &["count-objects", "-v"],
        };
        read_git(tree, args, Mode::OfflineRead)?.checked()?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenancePhase {
    Checking,
    Running,
    Verifying,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MaintenanceBlock {
    AppWrite,
    Operation(PathBuf),
    GitLock(PathBuf),
    UnavailableWorktree(PathBuf),
    SharedObjects(PathBuf),
    Alternates(PathBuf),
    CommitGraphDisabled,
    CommitGraphIncompatible,
}

impl MaintenanceBlock {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::AppWrite | Self::Operation(_) | Self::GitLock(_))
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum MaintenanceOutcome {
    Completed,
    Busy(MaintenanceBlock),
    Unavailable(MaintenanceBlock),
}

#[derive(Eq, PartialEq)]
pub struct MaintenanceWorktree {
    pub path: PathBuf,
    pub bare: bool,
    pub prunable: bool,
    pub locked: bool,
    identity: Option<(Worktree, WorktreeIdentity)>,
}

pub struct MaintenanceState {
    tree: Worktree,
    worktrees: Vec<MaintenanceWorktree>,
    blocked: Option<MaintenanceBlock>,
    graph_blocked: Option<MaintenanceBlock>,
    loose_blocked: Option<MaintenanceBlock>,
}

impl MaintenanceState {
    pub fn read(tree: &Worktree, mode: Mode<'_>) -> Result<Self, GitError> {
        let worktrees = registrations(tree, mode)?;
        let blocked = repository_block(tree, &worktrees, mode)?;
        let (graph_blocked, loose_blocked) = if blocked.is_none() {
            (
                task_block(tree, MaintenanceTask::CommitGraph, mode)?,
                task_block(tree, MaintenanceTask::LooseObjects, mode)?,
            )
        } else {
            (None, None)
        };
        Ok(Self {
            tree: tree.clone(),
            worktrees,
            blocked,
            graph_blocked,
            loose_blocked,
        })
    }

    pub fn shared_git_dir(&self) -> &Path {
        &self.tree.common_git_dir
    }

    pub fn worktrees(&self) -> &[MaintenanceWorktree] {
        &self.worktrees
    }

    pub fn repository_blocker(&self) -> Option<&MaintenanceBlock> {
        self.blocked.as_ref()
    }

    pub fn blocker(&self, task: MaintenanceTask) -> Option<&MaintenanceBlock> {
        self.repository_blocker().or(match task {
            MaintenanceTask::CommitGraph => self.graph_blocked.as_ref(),
            MaintenanceTask::PackRefs => None,
            MaintenanceTask::LooseObjects => self.loose_blocked.as_ref(),
        })
    }

    pub fn apply(
        &self,
        task: MaintenanceTask,
        refresh: &RefreshQueue,
        mut phase: impl FnMut(MaintenancePhase),
    ) -> Result<MaintenanceOutcome, WriteError> {
        let related: Vec<_> = self
            .worktrees
            .iter()
            .filter_map(|entry| entry.identity.as_ref().map(|(tree, _)| tree.clone()))
            .collect();
        let mode = Mode::OfflineRead;
        phase(MaintenancePhase::Checking);
        let result = self
            .tree
            .selection(())
            .try_write_group_locked(&related, refresh, |tree| {
                let worktrees = registrations(tree, mode)?;
                if worktrees != self.worktrees {
                    return Err(WriteError::Stale);
                }
                if let Some(block) = repository_block(tree, &worktrees, mode)? {
                    return Ok(blocked(block));
                }
                if let Some(block) = task_block(tree, task, mode)? {
                    return Ok(blocked(block));
                }
                phase(MaintenancePhase::Running);
                let output = task.run(tree)?;
                if maintenance_skipped(&output) {
                    return Ok(MaintenanceOutcome::Busy(MaintenanceBlock::GitLock(
                        tree.common_git_dir.join("objects/maintenance.lock"),
                    )));
                }
                // pack-refs can emit errors while removing duplicate loose refs and exit zero.
                if output.status.success()
                    && output
                        .diagnostic
                        .lines()
                        .any(|line| line.starts_with("error: ") || line.starts_with("fatal: "))
                {
                    return Err(GitError::from(io::Error::other(output.diagnostic)).into());
                }
                output.checked()?;
                phase(MaintenancePhase::Verifying);
                task.verify(tree)?;
                Ok(MaintenanceOutcome::Completed)
            })?;
        Ok(result.unwrap_or(MaintenanceOutcome::Busy(MaintenanceBlock::AppWrite)))
    }
}

fn maintenance_skipped(output: &GitOutput) -> bool {
    // Git 2.43 and later can return success without starting any selected task.
    output.status.success() && output.diagnostic.contains("skipping maintenance")
}

fn blocked(block: MaintenanceBlock) -> MaintenanceOutcome {
    if block.is_busy() {
        MaintenanceOutcome::Busy(block)
    } else {
        MaintenanceOutcome::Unavailable(block)
    }
}

fn registrations(tree: &Worktree, mode: Mode<'_>) -> Result<Vec<MaintenanceWorktree>, GitError> {
    check_cancel(mode)?;
    let mut result = Vec::new();
    for entry in tree.worktrees()? {
        check_cancel(mode)?;
        let worktree = if entry.bare || entry.prunable {
            None
        } else if entry.path == tree.root_path {
            Some(tree.clone())
        } else {
            Worktree::discover(&entry.path).ok().filter(|identity| {
                identity.root_path == entry.path && identity.common_git_dir == tree.common_git_dir
            })
        };
        let identity = worktree
            .map(|worktree| worktree.identity().map(|identity| (worktree, identity)))
            .transpose()?;
        result.push(MaintenanceWorktree {
            path: entry.path,
            bare: entry.bare,
            prunable: entry.prunable,
            locked: entry.locked,
            identity,
        });
    }
    if !result.iter().any(|entry| {
        entry
            .identity
            .as_ref()
            .is_some_and(|(registered, _)| registered == tree)
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "selected worktree is not registered",
        )
        .into());
    }
    Ok(result)
}

fn repository_block(
    tree: &Worktree,
    worktrees: &[MaintenanceWorktree],
    mode: Mode<'_>,
) -> Result<Option<MaintenanceBlock>, GitError> {
    let common = &tree.common_git_dir;
    let objects = common.join("objects");
    if is_symlink(&objects)? {
        return Ok(Some(MaintenanceBlock::SharedObjects(objects)));
    }
    for path in [common.join("gc.pid"), objects.join("maintenance.lock")] {
        if exists(&path)? {
            return Ok(Some(MaintenanceBlock::GitLock(path)));
        }
    }
    for name in [
        "",
        "refs",
        "reftable",
        "worktrees",
        "objects/pack",
        "objects/info",
        "objects/info/commit-graphs",
    ] {
        if let Some(path) = find_lock(common.join(name), name == "refs", mode)? {
            return Ok(Some(MaintenanceBlock::GitLock(path)));
        }
    }
    for entry in worktrees {
        check_cancel(mode)?;
        if let Some((identity, _)) = &entry.identity {
            if identity.git_dir != *common {
                for name in ["", "refs", "reftable"] {
                    if let Some(path) =
                        find_lock(identity.git_dir.join(name), name == "refs", mode)?
                    {
                        return Ok(Some(MaintenanceBlock::GitLock(path)));
                    }
                }
            }
            if super::operations::operation_in_progress(identity)?
                || !read_git(identity, &["ls-files", "--unmerged", "-z"], mode)?
                    .checked()?
                    .is_empty()
            {
                return Ok(Some(MaintenanceBlock::Operation(entry.path.clone())));
            }
        } else if !entry.bare && !entry.prunable {
            return Ok(Some(MaintenanceBlock::UnavailableWorktree(
                entry.path.clone(),
            )));
        }
    }
    Ok(None)
}

fn find_lock(dir: PathBuf, recursive: bool, mode: Mode<'_>) -> Result<Option<PathBuf>, GitError> {
    let mut dirs = vec![dir];
    while let Some(dir) = dirs.pop() {
        check_cancel(mode)?;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_dir() && entry.file_name().as_encoded_bytes().ends_with(b".lock") {
                return Ok(Some(entry.path()));
            }
            if recursive && kind.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(None)
}

fn task_block(
    tree: &Worktree,
    task: MaintenanceTask,
    mode: Mode<'_>,
) -> Result<Option<MaintenanceBlock>, GitError> {
    let common = &tree.common_git_dir;
    match task {
        MaintenanceTask::PackRefs => (),
        MaintenanceTask::LooseObjects => {
            for name in ["objects/info/alternates", "objects/info/http-alternates"] {
                let path = common.join(name);
                if exists(&path)? {
                    return Ok(Some(MaintenanceBlock::Alternates(path)));
                }
            }
            // A borrowed pack can disappear after its duplicate loose copy is removed.
            for name in ["objects", "objects/pack"] {
                if let Some(path) = find_symlink(common.join(name), mode)? {
                    return Ok(Some(MaintenanceBlock::SharedObjects(path)));
                }
            }
        }
        MaintenanceTask::CommitGraph => {
            for name in ["objects/info", "objects/info/commit-graphs"] {
                let path = common.join(name);
                if is_symlink(&path)? {
                    return Ok(Some(MaintenanceBlock::SharedObjects(path)));
                }
            }
            let config = read_git(
                tree,
                &["config", "--type=bool", "--get", "core.commitGraph"],
                mode,
            )?;
            if config.status.code() != Some(1) && config.checked()? == b"false\n" {
                return Ok(Some(MaintenanceBlock::CommitGraphDisabled));
            }
            if exists(&common.join("shallow"))?
                || exists(&common.join("info/grafts"))?
                || !read_git(
                    tree,
                    &[
                        "for-each-ref",
                        "--count=1",
                        "--format=%(refname)",
                        "refs/replace",
                    ],
                    mode,
                )?
                .checked()?
                .is_empty()
            {
                return Ok(Some(MaintenanceBlock::CommitGraphIncompatible));
            }
        }
    }
    Ok(None)
}

fn read_git(tree: &Worktree, args: &[&str], mode: Mode<'_>) -> Result<GitOutput, GitError> {
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    execute(&tree.root_path, &args, mode, |_| {})
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.is_some())
}

fn is_symlink(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.is_some_and(|item| item.is_symlink()))
}

fn find_symlink(dir: PathBuf, mode: Mode<'_>) -> Result<Option<PathBuf>, GitError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        check_cancel(mode)?;
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

fn check_cancel(mode: Mode<'_>) -> Result<(), GitError> {
    match mode {
        Mode::BackgroundRead(flag) | Mode::OfflineBackgroundRead(flag)
            if flag.load(Ordering::Acquire) =>
        {
            Err(GitError::Cancelled)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;

    #[test]
    fn detects_sanitized_native_success_that_skipped_maintenance() {
        let fixture = GitFixture::new();
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let lock = tree.common_git_dir.join("objects/maintenance.lock");
        fs::write(&lock, []).unwrap();
        let args = ["maintenance", "run", "--no-quiet", "--task=pack-refs"].map(OsStr::new);
        let output = execute(&tree.root_path, &args, Mode::OfflineWrite, |_| {}).unwrap();
        assert!(output.status.success());
        assert!(maintenance_skipped(&output));
        assert!(!tree.common_git_dir.join("packed-refs").exists());
        fs::remove_file(lock).unwrap();
        let output = execute(&tree.root_path, &args, Mode::OfflineWrite, |_| {}).unwrap();
        assert!(output.status.success());
        assert!(!maintenance_skipped(&output));
        assert!(tree.common_git_dir.join("packed-refs").is_file());
    }
}
