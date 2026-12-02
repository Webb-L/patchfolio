use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, LazyLock, Mutex, TryLockError, Weak};

use cap_std::{ambient_authority, fs::Dir};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::{GitError, Mode, Progress, execute, run};
use crate::files::FileIdentity;

#[path = "folder_watch.rs"]
pub(crate) mod folder_watch;

#[path = "worktrees.rs"]
mod worktrees;
pub use worktrees::{ManagedWorktree, WorktreeAction, WorktreeEntry, WorktreeState};

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Worktree {
    pub common_git_dir: PathBuf,
    pub git_dir: PathBuf,
    pub root_path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorktreeIdentity([FileIdentity; 3]);

impl Worktree {
    pub fn init(path: &Path) -> Result<Self, GitError> {
        Self::create(path, None, |_| {})
    }

    pub fn clone_from(
        source: &OsStr,
        path: &Path,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<Self, GitError> {
        Self::create(path, Some(super::refs::git_address(source)?), progress)
    }

    fn create(
        path: &Path,
        source: Option<&OsStr>,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<Self, GitError> {
        with_destination(path, |target, destination| {
            let args = match source {
                Some(url) => vec![
                    "clone".as_ref(),
                    "--progress".as_ref(),
                    "--".as_ref(),
                    url,
                    destination.as_os_str(),
                ],
                None => vec!["init".as_ref(), "--".as_ref(), destination.as_os_str()],
            };
            execute(&std::env::current_dir()?, &args, Mode::Write, progress)?.checked()?;
            Worktree::discover(target)
        })
    }

    /// Open a directory within a working tree. Bare repositories have no worktree root.
    pub fn discover(directory: &Path) -> Result<Self, GitError> {
        let directory = directory.canonicalize()?;
        Ok(Self {
            root_path: git_directory(&directory, "--show-toplevel")?,
            common_git_dir: git_directory(&directory, "--git-common-dir")?,
            git_dir: git_directory(&directory, "--absolute-git-dir")?,
        })
    }

    /// Read the identities of the discovered directories. Recheck discovery to validate the paths.
    pub(crate) fn identity(&self) -> io::Result<WorktreeIdentity> {
        let identify = |path: &Path| -> io::Result<FileIdentity> {
            let dir = Dir::open_ambient_dir(path, ambient_authority())?;
            Ok(FileIdentity::from(&dir.dir_metadata()?))
        };
        Ok(WorktreeIdentity([
            identify(&self.root_path)?,
            identify(&self.git_dir)?,
            identify(&self.common_git_dir)?,
        ]))
    }

    /// Bind the caller's selected HEAD, index, file or operation state to its original owner.
    pub fn selection<S>(&self, snapshot: S) -> MutationSelection<S> {
        MutationSelection {
            tree: self.clone(),
            snapshot,
        }
    }

    pub(super) fn git_path(&self, name: &str) -> Result<PathBuf, GitError> {
        let bytes = run(
            &self.root_path,
            &["rev-parse", "--path-format=absolute", "--git-path", name].map(OsStr::new),
        )?;
        Ok(path_from_git(&bytes)?)
    }
}

fn with_destination<T>(
    path: &Path,
    apply: impl FnOnce(&Path, &Path) -> Result<T, GitError>,
) -> Result<T, GitError> {
    if !path.is_absolute() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "expected absolute destination").into(),
        );
    }
    // Git can create missing parents. Canonicalize the existing ancestor to serialize aliases.
    let parent = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let suffix = path.strip_prefix(parent).expect("ancestor");
    if suffix.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination has a missing ancestor before '..'",
        )
        .into());
    }
    let target = parent.canonicalize()?.join(suffix);
    let lock = write_lock(LockScope::Destination, &target);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    match std::fs::read_dir(&target) {
        Ok(mut entries) => {
            if entries.next().transpose()?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination is not empty",
                )
                .into());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let destination = dunce::simplified(&target);
    // For a long path or UNC share, keep the spelling the caller supplied to Git.
    #[cfg(windows)]
    let destination = if destination == target {
        path
    } else {
        destination
    };
    apply(&target, destination)
}

fn git_directory(cwd: &Path, flag: &str) -> Result<PathBuf, GitError> {
    // rev-parse has no NUL output for these paths. Read each separately and strip one LF.
    let bytes = run(
        cwd,
        &[
            "rev-parse".as_ref(),
            "--path-format=absolute".as_ref(),
            flag.as_ref(),
        ],
    )?;
    Ok(path_from_git(&bytes)?.canonicalize()?)
}

