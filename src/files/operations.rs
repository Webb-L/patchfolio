use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::ignore::ListingRules;
use super::path::{
    DirectoryEntry, EntryKind, FileIdentity, FileScope, open_file, stale, unsafe_path,
};
use super::platform::{Stage, create_file, entry_names, rename, require_plain_dir};

#[derive(Clone, Debug)]
pub(crate) struct ListedEntry {
    pub entry: DirectoryEntry,
    pub hidden: bool,
    pub ignored: bool,
}

fn decorate_entries(
    _dir: &Dir,
    entries: Vec<DirectoryEntry>,
    rules: Option<&ListingRules>,
    cancel: Option<&AtomicBool>,
) -> Vec<ListedEntry> {
    let mut listed = Vec::with_capacity(entries.len());
    for entry in entries {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
            return Vec::new();
        }
        let ignored = rules
            .is_some_and(|rules| rules.ignored(&entry.path, entry.kind == EntryKind::Directory));
        let hidden = entry.hidden;
        #[cfg(target_os = "macos")]
        let hidden = hidden
            || entry
                .path
                .file_name()
                .is_some_and(|name| super::platform::has_hidden_flag(_dir, name));
        listed.push(ListedEntry {
            hidden,
            ignored,
            entry,
        });
    }
    listed
}

