use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use super::{
    GitError, LockScope, Mode, Progress, RefreshQueue, Worktree, WriteError, WriteScope,
    absolute_git_path, execute, git_string, invalid, run, with_destination, write_lock,
};
use crate::git::refs::validate_named_ref;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// Unborn branches and bare entries have no commit.
    pub head: Option<String>,
    /// The full ref name. A detached worktree has no branch.
    pub branch: Option<OsString>,
    pub locked: bool,
    pub prunable: bool,
    pub bare: bool,
}

impl Worktree {
    pub fn worktrees(&self) -> Result<Vec<WorktreeEntry>, GitError> {
        let bytes = run(
            &self.git_dir,
            &[
                "--git-dir".as_ref(),
                ".".as_ref(),
                "worktree".as_ref(),
                "list".as_ref(),
                "--porcelain".as_ref(),
                "-z".as_ref(),
            ],
        )?;
        parse_entries(&bytes)
    }
}

pub enum WorktreeAction {
    /// Create at the reviewed HEAD, optionally on a new branch.
    Create {
        path: PathBuf,
        branch: Option<OsString>,
    },
    Lock(PathBuf),
    Unlock(PathBuf),
    Remove(PathBuf),
}

pub struct ManagedWorktree {
    pub entry: WorktreeEntry,
    pub main: bool,
    /// None indicates that the local worktree state is unavailable.
    pub dirty: Option<bool>,
    identity: Option<Worktree>,
}

pub struct WorktreeState {
    source: Worktree,
    pub entries: Vec<ManagedWorktree>,
}

impl WorktreeState {
    pub fn read(tree: &Worktree) -> Result<Self, GitError> {
        let entries = tree
            .worktrees()?
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let identity = entry_identity(tree, &entry);
                let dirty = identity.as_ref().and_then(|tree| dirty(tree).ok());
                ManagedWorktree {
                    entry,
                    main: index == 0,
                    dirty,
                    identity,
                }
            })
            .collect();
        Ok(Self {
            source: tree.clone(),
            entries,
        })
    }

    pub fn apply(
        &self,
        action: &WorktreeAction,
        refresh: &RefreshQueue,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<(), WriteError> {
        self.source
            .selection(())
            .write_locked(WriteScope::Shared, refresh, |tree| {
                let listed = tree.worktrees()?;
                let (command, path) = match action {
                    WorktreeAction::Create { path, branch } => {
                        return self.create(tree, &listed, path, branch.as_deref(), progress);
                    }
                    WorktreeAction::Lock(path) => ("lock", path),
                    WorktreeAction::Unlock(path) => ("unlock", path),
                    WorktreeAction::Remove(path) => ("remove", path),
                };
                let reviewed = self.entry(path)?;
                let Some((index, current)) = listed
                    .iter()
                    .enumerate()
                    .find(|(_, entry)| entry.path == *path)
                else {
                    return Err(WriteError::Stale);
                };
                if current != &reviewed.entry {
                    return Err(WriteError::Stale);
                }
                if index == 0 || current.bare {
                    return Err(input("the main worktree cannot be modified here").into());
                }
                let apply = || {
                    execute(
                        &tree.root_path,
                        &[
                            OsStr::new("worktree"),
                            OsStr::new(command),
                            OsStr::new("--"),
                            dunce::simplified(path).as_os_str(),
                        ],
                        Mode::Write,
                        progress,
                    )?
                    .checked()?;
                    Ok(())
                };
                let result = if matches!(action, WorktreeAction::Remove(_)) {
                    reviewed.remove(tree, apply)
                } else {
                    apply().map_err(WriteError::from)
                };
                if let Some(identity) = &reviewed.identity {
                    refresh.refresh_worktree(identity);
                }
                result
            })
    }

    fn create(
        &self,
        tree: &Worktree,
        listed: &[WorktreeEntry],
        path: &Path,
        branch: Option<&OsStr>,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<(), WriteError> {
        let reviewed = self.entry(&tree.root_path)?;
        if listed.iter().find(|entry| entry.path == tree.root_path) != Some(&reviewed.entry) {
            return Err(WriteError::Stale);
        }
        let start = reviewed
            .entry
            .head
            .as_deref()
            .ok_or_else(|| input("worktree creation requires a commit"))?;
        with_destination(path, |target, destination| {
            if target.starts_with(&tree.common_git_dir)
                || listed.iter().any(|entry| entry.path == target)
            {
                return Err(input("destination is already part of this repository"));
            }
            let mut args = vec![OsStr::new("worktree"), OsStr::new("add")];
            if let Some(branch) = branch {
                validate_named_ref(tree, "refs/heads/", branch, Mode::Read)?;
                args.extend([OsStr::new("-b"), branch]);
            } else {
                args.push(OsStr::new("--detach"));
            }
            args.extend([OsStr::new("--"), destination.as_os_str(), OsStr::new(start)]);
            execute(&tree.root_path, &args, Mode::Write, progress)?.checked()?;
            Ok(())
        })?;
        Ok(())
    }

    fn entry(&self, path: &Path) -> Result<&ManagedWorktree, GitError> {
        self.entries
            .iter()
            .find(|entry| entry.entry.path == path)
            .ok_or_else(|| input("unknown worktree"))
    }
}

impl ManagedWorktree {
    fn remove(
        &self,
        source: &Worktree,
        apply: impl FnOnce() -> Result<(), GitError>,
    ) -> Result<(), WriteError> {
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| input("worktree is unavailable"))?;
        if identity.git_dir == source.git_dir || self.entry.locked {
            return Err(input("the active or locked worktree cannot be removed").into());
        }
        // The source already holds the shared lock. Acquire the affected index and directory next.
        let local = write_lock(LockScope::Worktree, &identity.git_dir);
        let _local = local.lock().unwrap_or_else(|error| error.into_inner());
        let destination = write_lock(LockScope::Destination, &identity.root_path);
        let _destination = destination
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if entry_identity(source, &self.entry).as_ref() != Some(identity) {
            return Err(WriteError::Stale);
        }
        if dirty(identity)? || identity.operation()?.is_some() {
            return Err(input("worktree has local changes or an unfinished Git operation").into());
        }
        Ok(apply()?)
    }
}