fn path_from_git(bytes: &[u8]) -> io::Result<PathBuf> {
    let raw = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid("unterminated Git path"))?;
    absolute_git_path(raw)
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn git_string(bytes: &[u8]) -> io::Result<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(OsStr::from_bytes(bytes).to_owned())
    }
    #[cfg(not(unix))]
    {
        Ok(std::str::from_utf8(bytes)
            .map_err(|_| invalid("invalid Git path encoding"))?
            .into())
    }
}

fn absolute_git_path(raw: &[u8]) -> io::Result<PathBuf> {
    let path = PathBuf::from(git_string(raw)?);
    if !path.is_absolute() || raw.contains(&0) {
        return Err(invalid("expected absolute Git path"));
    }
    Ok(path)
}

pub(crate) fn git_config_path(cwd: &Path, key: &str, global: bool) -> io::Result<Option<PathBuf>> {
    let mut args = vec!["config", "--null", "--path", "--includes"];
    if global {
        args.push("--global");
    }
    args.extend(["--get", key]);
    let args: Vec<_> = args.into_iter().map(OsStr::new).collect();
    let output = execute(cwd, &args, Mode::Read, |_| {}).map_err(io::Error::other)?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    let raw = output.checked().map_err(io::Error::other)?;
    let path = raw
        .strip_suffix(&[0])
        .ok_or_else(|| invalid("unterminated Git config value"))?;
    Ok(Some(PathBuf::from(git_string(path)?)))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WriteScope {
    Worktree,
    /// A command that can also update shared refs or worktree membership.
    Shared,
}

pub struct MutationSelection<S> {
    tree: Worktree,
    snapshot: S,
}

#[derive(Debug)]
pub enum WriteError {
    Stale,
    Git(GitError),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale => f.write_str("worktree or selected Git state has changed"),
            Self::Git(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Git(error) => Some(error),
            Self::Stale => None,
        }
    }
}

impl From<GitError> for WriteError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LockScope {
    Shared,
    Worktree,
    Destination,
}

type WriteLocks = BTreeMap<(LockScope, PathBuf), Weak<Mutex<()>>>;

fn write_lock(scope: LockScope, path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<WriteLocks>> = LazyLock::new(Mutex::default);
    let mut locks = LOCKS.lock().expect("write lock registry poisoned");
    locks.retain(|_, lock| lock.strong_count() != 0);
    let key = (scope, path.to_owned());
    if let Some(existing) = locks.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

fn ordered_write_locks<'a>(
    worktrees: impl IntoIterator<Item = &'a Worktree>,
    shared: bool,
) -> Vec<Arc<Mutex<()>>> {
    let mut keys = BTreeSet::new();
    for tree in worktrees {
        if shared {
            keys.insert((LockScope::Shared, &tree.common_git_dir));
        }
        keys.insert((LockScope::Worktree, &tree.git_dir));
    }
    keys.into_iter()
        .map(|(scope, path)| write_lock(scope, path))
        .collect()
}

impl<S: PartialEq> MutationSelection<S> {
    pub(super) fn snapshot(&self) -> &S {
        &self.snapshot
    }

    /// Blocking. Re-read only the selected dependencies under the same locks as the write.
    /// The command must still use Git's native locks/expected old value for external writers.
    pub fn write<T>(
        &self,
        scope: WriteScope,
        refresh: &RefreshQueue,
        read_snapshot: impl FnOnce(&Worktree) -> Result<S, GitError>,
        apply: impl FnOnce(&Worktree) -> Result<T, GitError>,
    ) -> Result<T, WriteError> {
        self.write_locked(scope, refresh, |current| {
            if read_snapshot(current)? != self.snapshot {
                return Err(WriteError::Stale);
            }
            Ok(apply(current)?)
        })
    }

    /// The caller may hold an additional Git lock while revalidating its selection.
    pub(super) fn write_locked<T>(
        &self,
        scope: WriteScope,
        refresh: &RefreshQueue,
        apply: impl FnOnce(&Worktree) -> Result<T, WriteError>,
    ) -> Result<T, WriteError> {
        let locks = ordered_write_locks([&self.tree], scope == WriteScope::Shared);
        let _guards: Vec<_> = locks
            .iter()
            .map(|lock| lock.lock().unwrap_or_else(|error| error.into_inner()))
            .collect();
        let result = (|| {
            let current = Worktree::discover(&self.tree.root_path)?;
            if current != self.tree {
                return Err(WriteError::Stale);
            }
            apply(&current)
        })();
        refresh.record(&self.tree, true, scope == WriteScope::Shared, false);
        result
    }