impl FileScope {
    pub(crate) fn entries(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Vec<DirectoryEntry>> {
        let dir = self.directory(path)?;
        self.entries_in(&dir, path, cancel)
    }

    pub(crate) fn listed_entries(
        &self,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Vec<ListedEntry>> {
        let dir = self.directory(path)?;
        let entries = self.entries_in(&dir, path, cancel)?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let rules = ListingRules::for_listing(self, path, &dir, cancel);
        Ok(decorate_entries(&dir, entries, rules.as_ref(), cancel))
    }

    pub(crate) fn list_tree(
        &self,
        cancel: &AtomicBool,
        mut descend: impl FnMut(&Path) -> bool,
        mut listed: impl FnMut(PathBuf, Vec<ListedEntry>),
    ) -> io::Result<()> {
        let mut pending = vec![(PathBuf::new(), Some(ListingRules::default()))];
        let mut unreadable = None;
        while let Some((path, parent_rules)) = pending.pop() {
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            let result = self.directory(&path).and_then(|dir| {
                let entries = self.entries_in(&dir, &path, Some(cancel))?;
                Ok((dir, entries))
            });
            let (dir, entries) = match result {
                Ok(result) => result,
                Err(error) if path.as_os_str().is_empty() => return Err(error),
                Err(error) => {
                    unreadable.get_or_insert(error);
                    continue;
                }
            };
            if entries.is_empty() {
                listed(path, Vec::new());
                continue;
            }
            let rules = parent_rules.and_then(|parent| parent.descend(self, &path, &dir));
            for entry in entries.iter().rev() {
                if entry.kind == EntryKind::Directory && descend(&entry.path) {
                    pending.push((entry.path.clone(), rules.clone()));
                }
            }
            listed(
                path,
                decorate_entries(&dir, entries, rules.as_ref(), Some(cancel)),
            );
        }
        unreadable.map_or(Ok(()), Err)
    }

    pub(super) fn entries_in(
        &self,
        dir: &Dir,
        path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Vec<DirectoryEntry>> {
        let mut result = Vec::new();
        for name in entry_names(dir)? {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
                return Ok(Vec::new());
            }
            let name = name?;
            let path = path.join(&name);
            match self.entry_in(dir, &name, path) {
                Ok(item) => result.push(item),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        result.sort_unstable_by(|a, b| {
            (a.kind != EntryKind::Directory, &a.path)
                .cmp(&(b.kind != EntryKind::Directory, &b.path))
        });
        Ok(result)
    }

    pub(crate) fn create(&self, path: &Path, directory: bool) -> io::Result<()> {
        self.mutate(&[path], || {
            let (parent, name) = self.parent(path)?;
            self.check_parent(path, &parent)?;
            if directory {
                parent.create_dir(name)
            } else {
                create_file(&parent, name).map(drop)
            }
        })
    }

    pub(crate) fn rename(&self, source: &Path, target: &Path) -> io::Result<()> {
        self.mutate(&[source, target], || {
            let (from, name) = self.parent(source)?;
            let (to, target_name) = self.parent(target)?;
            if target.starts_with(source) {
                return Err(unsafe_path());
            }
            let expected = self.entry_in(&from, name, source.to_owned())?;
            self.check_destination(&expected, target)?;
            self.check_moveable(&from, name)?;
            if self.entry(source)? != expected {
                return Err(stale());
            }
            self.check_parent(target, &to)?;
            rename(&from, name, &to, target_name, false)
        })
    }

    pub(crate) fn copy(&self, source: &Path, target: &Path) -> io::Result<()> {
        self.mutate(&[source, target], || {
            let (from, name) = self.parent(source)?;
            let (to, target_name) = self.parent(target)?;
            if target.starts_with(source) {
                return Err(unsafe_path());
            }
            let expected = self.entry_in(&from, name, source.to_owned())?;
            self.check_destination(&expected, target)?;
            self.check_moveable(&from, name)?;
            let stage = Stage::new(&to)?;
            let staged = OsStr::new("copy");
            self.copy_entry(&from, name, stage.dir(), staged)?;
            if self.entry(source)? != expected {
                return Err(stale());
            }
            self.check_parent(target, &to)?;
            rename(stage.dir(), staged, &to, target_name, false)
        })
    }

    fn copy_entry(&self, from: &Dir, name: &OsStr, to: &Dir, target: &OsStr) -> io::Result<()> {
        let entry = self.entry_in(from, name, name.into())?;
        let metadata = from.symlink_metadata(name)?;
        match entry.kind {
            EntryKind::Directory => {
                let source = from.open_dir_nofollow(name)?;
                require_plain_dir(&source)?;
                if FileIdentity::from(&source.dir_metadata()?) != FileIdentity::from(&metadata) {
                    return Err(stale());
                }
                to.create_dir(target)?;
                let destination = to.open_dir_nofollow(target)?;
                require_plain_dir(&destination)?;
                for name in entry_names(&source)? {
                    let name = name?;
                    self.copy_entry(&source, &name, &destination, &name)?;
                }
                to.set_permissions(target, metadata.permissions())?;
            }
            EntryKind::File => {
                let mut source = open_file(from, name)?;
                if FileIdentity::from(&source.metadata()?) != FileIdentity::from(&metadata) {
                    return Err(stale());
                }
                let mut destination = create_file(to, target)?;
                io::copy(&mut source, &mut destination)?;
                let current = source.metadata()?;
                if current.len() != metadata.len() || current.modified()? != metadata.modified()? {
                    return Err(stale());
                }
                destination.set_permissions(metadata.permissions())?;
                destination.sync_all()?;
            }
            EntryKind::Link | EntryKind::Other => return Err(unsafe_path()),
        }
        if self.entry_in(from, name, name.into())? != entry {
            return Err(stale());
        }
        Ok(())
    }

    pub(crate) fn trash(&self, path: &Path) -> io::Result<()> {
        #[cfg(windows)]
        let recycle = super::platform::recycle;
        #[cfg(not(windows))]
        let recycle = |path: &Path| {
            let context = trash::TrashContext::new();
            #[cfg(target_os = "macos")]
            let context = {
                use trash::macos::{DeleteMethod, TrashContextExtMacos};
                let mut context = context;
                // Finder automation can block on a separate system permission prompt.
                context.set_delete_method(DeleteMethod::NsFileManager);
                context
            };
            context.delete(path).map_err(io::Error::other)
        };
        self.trash_with(path, recycle)
    }

    pub(super) fn trash_with(
        &self,
        path: &Path,
        recycle: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        self.mutate(&[path], || {
            let (parent, name) = self.parent(path)?;
            let expected = self.entry_in(&parent, name, path.to_owned())?;
            self.check_moveable(&parent, name)?;
            if self.entry(path)? != expected {
                return Err(stale());
            }
            self.check_parent(path, &parent)?;
            recycle(&self.root().join(path))
        })
    }

    pub(super) fn check_parent(&self, path: &Path, expected: &Dir) -> io::Result<()> {
        self.check_root()?;
        let (parent, _) = self.parent(path)?;
        if FileIdentity::from(&parent.dir_metadata()?)
            != FileIdentity::from(&expected.dir_metadata()?)
        {
            return Err(stale());
        }
        Ok(())
    }

    fn check_destination(&self, source: &DirectoryEntry, target: &Path) -> io::Result<()> {
        if source.kind != EntryKind::Directory {
            return Ok(());
        }
        for parent in target.ancestors().skip(1) {
            let dir = self.directory_unchecked_root(parent)?;
            if FileIdentity::from(&dir.dir_metadata()?) == source.identity() {
                return Err(unsafe_path());
            }
        }
        Ok(())
    }
}
