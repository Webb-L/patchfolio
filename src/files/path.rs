use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, Metadata, OpenOptions};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::git::repository::{RefreshQueue, Worktree, write_worktree_files};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct FileIdentity(u64, u64);

impl FileIdentity {
    pub(crate) fn from(meta: &Metadata) -> Self {
        Self(meta.dev(), meta.ino())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntryKind {
    Directory,
    File,
    Link,
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectoryEntry {
    pub path: PathBuf,
    pub kind: EntryKind,
    identity: FileIdentity,
    pub(super) hidden: bool,
}

impl PartialEq for DirectoryEntry {
    fn eq(&self, other: &Self) -> bool {
        // Display attributes can change without replacing the entry.
        self.path == other.path && self.kind == other.kind && self.identity == other.identity
    }
}

impl Eq for DirectoryEntry {}

impl DirectoryEntry {
    pub(crate) fn is_current(&self, scope: &FileScope) -> io::Result<bool> {
        Ok(scope.entry(&self.path)? == *self)
    }

    pub(super) fn identity(&self) -> FileIdentity {
        self.identity
    }
}

#[derive(Clone)]
pub(crate) struct FileScope(Arc<Scope>);

struct Scope {
    root: PathBuf,
    dir: Dir,
    identity: FileIdentity,
    relative_metadata: BTreeSet<PathBuf>,
    metadata_ids: BTreeSet<FileIdentity>,
    worktree_roots: BTreeSet<FileIdentity>,
    worktrees: Vec<Worktree>,
    refresh: RefreshQueue,
}

impl FileScope {
    pub(crate) fn new(
        root: PathBuf,
        worktrees: Vec<Worktree>,
        refresh: RefreshQueue,
    ) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if root
            .components()
            .any(|component| git_marker(component.as_os_str()))
            || worktrees.iter().any(|tree| {
                root.starts_with(&tree.common_git_dir) || root.starts_with(&tree.git_dir)
            })
        {
            return Err(unsafe_path());
        }
        let dir = Dir::open_ambient_dir(&root, ambient_authority())?;
        super::platform::require_plain_dir(&dir)?;
        let identity = FileIdentity::from(&dir.dir_metadata()?);
        let relative_metadata: BTreeSet<_> = worktrees
            .iter()
            .flat_map(|tree| [&tree.git_dir, &tree.common_git_dir])
            .filter_map(|path| path.strip_prefix(&root).ok())
            .map(Path::to_owned)
            .collect();
        let metadata_ids = relative_metadata
            .iter()
            .filter_map(|path| ambient_directory_identity(&root.join(path)).ok())
            .collect();
        let worktree_roots = worktrees
            .iter()
            .filter(|tree| tree.root_path.starts_with(&root))
            .filter_map(|tree| ambient_directory_identity(&tree.root_path).ok())
            .collect();
        let scope = Self(Arc::new(Scope {
            root,
            dir,
            identity,
            relative_metadata,
            metadata_ids,
            worktree_roots,
            worktrees,
            refresh,
        }));
        scope.check_root()?;
        Ok(scope)
    }

    pub(crate) fn root(&self) -> &Path {
        &self.0.root
    }

    pub(super) fn worktrees(&self) -> &[Worktree] {
        &self.0.worktrees
    }

    pub(super) fn check_root(&self) -> io::Result<()> {
        if ambient_directory_identity(self.root())? != self.0.identity {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn root_identity(&self) -> FileIdentity {
        self.0.identity
    }

    pub(crate) fn directory_identity(&self, path: &Path) -> io::Result<FileIdentity> {
        Ok(FileIdentity::from(&self.directory(path)?.dir_metadata()?))
    }

    pub(crate) fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        self.check_root()?;
        if !path.as_os_str().is_empty() {
            match self.entry(path)?.kind {
                EntryKind::Directory => {
                    self.directory_unchecked_root(path)?;
                }
                EntryKind::File => {
                    self.open_file_unchecked_root(path)?;
                }
                EntryKind::Link | EntryKind::Other => return Err(unsafe_path()),
            }
        }
        Ok(self.root().join(path))
    }

    pub(crate) fn entry(&self, path: &Path) -> io::Result<DirectoryEntry> {
        self.check_root()?;
        let (dir, name) = self.parent(path)?;
        self.entry_in(&dir, name, path.to_owned())
    }

    pub(super) fn entry_in(
        &self,
        dir: &Dir,
        name: &OsStr,
        path: PathBuf,
    ) -> io::Result<DirectoryEntry> {
        self.check_path(&path)?;
        let meta = dir.symlink_metadata(name)?;
        let identity = FileIdentity::from(&meta);
        self.check_metadata_identity(identity)?;
        let kind = if meta.is_symlink() || super::platform::is_reparse_point(&meta) {
            EntryKind::Link
        } else if meta.is_dir() {
            EntryKind::Directory
        } else if meta.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Ok(DirectoryEntry {
            path,
            kind,
            identity,
            hidden: name.as_encoded_bytes().starts_with(b".") || super::platform::is_hidden(&meta),
        })
    }

    pub(super) fn directory(&self, path: &Path) -> io::Result<Dir> {
        self.check_root()?;
        self.directory_unchecked_root(path)
    }

    pub(super) fn directory_unchecked_root(&self, path: &Path) -> io::Result<Dir> {
        self.check_path(path)?;
        let mut dir = self.0.dir.try_clone()?;
        for component in path.components() {
            dir = dir.open_dir_nofollow(component.as_os_str())?;
            super::platform::require_plain_dir(&dir)?;
            self.check_metadata_identity(FileIdentity::from(&dir.dir_metadata()?))?;
        }
        Ok(dir)
    }

    pub(super) fn parent<'a>(&self, path: &'a Path) -> io::Result<(Dir, &'a OsStr)> {
        self.check_path(path)?;
        let parent = path.parent().ok_or_else(unsafe_path)?;
        let name = path.file_name().ok_or_else(unsafe_path)?;
        Ok((self.directory_unchecked_root(parent)?, name))
    }

    pub(super) fn open_file_unchecked_root(&self, path: &Path) -> io::Result<File> {
        let (dir, name) = self.parent(path)?;
        let entry = self.entry_in(&dir, name, path.to_owned())?;
        if entry.kind != EntryKind::File {
            return Err(unsafe_path());
        }
        let file = open_file(&dir, name)?;
        if FileIdentity::from(&file.metadata()?) != entry.identity {
            return Err(stale());
        }
        Ok(file)
    }

    pub(super) fn check_path(&self, path: &Path) -> io::Result<()> {
        if path.components().any(|entry| match entry {
            Component::Normal(part) => !safe_name(part) || git_marker(part),
            _ => true,
        }) || self
            .0
            .relative_metadata
            .iter()
            .any(|meta| path.starts_with(meta))
        {
            return Err(unsafe_path());
        }
        Ok(())
    }

    fn check_metadata_identity(&self, identity: FileIdentity) -> io::Result<()> {
        if self.0.metadata_ids.contains(&identity) {
            return Err(unsafe_path());
        }
        Ok(())
    }

    pub(super) fn check_moveable(&self, dir: &Dir, name: &OsStr) -> io::Result<EntryKind> {
        let entry = self.entry_in(dir, name, PathBuf::from(name))?;
        if self.0.worktree_roots.contains(&entry.identity) {
            return Err(unsafe_path());
        }
        match entry.kind {
            EntryKind::Directory => {
                let child = dir.open_dir_nofollow(name)?;
                super::platform::require_plain_dir(&child)?;
                if FileIdentity::from(&child.dir_metadata()?) != entry.identity {
                    return Err(stale());
                }
                for child_name in super::platform::entry_names(&child)? {
                    self.check_moveable(&child, &child_name?)?;
                }
            }
            EntryKind::File => (),
            EntryKind::Link | EntryKind::Other => return Err(unsafe_path()),
        }
        Ok(entry.kind)
    }

    pub(super) fn mutate<T>(
        &self,
        paths: &[&Path],
        apply: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let mut worktrees = Vec::new();
        for path in paths {
            self.check_path(path)?;
            let absolute = self.root().join(path);
            worktrees.extend(
                self.worktrees()
                    .iter()
                    .filter(|tree| absolute.starts_with(&tree.root_path))
                    .cloned(),
            );
        }
        worktrees.sort_unstable();
        worktrees.dedup();
        write_worktree_files(self.root(), &worktrees, &self.0.refresh, || {
            self.check_root()?;
            apply()
        })
    }
}

fn ambient_directory_identity(path: &Path) -> io::Result<FileIdentity> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(stale());
    }
    let dir = Dir::open_ambient_dir(path, ambient_authority())?;
    super::platform::require_plain_dir(&dir)?;
    Ok(FileIdentity::from(&dir.dir_metadata()?))
}