    /// Lock the selected tree and affected related trees, then recheck their identities.
    /// The callback must re-read the confirmed dependencies before writing and must not
    /// call another coordinated write. Git's native locks still protect against external writers.
    pub fn write_group_locked<T>(
        &self,
        related: &[Worktree],
        refresh: &RefreshQueue,
        apply: impl FnOnce(&Worktree) -> Result<T, WriteError>,
    ) -> Result<T, WriteError> {
        self.with_write_group(related, refresh, false, apply)
            .map(|result| result.expect("blocking lock group cannot be busy"))
    }

    /// Like `write_group_locked`, but returns `Ok(None)` on contention without running the
    /// callback or scheduling a refresh. Pass the confirmed related trees and recheck their
    /// membership in the callback when membership is part of the confirmation.
    pub fn try_write_group_locked<T>(
        &self,
        related: &[Worktree],
        refresh: &RefreshQueue,
        apply: impl FnOnce(&Worktree) -> Result<T, WriteError>,
    ) -> Result<Option<T>, WriteError> {
        self.with_write_group(related, refresh, true, apply)
    }

    fn with_write_group<T>(
        &self,
        related: &[Worktree],
        refresh: &RefreshQueue,
        nonblocking: bool,
        apply: impl FnOnce(&Worktree) -> Result<T, WriteError>,
    ) -> Result<Option<T>, WriteError> {
        let worktrees: BTreeSet<_> = std::iter::once(&self.tree).chain(related).collect();
        let locks = ordered_write_locks(worktrees.iter().copied(), true);
        let mut guards = Vec::with_capacity(locks.len());
        for lock in &locks {
            guards.push(if nonblocking {
                match lock.try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::Poisoned(error)) => error.into_inner(),
                    Err(TryLockError::WouldBlock) => return Ok(None),
                }
            } else {
                lock.lock().unwrap_or_else(|error| error.into_inner())
            });
        }
        let result = (|| {
            for tree in &worktrees {
                if Worktree::discover(&tree.root_path)? != **tree {
                    return Err(WriteError::Stale);
                }
            }
            apply(&self.tree)
        })();
        for tree in worktrees {
            refresh.record(tree, true, true, false);
        }
        result.map(Some)
    }
}

pub(crate) fn write_worktree_files<T>(
    root: &Path,
    worktrees: &[Worktree],
    refresh: &RefreshQueue,
    apply: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let root_lock = write_lock(LockScope::Destination, root);
    let _root_guard = root_lock.lock().unwrap_or_else(|error| error.into_inner());
    let locks = ordered_write_locks(worktrees, false);
    let _guards: Vec<_> = locks
        .iter()
        .map(|lock| lock.lock().unwrap_or_else(|error| error.into_inner()))
        .collect();
    for tree in worktrees {
        let current = Worktree::discover(&tree.root_path).map_err(io::Error::other)?;
        if tree != &current {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "working tree has changed",
            ));
        }
    }
    let result = apply()?;
    for tree in worktrees {
        refresh.refresh_worktree(tree);
    }
    Ok(result)
}

/// Invalidation keys only. The reader reloads actual Git state under the affected identity.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RefreshBatch {
    pub worktrees: BTreeSet<Worktree>,
    pub repositories: BTreeSet<PathBuf>,
    pub worktree_refs: BTreeSet<Worktree>,
}

#[derive(Clone)]
pub struct RefreshQueue {
    pending: Arc<Mutex<RefreshBatch>>,
    wake: SyncSender<()>,
}

impl RefreshQueue {
    /// Share one queue between watchers and writes. On wake, drain once per UI refresh.
    pub fn channel() -> (Self, Receiver<()>) {
        let (wake, receiver) = sync_channel(1);
        (
            Self {
                pending: Arc::default(),
                wake,
            },
            receiver,
        )
    }

    pub fn drain(&self) -> RefreshBatch {
        std::mem::take(&mut *self.pending.lock().expect("refresh queue poisoned"))
    }

    pub(crate) fn refresh_worktree(&self, tree: &Worktree) {
        self.record(tree, true, false, false);
    }

    fn record(&self, tree: &Worktree, local: bool, shared: bool, refs: bool) {
        if local || shared {
            let mut pending = self.pending.lock().expect("refresh queue poisoned");
            if local {
                pending.worktrees.insert(tree.clone());
            }
            if shared {
                pending.repositories.insert(tree.common_git_dir.clone());
            }
            if refs {
                pending.worktree_refs.insert(tree.clone());
            }
            let _ = self.wake.try_send(());
        }
    }

