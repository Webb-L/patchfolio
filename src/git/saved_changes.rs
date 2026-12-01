//! Stash, application-owned shelves, and file-level patch exchange.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

pub use crate::storage::{ChangeList, Shelf};
use crate::storage::{SavedStore, StoredShelf};

use super::{
    GitError, Mode,
    changes::{ChangeList as WorktreeChanges, Side},
    execute, git_command,
    history::oid,
    invoke,
    operations::operation_in_progress,
    pipe_input,
    repository::{RefreshQueue, Worktree, WriteError, WriteScope, git_string},
    run,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stash {
    pub index: usize,
    pub id: String,
    pub label: String,
}

pub enum SavedAction {
    SaveStash { name: String, paths: Vec<PathBuf> },
    ApplyStash(usize),
    PopStash(usize),
    DropStash(usize),
    SaveShelf { name: String, paths: Vec<PathBuf> },
    RestoreShelf(String),
    SaveList { name: String, paths: Vec<PathBuf> },
    RemoveList(String),
    ExportPatch { path: PathBuf, paths: Vec<PathBuf> },
    ImportPatch(PathBuf),
}

pub struct SavedChanges {
    tree: Worktree,
    store: SavedStore,
    pub stashes: Vec<Stash>,
    pub shelves: Vec<Shelf>,
    pub lists: Vec<ChangeList>,
}

impl SavedChanges {
    pub fn read(tree: &Worktree) -> Result<Self, GitError> {
        Self::read_store(tree, SavedStore::standard()?)
    }

    pub fn read_at(tree: &Worktree, directory: &Path) -> Result<Self, GitError> {
        Self::read_store(tree, SavedStore::new(directory))
    }

    fn read_store(tree: &Worktree, store: SavedStore) -> Result<Self, GitError> {
        Ok(Self {
            tree: tree.clone(),
            stashes: stashes(tree)?,
            shelves: store.shelves(&tree.common_git_dir)?,
            lists: store.lists(&tree.root_path)?,
            store,
        })
    }

    pub fn apply(&self, action: SavedAction, queue: &RefreshQueue) -> Result<(), WriteError> {
        let scope = match action {
            SavedAction::SaveStash { .. }
            | SavedAction::ApplyStash(_)
            | SavedAction::PopStash(_)
            | SavedAction::DropStash(_)
            | SavedAction::SaveShelf { .. }
            | SavedAction::RestoreShelf(_) => WriteScope::Shared,
            _ => WriteScope::Worktree,
        };
        self.tree.selection(()).write_locked(scope, queue, |tree| {
            match action {
                SavedAction::SaveStash { name, paths } => {
                    ensure_ready(tree)?;
                    if !paths.is_empty() {
                        return Err(invalid("use a shelf to save selected files").into());
                    }
                    // Stash builds its own pathspecs to remove the captured untracked files.
                    let mut args = vec![
                        "--no-literal-pathspecs",
                        "stash",
                        "push",
                        "--include-untracked",
                    ];
                    if !name.trim().is_empty() {
                        require_label(&name)?;
                        args.extend(["--message", name.trim()]);
                    }
                    let previous = stashes(tree)?;
                    write(tree, &args)?;
                    if stashes(tree)? == previous {
                        return Err(invalid("there were no changes to stash").into());
                    }
                }
                SavedAction::ApplyStash(index)
                | SavedAction::PopStash(index)
                | SavedAction::DropStash(index) => {
                    let selected = self.stashes.get(index).ok_or(WriteError::Stale)?;
                    if stashes(tree)?.get(index) != Some(selected) {
                        return Err(WriteError::Stale);
                    }
                    if !matches!(action, SavedAction::DropStash(_)) {
                        ensure_ready(tree)?;
                        let changes = WorktreeChanges::read(tree, &AtomicBool::new(false))?;
                        if !changes.files(Side::Staged).is_empty() {
                            return Err(invalid(
                                "commit or save the staged changes before applying a stash",
                            )
                            .into());
                        }
                        write(tree, &["stash", "apply", "--index", &selected.id])?;
                    }
                    if !matches!(action, SavedAction::ApplyStash(_)) {
                        drop_stash(tree, selected)?;
                    }
                }
                SavedAction::SaveShelf { name, paths } => self.shelve(tree, &name, &paths)?,
                SavedAction::RestoreShelf(id) => self.restore_shelf(tree, &id)?,
                SavedAction::SaveList { name, mut paths } => {
                    require_label(&name)?;
                    if paths.iter().any(|path| !valid_git_path(path)) {
                        return Err(invalid("invalid change list path").into());
                    }
                    paths.sort();
                    paths.dedup();
                    self.save_list(tree, name.trim(), Some(&paths))?;
                }
                SavedAction::RemoveList(name) => self.save_list(tree, &name, None)?,
                SavedAction::ExportPatch { path, paths } => export_patch(tree, &path, &paths)?,
                SavedAction::ImportPatch(path) => {
                    ensure_ready(tree)?;
                    if !path.is_absolute() || !path.metadata().map_err(GitError::from)?.is_file() {
                        return Err(invalid("expected a patch file").into());
                    }
                    let patch = fs::read(path).map_err(GitError::from)?;
                    if patch.is_empty() {
                        return Err(invalid("the patch is empty").into());
                    }
                    apply_patch(tree, &patch, None, false)?;
                }
            }
            Ok(())
        })
    }

    fn save_list(
        &self,
        tree: &Worktree,
        name: &str,
        paths: Option<&[PathBuf]>,
    ) -> Result<(), WriteError> {
        if !self
            .store
            .save_list(&tree.root_path, name, paths, &self.lists)
            .map_err(GitError::from)?
        {
            return Err(WriteError::Stale);
        }
        Ok(())
    }

    fn shelve(&self, tree: &Worktree, name: &str, paths: &[PathBuf]) -> Result<(), WriteError> {
        ensure_ready(tree)?;
        require_label(name)?;
        if paths.is_empty() {
            return Err(invalid("select files to shelve").into());
        }
        let snapshot = Snapshot::capture(tree, paths)?;
        let shelf = StoredShelf {
            repository: tree.common_git_dir.as_os_str().to_owned(),
            name: name.trim().to_owned(),
            paths: snapshot
                .paths
                .iter()
                .map(|path| path.as_os_str().to_owned())
                .collect(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)
                .map_err(GitError::from)?
                .as_secs(),
            base: snapshot.base.clone(),
            staged: snapshot.staged.clone(),
            worktree: snapshot.worktree.clone(),
            untracked: snapshot.untracked.clone(),
        };
        let roots = format!(
            "{}\n{}\n{}\n{}\n",
            shelf.base, shelf.staged, shelf.worktree, shelf.untracked
        );
        let pack = input(
            tree,
            None,
            &["pack-objects", "--quiet", "--stdout", "--revs"].map(OsStr::new),
            roots.as_bytes(),
        )?;
        self.store
            .save_shelf(&shelf, &pack)
            .map_err(GitError::from)?;

        let scratch = PrivateIndex::new(tree)?;
        let combined = snapshot.combined_worktree(tree, &scratch)?;
        let staged = diff_patch(tree, &snapshot.base, &snapshot.staged)?;
        let worktree = diff_patch(tree, &snapshot.base, &combined)?;
        edit_selected(tree, &staged, &worktree, true, || {
            ensure_ready(tree)?;
            if Snapshot::capture(tree, paths)? != snapshot {
                return Err(WriteError::Stale);
            }
            Ok(())
        })
    }

    fn restore_shelf(&self, tree: &Worktree, id: &str) -> Result<(), WriteError> {
        ensure_ready(tree)?;
        let selected = self
            .shelves
            .iter()
            .find(|shelf| shelf.id == id)
            .ok_or(WriteError::Stale)?;
        let (shelf, mut input_pack) = self.store.open_shelf(id).map_err(GitError::from)?;
        let paths: BTreeSet<_> = shelf.paths.into_iter().map(PathBuf::from).collect();
        if shelf.repository != tree.common_git_dir.as_os_str()
            || shelf.name != selected.name
            || shelf.created_at != selected.created_at
            || !paths.iter().eq(selected.paths.iter())
            || paths.is_empty()
            || paths.iter().any(|path| !valid_git_path(path))
        {
            return Err(WriteError::Stale);
        }
        for object in [
            &shelf.base,
            &shelf.staged,
            &shelf.worktree,
            &shelf.untracked,
        ] {
            oid(object.as_bytes()).map_err(GitError::from)?;
        }
        let current = WorktreeChanges::read(tree, &AtomicBool::new(false))?;
        let head = current.head();
        ensure_clean_selection(&current, &paths)?;
        for path in &paths {
            inspect_path(tree, path)?;
        }
        let mut pack = Vec::new();
        input_pack.read_to_end(&mut pack).map_err(GitError::from)?;
        input(tree, None, &["unpack-objects", "-q"].map(OsStr::new), &pack)?;
        let original = tree_entries(tree, &shelf.base, &paths)?;
        let current_base = head
            .map(|head| tree_entries(tree, head, &paths))
            .transpose()?
            .unwrap_or_default();
        if current_base != original {
            return Err(invalid("selected paths differ from the shelf base").into());
        }
        let untracked = tree_entries(tree, &shelf.untracked, &paths)?;
        ensure_absent(tree, untracked.keys())?;

        let snapshot = Snapshot {
            head: head.map(str::to_owned),
            paths,
            base: shelf.base,
            staged: shelf.staged,
            worktree: shelf.worktree,
            untracked: shelf.untracked,
        };
        let (staged, worktree) = snapshot.patches(tree)?;
        edit_selected(tree, &staged, &worktree, false, || {
            ensure_ready(tree)?;
            let latest = WorktreeChanges::read(tree, &AtomicBool::new(false))?;
            if latest.head() != head {
                return Err(WriteError::Stale);
            }
            ensure_clean_selection(&latest, &snapshot.paths)?;
            ensure_absent(tree, untracked.keys())?;
            Ok(())
        })
    }
}

fn invalid(message: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

fn require_label(label: &str) -> Result<(), GitError> {
    if label.trim().is_empty() || label.contains(['\0', '\r', '\n']) {
        return Err(invalid("expected a nonempty name on one line"));
    }
    Ok(())
}

fn ensure_ready(tree: &Worktree) -> Result<(), GitError> {
    if operation_in_progress(tree)?
        || !run(
            &tree.root_path,
            &["ls-files", "--unmerged", "-z"].map(OsStr::new),
        )?
        .is_empty()
    {
        return Err(invalid("finish the current Git operation first"));
    }
    Ok(())
}

fn stashes(tree: &Worktree) -> Result<Vec<Stash>, GitError> {
    let raw = run(
        &tree.root_path,
        &["stash", "list", "-z", "--format=%H%x00%gs"].map(OsStr::new),
    )?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields = raw
        .strip_suffix(b"\0")
        .ok_or_else(|| invalid("invalid stash list"))?
        .split(|&byte| byte == 0);
    let mut result = Vec::new();
    while let Some(id) = fields.next() {
        let label = fields
            .next()
            .ok_or_else(|| invalid("invalid stash label"))?;
        result.push(Stash {
            index: result.len(),
            id: oid(id)?,
            label: String::from_utf8_lossy(label).into_owned(),
        });
    }
    Ok(result)
}

fn drop_stash(tree: &Worktree, selected: &Stash) -> Result<(), WriteError> {
    if stashes(tree)?.get(selected.index) != Some(selected) {
        return Err(WriteError::Stale);
    }
    write(
        tree,
        &["stash", "drop", &format!("stash@{{{}}}", selected.index)],
    )?;
    Ok(())
}

fn write(tree: &Worktree, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let args: Vec<_> = args.iter().map(OsStr::new).collect();
    execute(&tree.root_path, &args, Mode::Write, |_| {})?.checked()
}

fn input(
    tree: &Worktree,
    index: Option<&Path>,
    args: &[&OsStr],
    data: &[u8],
) -> Result<Vec<u8>, GitError> {
    let mut command = git_command(&tree.root_path, Mode::Write)?;
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", dunce::simplified(index));
    }
    pipe_input(command, args, data, |stdout| {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

fn object_output(bytes: &[u8]) -> Result<String, GitError> {
    let id = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid("invalid object output"))?;
    Ok(oid(id)?)
}

fn valid_git_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && path.components().all(|part| {
            matches!(part, Component::Normal(name) if !name.to_string_lossy().eq_ignore_ascii_case(".git"))
        })
}

fn inspect_path(tree: &Worktree, path: &Path) -> Result<(), GitError> {
    let destination = tree.root_path.join(path);
    for relative in path
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        match tree.root_path.join(relative).symlink_metadata() {
            Ok(meta) if !meta.is_dir() => {
                return Err(invalid("a shelf path has a non-directory ancestor"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    match destination.symlink_metadata() {
        Ok(meta) if meta.is_file() || meta.is_symlink() => Ok(()),
        Ok(_) => Err(invalid("only file changes can be saved or restored")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn ensure_absent<'a>(
    tree: &Worktree,
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<(), GitError> {
    for path in paths {
        inspect_path(tree, path)?;
        match tree.root_path.join(path).symlink_metadata() {
            Ok(_) => return Err(invalid("a file already exists at an untracked shelf path")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn pathspec(paths: &BTreeSet<PathBuf>) -> Vec<u8> {
    let mut output = Vec::new();
    for path in paths {
        output.extend(path.as_os_str().as_encoded_bytes());
        output.push(0);
    }
    output
}

fn related(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn ensure_clean_selection(
    current: &WorktreeChanges,
    selected: &BTreeSet<PathBuf>,
) -> Result<(), GitError> {
    let dirty = [Side::Staged, Side::Unstaged]
        .into_iter()
        .flat_map(|side| current.files(side));
    for change in dirty {
        let file = change.file();
        if selected.iter().any(|path| {
            related(path, &file.path)
                || file.old_path.as_ref().is_some_and(|old| related(path, old))
        }) {
            return Err(invalid(
                "commit or save existing changes on the shelf paths first",
            ));
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    head: Option<String>,
    paths: BTreeSet<PathBuf>,
    base: String,
    staged: String,
    worktree: String,
    untracked: String,
}

impl Snapshot {
    fn capture(tree: &Worktree, selection: &[PathBuf]) -> Result<Self, GitError> {
        let current = WorktreeChanges::read(tree, &AtomicBool::new(false))?;
        let records: Vec<_> = [Side::Staged, Side::Unstaged]
            .into_iter()
            .flat_map(|side| current.files(side))
            .collect();
        let mut paths = BTreeSet::new();
        let mut pending: BTreeSet<_> = selection.iter().collect();
        for change in &records {
            let file = change.file();
            if !selection.is_empty()
                && !selection
                    .iter()
                    .any(|path| *path == file.path || Some(path) == file.old_path.as_ref())
            {
                continue;
            }
            pending.remove(&file.path);
            paths.insert(file.path.clone());
            if let Some(old) = &file.old_path {
                pending.remove(old);
                paths.insert(old.clone());
            }
        }
        if paths.is_empty() || !pending.is_empty() || paths.iter().any(|path| !valid_git_path(path))
        {
            return Err(invalid("select current file changes"));
        }
        for path in &paths {
            inspect_path(tree, path)?;
        }
        let new_files: BTreeSet<_> = records
            .iter()
            .filter(|change| change.is_untracked() && paths.contains(&change.file().path))
            .map(|change| change.file().path.clone())
            .collect();
        let head = current.head().map(str::to_owned);
        let base_entries = if let Some(head) = &head {
            tree_entries(tree, head, &paths)?
        } else {
            Entries::new()
        };
        let index_records = run(
            &tree.root_path,
            &["ls-files", "--stage", "-z"].map(OsStr::new),
        )?;
        let staged_entries = entries(&index_records, &paths, true)?;
        for path in staged_entries
            .keys()
            .filter(|path| !base_entries.contains_key(*path))
        {
            if !current
                .files(Side::Staged)
                .iter()
                .any(|change| change.file().path == *path)
            {
                return Err(invalid(
                    "stage or unstage intent-to-add entries before saving",
                ));
            }
        }
        let scratch = PrivateIndex::new(tree)?;
        let base = scratch.tree_from_entries(tree, &base_entries)?;
        let staged = scratch.tree_from_entries(tree, &staged_entries)?;
        let tracked: BTreeSet<_> = staged_entries
            .keys()
            .filter(|path| !new_files.contains(*path))
            .cloned()
            .collect();
        scratch.add(tree, &tracked)?;
        let worktree = scratch.tree(tree)?;
        scratch.run(tree, &["read-tree", "--empty"])?;
        scratch.add(tree, &new_files)?;
        let untracked = scratch.tree(tree)?;
        Ok(Self {
            head,
            paths,
            base,
            staged,
            worktree,
            untracked,
        })
    }

    fn combined_worktree(
        &self,
        tree: &Worktree,
        scratch: &PrivateIndex,
    ) -> Result<String, GitError> {
        let mut worktree = tree_entries(tree, &self.worktree, &self.paths)?;
        worktree.extend(tree_entries(tree, &self.untracked, &self.paths)?);
        scratch.tree_from_entries(tree, &worktree)
    }

    fn patches(&self, tree: &Worktree) -> Result<(Vec<u8>, Vec<u8>), GitError> {
        let scratch = PrivateIndex::new(tree)?;
        let worktree = self.combined_worktree(tree, &scratch)?;
        let base =
            scratch.tree_from_entries(tree, &tree_entries(tree, &self.base, &self.paths)?)?;
        let staged =
            scratch.tree_from_entries(tree, &tree_entries(tree, &self.staged, &self.paths)?)?;
        Ok((
            diff_patch(tree, &base, &staged)?,
            diff_patch(tree, &base, &worktree)?,
        ))
    }
}

type Entries = BTreeMap<PathBuf, (String, String)>;

fn tree_entries(
    tree: &Worktree,
    revision: &str,
    paths: &BTreeSet<PathBuf>,
) -> Result<Entries, GitError> {
    let raw = run(
        &tree.root_path,
        &["ls-tree", "-r", "-z", "--full-tree", revision].map(OsStr::new),
    )?;
    entries(&raw, paths, false)
}

fn entries(bytes: &[u8], paths: &BTreeSet<PathBuf>, index: bool) -> Result<Entries, GitError> {
    let mut result = Entries::new();
    for record in bytes
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let mut parts = record.splitn(2, |&byte| byte == b'\t');
        let header = parts.next().unwrap_or_default();
        let path = PathBuf::from(git_string(
            parts.next().ok_or_else(|| invalid("invalid tree entry"))?,
        )?);
        if !paths.contains(&path) {
            continue;
        }
        let mut fields = header.split(|&byte| byte == b' ');
        let mode = fields.next().unwrap_or_default();
        if !matches!(mode, b"100644" | b"100755" | b"120000") {
            return Err(invalid(
                "submodules and special file modes cannot be shelved",
            ));
        }
        let first = fields.next().unwrap_or_default();
        let second = fields.next().unwrap_or_default();
        let id = if index {
            if second != b"0" {
                return Err(invalid("resolve Git conflicts before saving changes"));
            }
            oid(first)?
        } else {
            oid(second)?
        };
        result.insert(path, (String::from_utf8_lossy(mode).into_owned(), id));
    }
    Ok(result)
}

struct PrivateIndex {
    _directory: tempfile::TempDir,
    path: PathBuf,
}

impl PrivateIndex {
    fn new(tree: &Worktree) -> Result<Self, GitError> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("index");
        let index = Self {
            _directory: directory,
            path,
        };
        index.run(tree, &["read-tree", "--empty"])?;
        Ok(index)
    }

    fn run(&self, tree: &Worktree, args: &[&str]) -> Result<Vec<u8>, GitError> {
        let mut command = git_command(&tree.root_path, Mode::Write)?;
        command.env("GIT_INDEX_FILE", dunce::simplified(&self.path));
        let args: Vec<_> = args.iter().map(OsStr::new).collect();
        invoke(command, &args, Mode::Write, |_| {})?.checked()
    }

    fn tree(&self, tree: &Worktree) -> Result<String, GitError> {
        object_output(&self.run(tree, &["write-tree"])?)
    }

    fn tree_from_entries(&self, tree: &Worktree, records: &Entries) -> Result<String, GitError> {
        self.run(tree, &["read-tree", "--empty"])?;
        let mut commands = Vec::new();
        for (path, (mode, id)) in records {
            write!(&mut commands, "{mode} {id}\t")?;
            commands.extend(path.as_os_str().as_encoded_bytes());
            commands.push(0);
        }
        if !commands.is_empty() {
            input(
                tree,
                Some(&self.path),
                &["update-index", "-z", "--index-info"].map(OsStr::new),
                &commands,
            )?;
        }
        self.tree(tree)
    }

    fn add(&self, tree: &Worktree, paths: &BTreeSet<PathBuf>) -> Result<(), GitError> {
        if !paths.is_empty() {
            input(
                tree,
                Some(&self.path),
                &[
                    "add",
                    "--all",
                    "--sparse",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ]
                .map(OsStr::new),
                &pathspec(paths),
            )?;
        }
        Ok(())
    }
}

fn export_patch(
    tree: &Worktree,
    destination: &Path,
    selection: &[PathBuf],
) -> Result<(), GitError> {
    ensure_ready(tree)?;
    if !destination.is_absolute() {
        return Err(invalid("expected an absolute patch destination"));
    }
    let snapshot = Snapshot::capture(tree, selection)?;
    let scratch = PrivateIndex::new(tree)?;
    let combined = snapshot.combined_worktree(tree, &scratch)?;
    let patch = diff_patch(tree, &snapshot.base, &combined)?;
    if patch.is_empty() {
        return Err(invalid("the selected files have no working-tree patch"));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("invalid patch destination"))?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    output.write_all(&patch)?;
    output.as_file().sync_all()?;
    output
        .persist_noclobber(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

fn diff_patch(tree: &Worktree, before: &str, after: &str) -> Result<Vec<u8>, GitError> {
    run(
        &tree.root_path,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            before,
            after,
            "--",
        ]
        .map(OsStr::new),
    )
}

fn apply_patch(
    tree: &Worktree,
    patch: &[u8],
    draft: Option<&Path>,
    reverse: bool,
) -> Result<(), GitError> {
    if patch.is_empty() {
        return Ok(());
    }
    let mut args = vec![
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--whitespace=nowarn",
        "-p1",
    ];
    if draft.is_some() {
        args.push("--cached");
    }
    if reverse {
        args.push("--reverse");
    }
    let args: Vec<_> = args.into_iter().map(OsStr::new).collect();
    input(tree, draft, &args, patch)?;
    Ok(())
}

fn edit_selected(
    tree: &Worktree,
    staged: &[u8],
    worktree: &[u8],
    reverse: bool,
    revalidate: impl FnOnce() -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    let index = tree.git_path("index")?;
    let parent = index.parent().expect("Git index parent");
    // Hold Git's actual index lock while editing a private copy and updating the selected paths.
    let mut lock = tempfile::Builder::new()
        .prefix(index.file_name().expect("Git index name"))
        .suffix(".lock")
        .rand_bytes(0)
        .tempfile_in(parent)
        .map_err(GitError::from)?;
    revalidate()?;
    if !staged.is_empty() {
        let draft = PrivateIndex::new(tree)?;
        match fs::copy(&index, &draft.path) {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(GitError::from(error).into()),
        }
        apply_patch(tree, staged, Some(&draft.path), reverse)?;
        let mut updated = fs::File::open(&draft.path).map_err(GitError::from)?;
        lock.as_file()
            .set_permissions(updated.metadata().map_err(GitError::from)?.permissions())
            .map_err(GitError::from)?;
        io::copy(&mut updated, &mut lock).map_err(GitError::from)?;
        lock.as_file().sync_all().map_err(GitError::from)?;
    }
    apply_patch(tree, worktree, None, reverse)?;
    if !staged.is_empty()
        && let Err(error) = lock.persist(&index)
    {
        if let Err(rollback) = apply_patch(tree, worktree, None, !reverse) {
            let cause = io::Error::other(format!(
                "could not publish the index: {}; worktree rollback failed: {rollback}",
                error.error
            ));
            return Err(GitError::from(cause).into());
        }
        return Err(GitError::from(error.error).into());
    }
    Ok(())
}