pub(super) fn git_marker(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(OsStr::new(".git"))
}

pub(super) fn safe_name(name: &OsStr) -> bool {
    let mut components = Path::new(name).components();
    let valid = components.next() == Some(Component::Normal(name))
        && components.next().is_none()
        && !name.as_encoded_bytes().contains(&0);
    #[cfg(windows)]
    let valid = valid && {
        let name = name.to_string_lossy();
        if name.ends_with(['.', ' ']) || name.contains([':', '<', '>', '"', '|', '?', '*']) {
            return false;
        }
        let upper = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|rest| {
                matches!(
                    rest,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        !reserved
    };
    valid
}

pub(super) fn open_file(dir: &Dir, name: &OsStr) -> io::Result<File> {
    open_regular_file(dir, name, false)
}

pub(super) fn open_regular_file(dir: &Dir, name: &OsStr, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(!write).write(write).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = dir.open_with(name, &options)?;
    super::platform::require_plain_file(&file)?;
    Ok(file)
}

pub(super) fn protected_name(dir: &Dir) -> io::Result<OsString> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    loop {
        let stamp = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = OsString::from(format!(".patchfolio-{}-{stamp}.tmp", std::process::id()));
        match dir.symlink_metadata(&name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(name),
            Ok(_) => (),
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn stale() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "file or folder has changed")
}

pub(super) fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid or protected workspace path",
    )
}