    fn route(&self, owner: &Worktree, event: &notify::Result<Event>) {
        let Ok(event) = event else {
            return self.record(owner, true, true, false);
        };
        if event.need_rescan() || event.paths.is_empty() {
            return self.record(owner, true, true, false);
        }
        if let EventKind::Access(kind) = event.kind
            && !matches!(kind, AccessKind::Close(AccessMode::Write | AccessMode::Any))
        {
            return;
        }
        for path in &event.paths {
            let (local, shared) = affected(owner, path, event.kind);
            let refs = path.strip_prefix(&owner.git_dir).is_ok_and(|rel| {
                ["HEAD", "logs/HEAD", "config.worktree"]
                    .iter()
                    .any(|name| rel == Path::new(name))
                    || rel.starts_with("reftable")
            });
            self.record(owner, local || refs, shared, refs);
        }
    }

    /// Keep the returned watcher alive for as long as the tree is open.
    pub fn watch(&self, tree: &Worktree) -> notify::Result<RecommendedWatcher> {
        let queue = self.clone();
        let owner = tree.clone();
        watch_tree(tree, move |event| queue.route(&owner, &event))
    }
}

fn watch_tree(
    tree: &Worktree,
    handler: impl notify::EventHandler,
) -> notify::Result<RecommendedWatcher> {
    let mut watcher = RecommendedWatcher::new(handler, watch_config())?;
    let mut roots = [&tree.root_path, &tree.common_git_dir, &tree.git_dir];
    roots.sort_by_key(|path| path.components().count());
    for (index, root) in roots.iter().enumerate() {
        if !roots[..index].iter().any(|parent| root.starts_with(parent)) {
            watcher.watch(root, RecursiveMode::Recursive)?;
        }
    }
    Ok(watcher)
}

fn watch_config() -> Config {
    let config = Config::default().with_follow_symlinks(false);
    #[cfg(target_os = "linux")]
    let config = {
        use notify::EventKindMask;
        // Recursive registration opens directories. Keep those events out of the inotify queue.
        config.with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE)
    };
    config
}