fn entry_identity(source: &Worktree, entry: &WorktreeEntry) -> Option<Worktree> {
    if entry.bare || entry.prunable {
        return None;
    }
    Worktree::discover(&entry.path)
        .ok()
        .filter(|tree| tree.common_git_dir == source.common_git_dir && tree.root_path == entry.path)
}

fn dirty(tree: &Worktree) -> Result<bool, GitError> {
    // Git's native remove refuses ordinary changes. Also keep ignored files and submodule edits.
    Ok(!run(
        &tree.root_path,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=none",
        ]
        .map(OsStr::new),
    )?
    .is_empty())
}

fn input(reason: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidInput, reason).into()
}

fn parse_entries(bytes: &[u8]) -> Result<Vec<WorktreeEntry>, GitError> {
    let mut fields = bytes
        .strip_suffix(b"\0")
        .ok_or_else(|| invalid("unterminated worktree list"))?
        .split(|&b| b == 0);
    let mut entries = Vec::new();
    while let Some(field) = fields.next() {
        let path = absolute_git_path(
            field
                .strip_prefix(b"worktree ")
                .ok_or_else(|| invalid("missing worktree path"))?,
        )?;
        let mut entry = WorktreeEntry {
            path: path.canonicalize().unwrap_or(path),
            branch: None,
            head: None,
            locked: false,
            prunable: false,
            bare: false,
        };
        loop {
            let field = fields
                .next()
                .ok_or_else(|| invalid("unterminated worktree record"))?;
            if field.is_empty() {
                break;
            }
            let mut parts = field.splitn(2, |&c| c == b' ');
            let key = parts.next().unwrap_or_default();
            let value = parts.next().unwrap_or_default();
            match key {
                b"HEAD" => {
                    if !matches!(value.len(), 40 | 64) || !value.iter().all(u8::is_ascii_hexdigit) {
                        return Err(invalid("invalid worktree object ID").into());
                    }
                    if value.iter().any(|&b| b != b'0') {
                        entry.head =
                            Some(String::from_utf8(value.to_owned()).expect("hex object ID"));
                    }
                }
                b"branch" => entry.branch = Some(git_string(value)?),
                b"locked" => entry.locked = true,
                b"prunable" => entry.prunable = true,
                b"bare" => entry.bare = true,
                _ => {}
            }
        }
        entries.push(entry);
    }
    Ok(entries)
}