// Check administrative paths before worktree paths: a main checkout normally contains both.
fn affected(tree: &Worktree, path: &Path, kind: EventKind) -> (bool, bool) {
    let common = &tree.common_git_dir;
    // ReadDirectoryChangesW also reports FILE_ACTION_MODIFIED on the parent of a changed child.
    // Only apply this distinction to known directories. A linked checkout's .git is a file.
    let directory_entry_changed = !(cfg!(windows) && kind == EventKind::Modify(ModifyKind::Any));
    if path == tree.git_dir || path == *common {
        return (directory_entry_changed, directory_entry_changed);
    }
    if path == tree.root_path.join(".git") {
        return (true, true);
    }
    if path.starts_with(&tree.root_path)
        && ![common, &tree.git_dir]
            .iter()
            .any(|admin| admin.starts_with(&tree.root_path) && path.starts_with(admin))
    {
        return (true, false);
    }
    if let Ok(rel) = path.strip_prefix(common) {
        if rel == Path::new("refs") {
            return (false, directory_entry_changed);
        }
        if rel.starts_with("refs") {
            let private = ["refs/worktree", "refs/bisect", "refs/rewritten"]
                .iter()
                .any(|p| rel.starts_with(p));
            return (private && tree.git_dir == *common, !private);
        }
        if rel == Path::new("packed-refs")
            || rel == Path::new("config")
            || rel.starts_with("reftable")
        {
            return (false, true);
        }
        if let Ok(record) = rel.strip_prefix("worktrees") {
            let depth = record.components().count();
            if depth <= 1 {
                return (false, directory_entry_changed);
            }
            if depth == 2
                && matches!(
                    record.file_name().and_then(OsStr::to_str),
                    Some("gitdir" | "locked")
                )
            {
                return (false, true);
            }
        }
    }
    if let Ok(rel) = path.strip_prefix(&tree.git_dir) {
        let first = rel.components().next().and_then(|c| c.as_os_str().to_str());
        return (
            matches!(
                first,
                Some(
                    "HEAD"
                        | "index"
                        | "ORIG_HEAD"
                        | "MERGE_HEAD"
                        | "MERGE_MSG"
                        | "CHERRY_PICK_HEAD"
                        | "REVERT_HEAD"
                        | "REBASE_HEAD"
                        | "BISECT_START"
                        | "BISECT_HEAD"
                        | "BISECT_EXPECTED_REV"
                        | "BISECT_LOG"
                        | "BISECT_TERMS"
                        | "BISECT_NAMES"
                        | "BISECT_FIRST_PARENT"
                        | "BISECT_ANCESTORS_OK"
                        | "rebase-merge"
                        | "rebase-apply"
                        | "sequencer"
                        | "refs"
                        | "reftable"
                        | "config.worktree"
                )
            ),
            false,
        );
    }
    (false, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;
    use std::fs;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn discover_nested_and_list_linked_worktrees_with_literal_paths() {
        let fixture = GitFixture::new();
        let main = Worktree::discover(&fixture.repo).unwrap();
        let nested = fixture.repo.join("nested");
        fixture.git(
            &fixture.repo,
            ["init", "--template=", "-b", "nested", "nested"],
        );
        let inside = nested.join("subdirectory");
        fs::create_dir(&inside).unwrap();
        let inner = Worktree::discover(&inside).unwrap();
        assert_eq!(inner.root_path, nested.canonicalize().unwrap());
        assert_ne!(inner.common_git_dir, main.common_git_dir);
        assert!(inner.worktrees().unwrap()[0].head.is_none());

        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStrExt;
            if cfg!(target_os = "macos") {
                OsStr::new("-space 树\t\n")
            } else {
                OsStr::from_bytes(b"-space \xe6\xa0\x91\t\xff\n")
            }
        };
        #[cfg(not(unix))]
        let name = OsStr::new("-space 树");
        let path = fixture.add_worktree(name);
        let sub = path.join("subdirectory");
        fs::create_dir(&sub).unwrap();
        let linked = Worktree::discover(&sub).unwrap();
        assert_eq!(linked.root_path, path.canonicalize().unwrap());
        assert_eq!(linked.common_git_dir, main.common_git_dir);
        assert_ne!(linked.git_dir, main.git_dir);
        fixture.git(
            &fixture.repo,
            [OsStr::new("worktree"), OsStr::new("lock"), path.as_os_str()],
        );
        let entries = linked.worktrees().unwrap();
        assert_eq!(entries.len(), 2);
        let primary = entries.iter().find(|w| w.path == main.root_path).unwrap();
        assert_eq!(
            primary.branch.as_deref(),
            Some(OsStr::new("refs/heads/main"))
        );
        let other = entries.iter().find(|w| w.path == linked.root_path).unwrap();
        assert!(other.head.is_some() && other.branch.is_none() && other.locked);
        assert!(!other.bare && !other.prunable);
    }

    fn index_files(tree: &Worktree) -> Result<Vec<u8>, GitError> {
        run(
            &tree.root_path,
            &["ls-files".as_ref(), "--stage".as_ref(), "-z".as_ref()],
        )
    }

    #[test]
    fn lock_group_sorts_each_scope_independently_and_deduplicates_paths() {
        let tree = |common: &str, local: &str| Worktree {
            common_git_dir: common.into(),
            git_dir: local.into(),
            root_path: local.into(),
        };
        let first = tree("common-a", "local-z");
        let second = tree("common-z", "local-a");
        let linked = tree("common-a", "local-m");
        let expected = [
            (LockScope::Shared, "common-a"),
            (LockScope::Shared, "common-z"),
            (LockScope::Worktree, "local-a"),
            (LockScope::Worktree, "local-m"),
            (LockScope::Worktree, "local-z"),
        ]
        .map(|(scope, path)| write_lock(scope, Path::new(path)));
        for trees in [
            [&linked, &second, &first, &linked],
            [&first, &linked, &second, &first],
        ] {
            let locks = ordered_write_locks(trees, true);
            assert_eq!(locks.len(), expected.len());
            assert!(
                locks
                    .iter()
                    .zip(&expected)
                    .all(|(actual, expected)| Arc::ptr_eq(actual, expected))
            );
        }
    }

    #[test]
    fn lock_group_checks_owners_and_refreshes_only_selected_trees() {
        let fixture = GitFixture::new();
        let parent = Worktree::discover(&fixture.repo).unwrap();
        let sibling = Worktree::discover(&fixture.add_worktree("sibling")).unwrap();
        let child = Worktree::init(&fixture.repo.join("nested")).unwrap();
        let related = [child.clone(), parent.clone()];
        let (refresh, wake) = RefreshQueue::channel();
        let selection = parent.selection(());
        let child_local = write_lock(LockScope::Worktree, &child.git_dir);
        let parent_shared = write_lock(LockScope::Shared, &parent.common_git_dir);
        for contested in [&child_local, &parent_shared] {
            let guard = contested.lock().unwrap();
            let result = selection.try_write_group_locked(&related, &refresh, |_| {
                panic!("contended lock group ran preflight")
            });
            assert!(matches!(result, Ok(None::<()>)));
            assert_eq!(refresh.drain(), RefreshBatch::default());
            assert!(matches!(wake.try_recv(), Err(mpsc::TryRecvError::Empty)));
            drop(guard);
        }
        assert!(matches!(
            selection.write_group_locked(&related, &refresh, |current| {
                assert_eq!(current, &parent);
                for lock in [&child_local, &parent_shared] {
                    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
                }
                assert!(
                    write_lock(LockScope::Worktree, &sibling.git_dir)
                        .try_lock()
                        .is_ok()
                );
                Err::<(), _>(WriteError::Git(io::Error::other("partial write").into()))
            }),
            Err(WriteError::Git(_))
        ));
        wake.try_recv().unwrap();
        assert_eq!(
            refresh.drain(),
            RefreshBatch {
                worktrees: BTreeSet::from([parent.clone(), child.clone()]),
                repositories: BTreeSet::from([parent.common_git_dir, child.common_git_dir]),
                ..RefreshBatch::default()
            }
        );

        fs::rename(child.git_dir, child.root_path.join("previous")).unwrap();
        let stale = selection.try_write_group_locked(&related, &refresh, |_| {
            panic!("changed child identity ran preflight")
        });
        assert!(matches!(stale, Err::<Option<()>, _>(WriteError::Stale)));
    }

    #[test]
    fn bare_repository_can_own_an_embedded_checkout_and_a_missing_worktree() {
        let fixture = GitFixture::new();
        fixture.git(
            fixture.root(),
            ["clone", "--bare", "--", "repo", "bare.git"],
        );
        let bare = fixture.root().join("bare.git");
        assert!(Worktree::discover(&bare).is_err());
        for name in ["checkouts/live", "checkouts/missing"] {
            fixture.git(&bare, ["worktree", "add", "--detach", "--", name, "HEAD"]);
        }
        let missing = bare.join("checkouts/missing");
        fs::remove_dir_all(&missing).unwrap();
        let live = Worktree::discover(&bare.join("checkouts/live")).unwrap();
        let entries = live.worktrees().unwrap();
        assert!(
            entries
                .iter()
                .any(|w| w.bare && w.path == live.common_git_dir)
        );
        assert!(
            entries
                .iter()
                .any(|w| w.prunable && w.path.ends_with("checkouts/missing"))
        );
        let (queue, wake) = RefreshQueue::channel();
        let _watch = queue.watch(&live).unwrap();
        fs::write(live.root_path.join("file"), "edited").unwrap();
        wake.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            queue.drain(),
            RefreshBatch {
                worktrees: BTreeSet::from([live]),
                ..RefreshBatch::default()
            }
        );
    }

    #[test]
    fn rejects_changed_snapshot_or_owner_and_refreshes_after_failure() {
        let fixture = GitFixture::new();
        let main = Worktree::discover(&fixture.repo).unwrap();
        let linked = Worktree::discover(&fixture.add_worktree("linked")).unwrap();
        let (refresh, wake) = RefreshQueue::channel();
        let snapshot = |tree: &Worktree| -> Result<_, GitError> {
            Ok((
                run(
                    &tree.root_path,
                    &["rev-parse".as_ref(), "--verify".as_ref(), "HEAD".as_ref()],
                )?,
                index_files(tree)?,
                fs::read(tree.root_path.join("file"))?,
            ))
        };
        fs::write(linked.root_path.join("file"), b"first").unwrap();
        let first = linked.selection(snapshot(&linked).unwrap());
        fs::write(linked.root_path.join("file"), b"external").unwrap();
        let must_reject = |_: &Worktree| -> Result<(), GitError> { panic!("stale write ran") };
        assert!(matches!(
            first.write(WriteScope::Worktree, &refresh, snapshot, must_reject),
            Err(WriteError::Stale)
        ));

        let second = linked.selection(snapshot(&linked).unwrap());
        fixture.git(&linked.root_path, ["add", "--", "file"]);
        assert!(matches!(
            second.write(WriteScope::Worktree, &refresh, snapshot, must_reject),
            Err(WriteError::Stale)
        ));
        assert!(index_files(&main).unwrap().is_empty());
        assert!(!index_files(&linked).unwrap().is_empty());
        let third = linked.selection(snapshot(&linked).unwrap());
        fixture.git(
            &main.root_path,
            ["commit", "--allow-empty", "-m", "advance"],
        );
        fixture.git(&linked.root_path, ["update-ref", "HEAD", "refs/heads/main"]);
        assert!(matches!(
            third.write(WriteScope::Shared, &refresh, snapshot, must_reject),
            Err(WriteError::Stale)
        ));
        let result = linked.selection(()).write(
            WriteScope::Shared,
            &refresh,
            |_| Ok(()),
            |t| {
                run(
                    &t.root_path,
                    &[
                        "rev-parse".as_ref(),
                        "--verify".as_ref(),
                        "refs/heads/missing".as_ref(),
                    ],
                )
            },
        );
        assert!(matches!(result, Err(WriteError::Git(_))));
        wake.try_recv().unwrap();
        assert!(matches!(wake.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(
            refresh.drain(),
            RefreshBatch {
                worktrees: BTreeSet::from([linked.clone()]),
                repositories: BTreeSet::from([linked.common_git_dir.clone()]),
                ..RefreshBatch::default()
            }
        );

        let nested = fixture.repo.join("nested");
        fixture.git(&fixture.repo, ["init", "--template=", "nested"]);
        let pending = Worktree::discover(&nested).unwrap().selection(());
        fs::rename(nested.join(".git"), nested.join("previous")).unwrap();
        assert!(matches!(
            pending.write(
                WriteScope::Worktree,
                &refresh,
                |_| panic!("read wrong tree"),
                must_reject
            ),
            Err(WriteError::Stale)
        ));
    }

    #[test]
    fn writes_share_repository_lock_before_taking_the_worktree_lock() {
        let fixture = GitFixture::new();
        let main = Worktree::discover(&fixture.repo).unwrap();
        let linked = Worktree::discover(&fixture.add_worktree("linked")).unwrap();
        let (refresh, _) = RefreshQueue::channel();
        let (holding, held) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (entered, blocked) = mpsc::channel();
        let (ready, contenders) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        for tree in [&main, &linked] {
            fs::write(tree.root_path.join("queued"), "before").unwrap();
        }
        thread::scope(|workers| {
            let first = main.selection(());
            let queue = &refresh;
            workers.spawn(move || {
                first
                    .write(
                        WriteScope::Shared,
                        queue,
                        |_| Ok(()),
                        |tree| {
                            holding.send(()).unwrap();
                            released.recv_timeout(timeout).unwrap();
                            fs::write(tree.root_path.join("queued"), "after")?;
                            Ok(())
                        },
                    )
                    .unwrap();
            });
            held.recv_timeout(timeout).unwrap();
            for (tree, scope) in [(&main, WriteScope::Worktree), (&linked, WriteScope::Shared)] {
                let ready = ready.clone();
                let entered = entered.clone();
                let refresh = &refresh;
                workers.spawn(move || {
                    ready.send(()).unwrap();
                    let result = tree.selection(b"before".to_vec()).write(
                        scope,
                        refresh,
                        |tree| {
                            entered.send(()).unwrap();
                            Ok(fs::read(tree.root_path.join("queued"))?)
                        },
                        |_| Ok(()),
                    );
                    if scope == WriteScope::Worktree {
                        assert!(matches!(result, Err(WriteError::Stale)));
                    } else {
                        result.unwrap();
                    }
                });
            }
            contenders.recv_timeout(timeout).unwrap();
            contenders.recv_timeout(timeout).unwrap();
            assert!(matches!(
                blocked.recv_timeout(Duration::from_millis(80)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            // A writer waiting for the shared lock cannot already hold the sibling's index lock.
            linked
                .selection(())
                .write(
                    WriteScope::Worktree,
                    &refresh,
                    |_| Ok(()),
                    |tree| {
                        fs::write(tree.root_path.join("independent"), b"linked")?;
                        Ok(())
                    },
                )
                .unwrap();
            release.send(()).unwrap();
            blocked.recv_timeout(timeout).unwrap();
            blocked.recv_timeout(timeout).unwrap();
        });
    }

    #[test]
    fn native_events_coalesce_under_the_actual_index_worktree_or_shared_ref_owner() {
        // A delayed close-write can reach a newly installed watcher. Isolate each producer.
        fn observe(change: impl FnOnce(&GitFixture, &Worktree, &Worktree) -> RefreshBatch) {
            let fixture = GitFixture::new();
            let main = Worktree::discover(&fixture.repo).unwrap();
            let linked = Worktree::discover(&fixture.add_worktree("linked")).unwrap();
            let (queue, wake) = RefreshQueue::channel();
            let marker = main.common_git_dir.join("watch-ready");
            let install = |tree: &Worktree| {
                let (seen, ready) = mpsc::channel();
                let queue = queue.clone();
                let owner = tree.clone();
                let marker = marker.clone();
                let watcher = watch_tree(tree, move |event: notify::Result<Event>| {
                    queue.route(&owner, &event);
                    if event.is_ok_and(|event| event.paths.contains(&marker)) {
                        let _ = seen.send(());
                    }
                })
                .unwrap();
                (watcher, ready)
            };
            let (_main_watch, main_ready) = install(&main);
            let (_linked_watch, linked_ready) = install(&linked);
            // FSEvents can deliver the fixture's transient worktree lock after registration.
            fs::write(marker, []).unwrap();
            for ready in [main_ready, linked_ready] {
                ready.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            queue.drain();
            while wake.try_recv().is_ok() {}
            let expected = change(&fixture, &main, &linked);
            wake.recv_timeout(Duration::from_secs(10)).unwrap();
            // Collect the directory events that can follow the notification for its child.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while wake.recv_timeout(Duration::from_millis(50)).is_ok() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "watcher did not settle"
                );
            }
            assert_eq!(queue.drain(), expected);
        }

        for stage_linked in [true, false] {
            observe(|fixture, main, linked| {
                let (owner, other) = if stage_linked {
                    (linked, main)
                } else {
                    (main, linked)
                };
                let oid = fixture.git(&owner.root_path, ["hash-object", "-w", "--stdin"]);
                let oid = std::str::from_utf8(&oid).unwrap().trim_end();
                fixture.git(
                    &owner.root_path,
                    [
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        "100644",
                        oid,
                        "file",
                    ],
                );
                assert!(index_files(other).unwrap().is_empty());
                assert!(!index_files(owner).unwrap().is_empty());
                RefreshBatch {
                    worktrees: BTreeSet::from([owner.clone()]),
                    ..RefreshBatch::default()
                }
            });
        }
        observe(|_, main, _| {
            fs::write(main.root_path.join("file"), "modified").unwrap();
            RefreshBatch {
                worktrees: BTreeSet::from([main.clone()]),
                ..RefreshBatch::default()
            }
        });
        observe(|_, _, linked| {
            let path = linked.git_dir.join("logs/HEAD");
            let records = fs::read(&path).unwrap();
            fs::write(path, records.repeat(2)).unwrap();
            RefreshBatch {
                worktrees: BTreeSet::from([linked.clone()]),
                worktree_refs: BTreeSet::from([linked.clone()]),
                ..RefreshBatch::default()
            }
        });
        observe(|fixture, main, linked| {
            fixture.git(
                &linked.root_path,
                ["update-ref", "refs/heads/external", "HEAD"],
            );
            assert_eq!(
                fixture.git(&main.root_path, ["rev-parse", "refs/heads/external"]),
                fixture.git(&linked.root_path, ["rev-parse", "HEAD"])
            );
            RefreshBatch {
                repositories: BTreeSet::from([main.common_git_dir.clone()]),
                ..RefreshBatch::default()
            }
        });
        observe(|fixture, main, _| {
            fixture.git(&main.root_path, ["pack-refs", "--all"]);
            assert!(main.common_git_dir.join("packed-refs").is_file());
            RefreshBatch {
                repositories: BTreeSet::from([main.common_git_dir.clone()]),
                ..RefreshBatch::default()
            }
        });
        observe(|fixture, main, _| {
            // An in-place loose-ref edit produces the same Win32 event kind as a directory update.
            let id = fixture.git(
                &main.root_path,
                ["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "external"],
            );
            let branch = main.common_git_dir.join("refs/heads/main");
            assert!(branch.is_file());
            fs::write(branch, &id).unwrap();
            assert_eq!(fixture.git(&main.root_path, ["rev-parse", "HEAD"]), id);
            RefreshBatch {
                repositories: BTreeSet::from([main.common_git_dir.clone()]),
                ..RefreshBatch::default()
            }
        });
        observe(|fixture, main, _| {
            let sibling = fixture.add_worktree("another");
            assert_eq!(
                Worktree::discover(&sibling).unwrap().common_git_dir,
                main.common_git_dir
            );
            RefreshBatch {
                repositories: BTreeSet::from([main.common_git_dir.clone()]),
                ..RefreshBatch::default()
            }
        });
    }
}
