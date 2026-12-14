//! Selections bind the rendered Git patch to its original index, HEAD and worktree.
pub(crate) mod commit_template;

use super::{
    GitError, Mode,
    diff::{FileChange, FileDiff, FileStatus, Hunk, parse_hunks},
    execute,
    operations::operation_in_progress,
    repository::{RefreshQueue, Worktree, WriteError, WriteScope, git_string},
};
use crate::files::{
    EncodedImage, FileScope, MAX_IMAGE_BYTES, MAX_SVG_BYTES, image_format, svg_path,
};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

fn invalid(message: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Unstaged,
    Staged,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    file: FileChange,
    untracked: bool,
    regular: bool,
}

impl Change {
    pub(crate) fn is_untracked(&self) -> bool {
        self.untracked
    }

    pub fn file(&self) -> &FileChange {
        &self.file
    }

    fn paths(&self) -> impl Iterator<Item = &OsStr> {
        self.file
            .old_path
            .iter()
            .chain([&self.file.path])
            .map(|p| p.as_os_str())
    }

    fn batchable(&self) -> bool {
        self.regular
            && matches!(
                self.file.status,
                FileStatus::Added | FileStatus::Modified | FileStatus::Deleted
            )
    }

    pub(crate) fn discardable(&self) -> bool {
        self.regular
            && !self.untracked
            && matches!(self.file.status, FileStatus::Modified | FileStatus::Deleted)
    }

    pub(crate) fn review(
        &self,
        tree: &Worktree,
        side: Side,
        cancel: &AtomicBool,
    ) -> Result<Option<Review>, GitError> {
        // A preview only needs the object IDs in a binary diff. Keep the full diff for
        // path pairs, where Git can return more than one patch section.
        let mut patch_mode = if self.regular && self.file.old_path.is_none() {
            PatchMode::Preview
        } else {
            PatchMode::Full
        };
        let Some(mut basis) = snapshot(tree, side, self, cancel, patch_mode)? else {
            return Ok(None);
        };
        if patch_mode == PatchMode::Preview && basis.binary && binary_header(&basis.patch).is_none()
        {
            patch_mode = PatchMode::Full;
            let Some(full) = snapshot(tree, side, self, cancel, patch_mode)? else {
                return Ok(None);
            };
            basis = full;
        }
        let diff = if self.file.status == FileStatus::Unmerged {
            FileDiff::Conflict
        } else if basis.binary {
            FileDiff::Binary
        } else {
            FileDiff::Text(parse_hunks(&basis.patch)?)
        };
        Ok(Some(Review {
            tree: tree.clone(),
            side,
            file: self.clone(),
            basis,
            diff,
            patch_mode,
        }))
    }
}

#[derive(Clone, Default, Debug, Eq, PartialEq)]
struct Head {
    oid: Option<String>,
    branch: OsString,
}

#[derive(Default)]
struct Status {
    head: Head,
    staged: Vec<Change>,
    unstaged: Vec<Change>,
}

impl Status {
    fn files(&self, side: Side) -> &[Change] {
        match side {
            Side::Staged => &self.staged,
            Side::Unstaged => &self.unstaged,
        }
    }
}

fn read(tree: &Worktree, args: &[&OsStr], cancel: &AtomicBool) -> Result<Vec<u8>, GitError> {
    execute(&tree.root_path, args, Mode::BackgroundRead(cancel), |_| {})?.checked()
}

fn status<'a>(
    tree: &Worktree,
    paths: impl IntoIterator<Item = &'a OsStr>,
    cancel: &AtomicBool,
) -> Result<Status, GitError> {
    let mut args: Vec<_> = [
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--no-ahead-behind",
        "--untracked-files=all",
        "--find-renames",
        "--ignore-submodules=none",
        "--",
    ]
    .map(OsStr::new)
    .into();
    args.extend(paths);
    let output = read(tree, &args, cancel)?;
    let mut result = Status::default();
    let mut records = output
        .strip_suffix(b"\0")
        .ok_or_else(|| invalid("unterminated Git status"))?
        .split(|&b| b == 0);
    while let Some(record) = records.next() {
        if let Some(value) = record.strip_prefix(b"# branch.oid ") {
            result.head.oid =
                (value != b"(initial)").then(|| String::from_utf8_lossy(value).into_owned());
            continue;
        }
        if let Some(value) = record.strip_prefix(b"# branch.head ") {
            result.head.branch = git_string(value)?;
            continue;
        }
        let fields_count = match record.first() {
            Some(b'1') => 9,
            Some(b'2') => 10,
            Some(b'u') => 11,
            Some(b'?') => 2,
            Some(b'#') => continue,
            _ => return Err(invalid("invalid Git status record")),
        };
        let fields: Vec<_> = record.splitn(fields_count, |&b| b == b' ').collect();
        if fields.len() != fields_count {
            return Err(invalid("truncated Git status record"));
        }
        let path = git_string(fields[fields_count - 1])?;
        let untracked = record[0] == b'?';
        let old_path = if record[0] == b'2' {
            Some(git_string(
                records
                    .next()
                    .ok_or_else(|| invalid("missing Git rename source"))?,
            )?)
        } else {
            None
        };
        let xy = match record[0] {
            b'?' => b".A".as_slice(),
            b'u' => b"UU".as_slice(),
            _ => fields[1],
        };
        if xy.len() != 2 {
            return Err(invalid("invalid Git XY status"));
        }
        for (i, code) in xy.iter().copied().enumerate() {
            let status = match code {
                b'.' => continue,
                b'A' => FileStatus::Added,
                b'D' => FileStatus::Deleted,
                b'M' => FileStatus::Modified,
                b'R' => FileStatus::Renamed,
                b'C' => FileStatus::Copied,
                b'T' => FileStatus::TypeChanged,
                b'U' => FileStatus::Unmerged,
                _ => return Err(invalid("unknown Git file status")),
            };
            let rename = matches!(status, FileStatus::Renamed | FileStatus::Copied);
            let regular = untracked
                || (record[0] != b'u'
                    && fields[3 + i..=4 + i]
                        .iter()
                        .all(|m| matches!(*m, b"000000" | b"100644" | b"100755")));
            let list = if i == 0 {
                &mut result.staged
            } else {
                &mut result.unstaged
            };
            list.push(Change {
                file: FileChange {
                    path: path.clone().into(),
                    old_path: old_path.as_ref().filter(|_| rename).map(Into::into),
                    status,
                },
                untracked,
                regular,
            });
        }
    }
    Ok(result)
}

fn index<'a>(
    tree: &Worktree,
    paths: impl IntoIterator<Item = &'a OsStr>,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, GitError> {
    let mut args: Vec<_> = ["ls-files", "--stage", "-z", "--"].map(OsStr::new).into();
    args.extend(paths);
    read(tree, &args, cancel)
}

/// Git's per-worktree status. A folder overview needs no full-index commit snapshot.
pub(crate) struct ChangeList {
    tree: Worktree,
    status: Status,
}

impl ChangeList {
    pub(crate) fn read(tree: &Worktree, cancel: &AtomicBool) -> Result<Self, GitError> {
        Ok(Self {
            tree: tree.clone(),
            status: status(tree, None, cancel)?,
        })
    }
    pub(crate) fn files(&self, side: Side) -> &[Change] {
        self.status.files(side)
    }
    pub(crate) fn branch(&self) -> &OsStr {
        &self.status.head.branch
    }
    pub(crate) fn head(&self) -> Option<&str> {
        self.status.head.oid.as_deref()
    }
    pub fn review(
        &self,
        side: Side,
        position: usize,
        cancel: &AtomicBool,
    ) -> Result<Review, GitError> {
        let file = self
            .files(side)
            .get(position)
            .ok_or_else(|| invalid("unknown change"))?;
        file.review(&self.tree, side, cancel)?
            .ok_or_else(|| invalid("change disappeared; refresh"))
    }

    pub(crate) fn apply_files(
        &self,
        side: Side,
        positions: &[usize],
        cancel: &AtomicBool,
        queue: &RefreshQueue,
    ) -> Result<(), (usize, WriteError)> {
        let files = positions
            .iter()
            .map(|&i| {
                self.files(side)
                    .get(i)
                    .ok_or_else(|| invalid("unknown change"))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| (0, error.into()))?;
        let mut applied = 0;
        while let Some(&first) = files.get(applied) {
            if cancel.load(Ordering::Acquire) {
                return Err((applied, GitError::Cancelled.into()));
            }
            // Leave space for Windows quoting and the rest of the Git command line.
            let mut remaining = 8192;
            let batch = files[applied..]
                .iter()
                .take_while(|file| {
                    let size = file.file.path.as_os_str().len() + 3;
                    let fits = file.untracked == first.untracked
                        && file.batchable()
                        && size <= remaining
                        && (!file.untracked || plain_untracked(&self.tree, file).unwrap_or(false));
                    if fits {
                        remaining -= size;
                    }
                    fits
                })
                .count();
            let result = if batch > 1 {
                self.apply_batch(side, &files[applied..applied + batch], cancel, queue)
            } else {
                (|| {
                    let basis = snapshot(&self.tree, side, first, cancel, PatchMode::Full)?
                        .ok_or(WriteError::Stale)?;
                    self.tree.selection(Some(Cow::Borrowed(&basis))).write(
                        WriteScope::Worktree,
                        queue,
                        |tree| {
                            Ok(snapshot(tree, side, first, cancel, PatchMode::Full)?
                                .map(Cow::Owned))
                        },
                        |tree| apply_patch(tree, side == Side::Staged, true, &basis.patch),
                    )
                })()
            };
            result.map_err(|error| (applied, error))?;
            applied += batch.max(1);
        }
        Ok(())
    }

    fn apply_batch(
        &self,
        side: Side,
        files: &[&Change],
        cancel: &AtomicBool,
        queue: &RefreshQueue,
    ) -> Result<(), WriteError> {
        let basis = batch_snapshot(&self.tree, side, files, cancel)?.ok_or(WriteError::Stale)?;
        self.tree.selection(Some(Cow::Borrowed(&basis))).write(
            WriteScope::Worktree,
            queue,
            |tree| Ok(batch_snapshot(tree, side, files, cancel)?.map(Cow::Owned)),
            |tree| apply_patch(tree, side == Side::Staged, true, &basis.patch),
        )
    }

    pub(crate) fn prepare_discard(
        &self,
        selected: &BTreeSet<PathBuf>,
        cancel: &AtomicBool,
    ) -> Result<Discard, WriteError> {
        let mut batches = Vec::new();
        let mut files = Vec::new();
        let mut bytes = 0;
        for file in self
            .files(Side::Unstaged)
            .iter()
            .filter(|file| file.discardable() && selected.contains(&file.file.path))
        {
            // Leave space for Windows quoting and the rest of the Git command line.
            let size = file.file.path.as_os_str().len() + 3;
            if bytes + size > 8192 && !files.is_empty() {
                batches.push(std::mem::take(&mut files));
                bytes = 0;
            }
            bytes += size;
            files.push(file);
        }
        if !files.is_empty() {
            batches.push(files);
        }
        let batches = batches
            .into_iter()
            .map(|files| {
                let basis = batch_snapshot(&self.tree, Side::Unstaged, &files, cancel)?
                    .ok_or(WriteError::Stale)?;
                Ok((files.into_iter().cloned().collect(), basis))
            })
            .collect::<Result<Vec<_>, WriteError>>()?;
        if batches.is_empty() {
            return Err(WriteError::Stale);
        }
        Ok(Discard {
            tree: self.tree.clone(),
            batches,
        })
    }
}

pub(crate) struct Discard {
    tree: Worktree,
    batches: Vec<(Vec<Change>, Basis)>,
}

impl Discard {
    pub(crate) fn apply(self, queue: &RefreshQueue) -> Result<(), WriteError> {
        let cancel = AtomicBool::new(false);
        self.tree
            .selection(())
            .write_locked(WriteScope::Worktree, queue, |tree| {
                for (files, expected) in &self.batches {
                    let files: Vec<_> = files.iter().collect();
                    if batch_snapshot(tree, Side::Unstaged, &files, &cancel)?.as_ref()
                        != Some(expected)
                    {
                        return Err(WriteError::Stale);
                    }
                }
                let patch: Vec<_> = self
                    .batches
                    .into_iter()
                    .flat_map(|(_, basis)| basis.patch)
                    .collect();
                Ok(apply_patch(tree, true, false, &patch)?)
            })
    }
}

pub struct Changes {
    list: Arc<ChangeList>,
    index: Vec<u8>,
    operation: bool,
}

pub(crate) type ChangesWithList = (Arc<ChangeList>, Result<Changes, GitError>);

impl Changes {
    pub fn read(tree: &Worktree, cancel: &AtomicBool) -> Result<Self, GitError> {
        Self::read_with_list(tree, cancel)?.1
    }

    pub(crate) fn read_with_list(
        tree: &Worktree,
        cancel: &AtomicBool,
    ) -> Result<ChangesWithList, GitError> {
        let before = index(tree, None, cancel);
        let list = Arc::new(ChangeList::read(tree, cancel)?);
        let summary = before.and_then(|before| {
            if before != index(tree, None, cancel)? {
                return Err(invalid("index changed during status; refresh"));
            }
            Ok(Self {
                list: list.clone(),
                index: before,
                operation: operation_in_progress(tree)?,
            })
        });
        Ok((list, summary))
    }
    pub fn files(&self, side: Side) -> &[Change] {
        self.list.files(side)
    }
    pub fn head(&self) -> Option<&str> {
        self.list.head()
    }
    pub fn review(
        &self,
        side: Side,
        position: usize,
        cancel: &AtomicBool,
    ) -> Result<Review, GitError> {
        self.list.review(side, position, cancel)
    }
    pub fn commit_blocked(&self) -> bool {
        self.operation
            || self
                .files(Side::Staged)
                .iter()
                .any(|f| f.file.status == FileStatus::Unmerged)
    }

    pub fn same_commit_target(&self, other: &Self) -> bool {
        self.list.tree == other.list.tree
            && self.list.status.head == other.list.status.head
            && self.index == other.index
            && self.operation == other.operation
    }

    pub fn commit(
        &self,
        message: &str,
        amend: bool,
        queue: &RefreshQueue,
    ) -> Result<(), WriteError> {
        if message.trim().is_empty() || message.contains('\0') || (amend && self.head().is_none()) {
            return Err(invalid("a message and valid commit target are required").into());
        }
        if self.commit_blocked() {
            return Err(
                invalid("an unfinished Git operation or conflict requires attention").into(),
            );
        }
        let cancel = AtomicBool::new(false);
        self.list
            .tree
            .selection((
                self.list.status.head.clone(),
                self.index.clone(),
                self.operation,
            ))
            .write(
                WriteScope::Shared,
                queue,
                |tree| {
                    Ok((
                        status(tree, None, &cancel)?.head,
                        index(tree, None, &cancel)?,
                        operation_in_progress(tree)?,
                    ))
                },
                |tree| {
                    let mut args: Vec<_> = ["--no-literal-pathspecs", "commit", "-F", "-"]
                        .map(OsStr::new)
                        .into();
                    if amend {
                        args.push("--amend".as_ref());
                    }
                    // Include an empty set: Git holds index.lock through hooks and the ref update.
                    args.extend(["--include", "--", ":(top,exclude,glob)**"].map(OsStr::new));
                    write_input(tree, &args, message.as_bytes())
                },
            )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Basis {
    head: Head,
    index: Vec<u8>,
    patch: Vec<u8>,
    binary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PatchMode {
    Preview,
    Full,
}

fn binary_header(patch: &[u8]) -> Option<&[u8]> {
    let mut lines = patch.strip_suffix(b"\n")?.rsplitn(2, |&byte| byte == b'\n');
    let notice = lines.next()?;
    let header = lines.next()?;
    let mut lines = header.split(|&byte| byte == b'\n');
    (notice.starts_with(b"Binary files ")
        && notice.ends_with(b" differ")
        && lines.next()?.starts_with(b"diff --git ")
        && lines.next_back()?.starts_with(b"index ")
        && !lines.any(|line| line.starts_with(b"diff --git ")))
    .then_some(header)
}

impl Basis {
    fn index_entry(&self, path: &Path) -> Option<(&[u8], &[u8])> {
        let path = path.as_os_str().as_encoded_bytes();
        self.index.split(|&b| b == 0).find_map(|record| {
            let tab = record.iter().position(|&b| b == b'\t')?;
            if &record[tab + 1..] != path {
                return None;
            }
            let mut fields = record[..tab].split(|&b| b == b' ');
            Some((fields.next()?, fields.next()?))
        })
    }
}

fn blob_image(
    tree: &Worktree,
    object: &OsStr,
    svg: bool,
    cancel: &AtomicBool,
) -> Option<EncodedImage> {
    let mut bytes = Vec::new();
    super::stream_with_mode(
        &tree.root_path,
        &["cat-file".as_ref(), "blob".as_ref(), object],
        Stdio::null(),
        Mode::OfflineBackgroundRead(cancel),
        |reader| {
            reader.take(32).read_to_end(&mut bytes)?;
            let limit = if image_format(&bytes).is_some() {
                MAX_IMAGE_BYTES
            } else if svg {
                MAX_SVG_BYTES
            } else {
                return Err(invalid("unsupported image format"));
            };
            reader
                .take(limit + 1 - bytes.len() as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(io::Error::from(io::ErrorKind::FileTooLarge).into());
            }
            Ok(())
        },
    )
    .ok()?;
    EncodedImage::from_bytes(bytes, svg)
}

pub(super) fn diff_args<'a>() -> Vec<&'a OsStr> {
    patch_args(PatchMode::Full)
}

fn patch_args<'a>(mode: PatchMode) -> Vec<&'a OsStr> {
    let mut args: Vec<_> = [
        "-c",
        "diff.suppressBlankEmpty=false",
        "diff",
        "--default-prefix",
        "--no-relative",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
        "--submodule=short",
        "--find-renames",
        "--full-index",
        "--unified=3",
        "--numstat",
        "-z",
        "--patch",
        "--no-color-moved",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ]
    .map(OsStr::new)
    .into();
    if mode == PatchMode::Full {
        args.push(OsStr::new("--binary"));
    }
    args
}

fn batch_snapshot(
    tree: &Worktree,
    side: Side,
    files: &[&Change],
    cancel: &AtomicBool,
) -> Result<Option<Basis>, GitError> {
    let paths = || files.iter().map(|f| f.file.path.as_os_str());
    let current = status(tree, paths(), cancel)?;
    if !files.iter().all(|file| current.files(side).contains(file)) {
        return Ok(None);
    }
    let index = index(tree, paths(), cancel)?;
    if files[0].untracked {
        for file in files {
            if !plain_untracked(tree, file)? {
                return Ok(None);
            }
        }
        let patch = match untracked_batch_patch(tree, files, cancel)? {
            Some(patch) => patch,
            None => {
                let mut patch = Vec::new();
                for file in files {
                    let (part, _) = untracked_patch(tree, file, cancel, PatchMode::Full)?;
                    patch.extend_from_slice(&part);
                }
                patch
            }
        };
        return Ok(Some(Basis {
            head: current.head,
            index,
            patch,
            binary: false,
        }));
    }
    let mut args = diff_args();
    args.push(OsStr::new("--no-renames"));
    if side == Side::Staged {
        args.push("--cached".as_ref());
    }
    args.push("--".as_ref());
    args.extend(paths());
    let raw = read(tree, &args, cancel)?;
    let Some(boundary) = raw.windows(2).position(|pair| pair == b"\0\0") else {
        return Ok(None);
    };
    let mut expected: BTreeSet<_> = paths().map(OsStr::as_encoded_bytes).collect();
    for entry in raw[..boundary].split(|&byte| byte == 0) {
        let path = entry.splitn(3, |&byte| byte == b'\t').nth(2);
        if !path.is_some_and(|path| expected.remove(path)) {
            return Ok(None);
        }
    }
    if !expected.is_empty() {
        return Ok(None);
    }
    Ok(Some(Basis {
        head: current.head,
        index,
        patch: raw[boundary + 2..].to_vec(),
        binary: false,
    }))
}

fn snapshot(
    tree: &Worktree,
    side: Side,
    file: &Change,
    cancel: &AtomicBool,
    mode: PatchMode,
) -> Result<Option<Basis>, GitError> {
    let current = status(tree, file.paths(), cancel)?;
    if !current.files(side).contains(file) {
        return Ok(None);
    }
    let index = index(tree, file.paths(), cancel)?;
    let (patch, binary) = if file.file.status == FileStatus::Unmerged {
        (Vec::new(), false)
    } else if file.untracked {
        if plain_untracked(tree, file)? {
            untracked_patch(tree, file, cancel, mode)?
        } else {
            (Vec::new(), false)
        }
    } else {
        let mut args = patch_args(mode);
        if side == Side::Staged {
            args.push("--cached".as_ref());
        }
        args.push("--".as_ref());
        args.extend(file.paths());
        let raw = read(tree, &args, cancel)?;
        let boundary = patch_boundary(&raw)?;
        (raw[boundary + 2..].to_vec(), raw.starts_with(b"-\t-\t"))
    };
    Ok(Some(Basis {
        head: current.head,
        index,
        binary,
        patch,
    }))
}

fn plain_untracked(tree: &Worktree, file: &Change) -> io::Result<bool> {
    let ty = tree
        .root_path
        .join(&file.file.path)
        .symlink_metadata()?
        .file_type();
    Ok(ty.is_file() || ty.is_symlink())
}

fn untracked_batch_patch(
    tree: &Worktree,
    files: &[&Change],
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, GitError> {
    static DIRECTORY_PATHSPECS: AtomicBool = AtomicBool::new(true);
    if !DIRECTORY_PATHSPECS.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let empty = tempfile::tempdir()?;
    let mut args = diff_args();
    // Git writes "./path" for files in ".", so apply -p1 removes that single prefix.
    args.extend(["--no-prefix", "--no-index", "--"].map(OsStr::new));
    args.push(dunce::simplified(empty.path()).as_os_str());
    args.push(".".as_ref());
    let paths = || files.iter().map(|file| file.file.path.as_os_str());
    args.extend(paths());
    let output = execute(&tree.root_path, &args, Mode::BackgroundRead(cancel), |_| {})?;
    let raw = match output.status.code() {
        Some(1) => output.stdout,
        // Git versions without directory pathspecs report usage for more than two operands.
        Some(129) => {
            DIRECTORY_PATHSPECS.store(false, Ordering::Relaxed);
            return Ok(None);
        }
        _ => output.checked()?,
    };
    let boundary = patch_boundary(&raw)?;
    let mut fields = raw[..boundary].split(|&byte| byte == 0);
    let mut expected: BTreeSet<_> = paths().map(OsStr::as_encoded_bytes).collect();
    while let Some(counts) = fields.next() {
        let valid_counts = counts.ends_with(b"\t");
        let old = fields.next();
        let path = fields.next().and_then(|path| path.strip_prefix(b"./"));
        if !valid_counts
            || old != Some(b"/dev/null")
            || !path.is_some_and(|path| expected.remove(path))
        {
            return Err(invalid(
                "untracked patch paths differ from selection; refresh",
            ));
        }
    }
    if !expected.is_empty() {
        return Err(invalid(
            "untracked patch paths differ from selection; refresh",
        ));
    }
    Ok(Some(raw[boundary + 2..].to_vec()))
}

fn untracked_patch(
    tree: &Worktree,
    file: &Change,
    cancel: &AtomicBool,
    mode: PatchMode,
) -> Result<(Vec<u8>, bool), GitError> {
    let mut args = patch_args(mode);
    let mut path = file.file.path.as_os_str();
    if path == OsStr::new("-") {
        // A bare "-" reads stdin. Here "./" supplies the one prefix that apply strips.
        path = OsStr::new("./-");
        args.push("--no-prefix".as_ref());
    }
    args.extend(["--no-index", "--", "/dev/null"].map(OsStr::new));
    args.push(path);
    let output = execute(&tree.root_path, &args, Mode::BackgroundRead(cancel), |_| {})?;
    let raw = if output.status.code() == Some(1) {
        output.stdout
    } else {
        output.checked()?
    };
    let boundary = patch_boundary(&raw)?;
    let mut fields = raw[..boundary].split(|&b| b == 0);
    if !fields.next().is_some_and(|counts| counts.ends_with(b"\t"))
        || fields.next() != Some(b"/dev/null")
        || fields.next() != Some(path.as_encoded_bytes())
        || fields.next().is_some()
    {
        return Err(invalid(
            "untracked patch path differs from selection; refresh",
        ));
    }
    Ok((raw[boundary + 2..].to_vec(), raw.starts_with(b"-\t-\t")))
}

fn patch_boundary(raw: &[u8]) -> Result<usize, GitError> {
    raw.windows(2)
        .position(|p| p == b"\0\0")
        .ok_or_else(|| invalid("change disappeared; refresh"))
}

fn write_input(tree: &Worktree, args: &[&OsStr], input: &[u8]) -> Result<(), GitError> {
    super::pipe_input(
        super::git_command(&tree.root_path, Mode::Write)?,
        args,
        input,
        |output| {
            io::copy(output, &mut io::sink())?;
            Ok(())
        },
    )
}

fn apply_patch(tree: &Worktree, reverse: bool, cached: bool, patch: &[u8]) -> Result<(), GitError> {
    if patch.is_empty() {
        return Err(invalid("change is unavailable"));
    }
    let mut args: Vec<_> = [
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--whitespace=nowarn",
        "-p1",
    ]
    .map(OsStr::new)
    .into();
    if cached {
        args.push("--cached".as_ref());
    }
    if reverse {
        args.push("--reverse".as_ref());
    }
    write_input(tree, &args, patch)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    File,
    Hunk(usize),
    Lines(BTreeSet<(usize, usize)>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Review {
    tree: Worktree,
    side: Side,
    file: Change,
    basis: Basis,
    diff: FileDiff,
    patch_mode: PatchMode,
}

impl Review {
    pub fn file(&self) -> &FileChange {
        &self.file.file
    }
    pub fn side(&self) -> Side {
        self.side
    }
    pub fn diff(&self) -> &FileDiff {
        &self.diff
    }

    pub(crate) fn image_previews<T: Send>(
        &self,
        queue: &RefreshQueue,
        cancel: &AtomicBool,
        prepare: impl Fn(EncodedImage) -> Option<T> + Sync,
    ) -> [Option<T>; 2] {
        let file = self.file();
        let source = file.old_path.as_deref().unwrap_or(&file.path);
        let svg = svg_path(source) || svg_path(&file.path);
        if !self.file.regular
            || !svg
                && !matches!(&self.diff, FileDiff::Binary)
                && !matches!(&self.diff, FileDiff::Text(hunks) if hunks.is_empty())
        {
            return [None, None];
        }
        let index_image = |path| {
            let (_, oid) = self.basis.index_entry(path)?;
            blob_image(&self.tree, &git_string(oid).ok()?, svg, cancel)
        };
        // Finish each preview on its decoder thread so the two thumbnails can overlap.
        let finish = |image| {
            (!cancel.load(Ordering::Acquire))
                .then(|| prepare(image))
                .flatten()
        };
        let before = || {
            let image = if self.side == Side::Staged {
                self.basis.head.oid.as_ref().and_then(|oid| {
                    let mut object = OsString::from(oid);
                    object.push(":");
                    object.push(source);
                    blob_image(&self.tree, &object, svg, cancel)
                })
            } else {
                index_image(source)
            }?;
            finish(image)
        };
        let after = || {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if self.side == Side::Staged {
                index_image(&file.path).and_then(finish)
            } else {
                let scope = FileScope::new(
                    self.tree.root_path.clone(),
                    vec![self.tree.clone()],
                    queue.clone(),
                )
                .ok()?;
                let image = scope.change_image(&file.path, svg).ok()??;
                std::thread::scope(|scope| {
                    // Recheck the working version after reading it, alongside image decoding.
                    let current = scope.spawn(|| {
                        snapshot(&self.tree, self.side, &self.file, cancel, self.patch_mode)
                            .is_ok_and(|current| current.as_ref() == Some(&self.basis))
                    });
                    let preview = finish(image);
                    preview.filter(|_| {
                        current.join().expect("image validation worker panicked")
                            && !cancel.load(Ordering::Acquire)
                    })
                })
            }
        };
        match file.status {
            FileStatus::Added => [None, after()],
            FileStatus::Deleted => [before(), None],
            _ => std::thread::scope(|scope| {
                let before = scope.spawn(before);
                let after = after();
                [before.join().expect("image preview worker panicked"), after]
            }),
        }
    }

    pub fn can_apply(&self) -> bool {
        !self.basis.patch.is_empty()
    }
    pub(crate) fn can_discard(&self) -> bool {
        self.side == Side::Unstaged && self.file.discardable() && self.can_apply()
    }

    pub(crate) fn discard(&self, queue: &RefreshQueue) -> Result<(), WriteError> {
        if !self.can_discard() {
            return Err(WriteError::Stale);
        }
        self.tree
            .selection(())
            .write_locked(WriteScope::Worktree, queue, |tree| {
                let patch = self.checked_patch(tree)?;
                Ok(apply_patch(tree, true, false, &patch)?)
            })
    }
    pub fn partial(&self) -> bool {
        self.file.regular
            && matches!(&self.diff, FileDiff::Text(h) if !h.is_empty())
            && !self
                .basis
                .patch
                .split(|&b| b == b'\n')
                .take_while(|l| !l.starts_with(b"@@ "))
                .any(|l| matches!(l, b"new file mode 120000" | b"new file mode 160000"))
    }

    pub fn apply(&self, scope: Scope, queue: &RefreshQueue) -> Result<(), WriteError> {
        let cancel = AtomicBool::new(false);
        self.tree
            .selection(())
            .write_locked(WriteScope::Worktree, queue, |tree| {
                let patch = self.checked_patch(tree)?;
                if !self.can_apply() {
                    return Err(invalid("change is unavailable for staging").into());
                }
                if scope == Scope::File {
                    Ok(apply_patch(tree, self.side == Side::Staged, true, &patch)?)
                } else {
                    let patch = self.partial_patch(tree, scope, &cancel)?;
                    Ok(apply_patch(tree, false, true, &patch)?)
                }
            })
    }

    fn checked_patch(&self, tree: &Worktree) -> Result<Cow<'_, [u8]>, WriteError> {
        let cancel = AtomicBool::new(false);
        let current = snapshot(tree, self.side, &self.file, &cancel, PatchMode::Full)?
            .ok_or(WriteError::Stale)?;
        if self.patch_mode != PatchMode::Preview || !self.basis.binary {
            return (current == self.basis)
                .then_some(Cow::Borrowed(&self.basis.patch[..]))
                .ok_or(WriteError::Stale);
        }

        // The full-index header identifies the same two blobs, paths and modes as
        // the preview. Require one patch section before handing it to Git apply.
        let header = binary_header(&self.basis.patch).ok_or(WriteError::Stale)?;
        let payload = current
            .patch
            .strip_prefix(header)
            .and_then(|tail| tail.strip_prefix(b"\nGIT binary patch\n"))
            .ok_or(WriteError::Stale)?;
        if current.head != self.basis.head
            || current.index != self.basis.index
            || !current.binary
            || payload
                .split(|&byte| byte == b'\n')
                .any(|line| line.starts_with(b"diff --git "))
        {
            return Err(WriteError::Stale);
        }
        Ok(Cow::Owned(current.patch))
    }

    fn partial_patch(
        &self,
        tree: &Worktree,
        scope: Scope,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, GitError> {
        let error = || invalid("select a changed text line or hunk");
        let FileDiff::Text(hunks) = &self.diff else {
            return Err(error());
        };
        if !self.partial() {
            return Err(error());
        }
        let reverse = self.side == Side::Staged;
        // Unstaging text in a rename keeps the name staged. Staging text keeps the index name.
        let file = &self.file.file;
        let path = if reverse {
            &file.path
        } else {
            file.old_path.as_ref().unwrap_or(&file.path)
        };
        let index_entry = self.basis.index_entry(path);
        let (mode, old) = match index_entry {
            Some((mode, id)) => (
                mode,
                read(
                    tree,
                    &["cat-file".as_ref(), "blob".as_ref(), &git_string(id)?],
                    cancel,
                )?,
            ),
            None => (b"".as_slice(), Vec::new()),
        };
        let new = selected_content(&old, hunks, scope, reverse)?;
        let removing = new.is_empty()
            && matches!(
                (reverse, self.file.file.status),
                (true, FileStatus::Added) | (false, FileStatus::Deleted)
            );
        let mode = if mode.is_empty() {
            self.basis
                .patch
                .split(|&b| b == b'\n')
                .find_map(|l| {
                    l.strip_prefix(b"new file mode ")
                        .or_else(|| l.strip_prefix(b"deleted file mode "))
                })
                .ok_or_else(error)?
        } else {
            mode
        };
        let mut patch = Vec::new();
        let quoted = |prefix: &str| {
            use std::fmt::Write;
            let mut name = format!("\"{prefix}/");
            for &b in path.as_os_str().as_encoded_bytes() {
                write!(name, "\\{b:03o}").expect("write string");
            }
            name.push('"');
            name
        };
        let a = quoted("a");
        let b = quoted("b");
        writeln!(patch, "diff --git {a} {b}")?;
        let mode = std::str::from_utf8(mode).map_err(|_| error())?;
        if index_entry.is_none() {
            writeln!(patch, "new file mode {mode}")?;
        }
        if removing {
            writeln!(patch, "deleted file mode {mode}")?;
        }
        writeln!(
            patch,
            "--- {}\n+++ {}",
            if index_entry.is_none() {
                "/dev/null"
            } else {
                &a
            },
            if removing { "/dev/null" } else { &b }
        )?;
        let old_count = old.split_inclusive(|&b| b == b'\n').count();
        let new_count = new.split_inclusive(|&b| b == b'\n').count();
        writeln!(
            patch,
            "@@ -{},{old_count} +{},{new_count} @@",
            usize::from(old_count != 0),
            usize::from(new_count != 0)
        )?;
        for (sign, data) in [(b'-', &old), (b'+', &new)] {
            for line in data.split_inclusive(|&b| b == b'\n') {
                patch.push(sign);
                patch.extend(line);
                if !line.ends_with(b"\n") {
                    patch.extend(b"\n\\ No newline at end of file\n");
                }
            }
        }
        Ok(patch)
    }
}

fn selected_content(
    old: &[u8],
    hunks: &[Hunk],
    scope: Scope,
    reverse: bool,
) -> Result<Vec<u8>, GitError> {
    let invalid_selection = || invalid("select a changed text line or hunk");
    let chosen = match &scope {
        Scope::Hunk(i) if *i < hunks.len() => None,
        Scope::Lines(lines) if !lines.is_empty() => {
            for &(h, i) in lines {
                let line = hunks
                    .get(h)
                    .and_then(|h| h.lines.get(i))
                    .ok_or_else(invalid_selection)?;
                if line.old_number.is_some() == line.new_number.is_some() {
                    return Err(invalid_selection());
                }
            }
            Some(lines)
        }
        _ => return Err(invalid_selection()),
    };
    let mut source_lines = old.split_inclusive(|&b| b == b'\n');
    let mut consumed = 0;
    let mut result = Vec::with_capacity(old.len());
    let mut append = |bytes: &[u8], newline: bool| {
        // A retained EOF line only needs a separator when another selected line follows.
        if !result.is_empty() && !result.ends_with(b"\n") {
            result.push(b'\n');
        }
        result.extend(bytes);
        if newline {
            result.push(b'\n');
        }
    };
    for (h, hunk) in hunks.iter().enumerate() {
        if scope != Scope::Hunk(h)
            && !chosen.is_some_and(|lines| lines.range((h, 0)..=(h, usize::MAX)).next().is_some())
        {
            continue;
        }
        let source_number = |line: &super::diff::DiffLine| {
            if reverse {
                line.new_number
            } else {
                line.old_number
            }
        };
        // Three context lines are requested, so a hunk with no source lines starts in an empty blob.
        let start = hunk.lines.iter().find_map(source_number).unwrap_or(1) - 1;
        while consumed < start {
            append(
                source_lines
                    .next()
                    .ok_or_else(|| invalid("hunk outside index blob"))?,
                false,
            );
            consumed += 1;
        }
        for (i, line) in hunk.lines.iter().enumerate() {
            let source = source_number(line);
            let target = if reverse {
                line.old_number
            } else {
                line.new_number
            };
            if let Some(n) = source {
                consumed += 1;
                let original = source_lines
                    .next()
                    .ok_or_else(|| invalid("index preimage is shorter than hunk"))?;
                if n != consumed
                    || original.strip_suffix(b"\n").unwrap_or(original) != line.content
                    || original.ends_with(b"\n") == line.no_newline
                {
                    return Err(invalid("index preimage differs from hunk"));
                }
            }
            let keep = if chosen.is_none_or(|lines| lines.contains(&(h, i))) {
                target.is_some()
            } else {
                source.is_some()
            };
            if keep {
                append(&line.content, !line.no_newline);
            }
        }
    }
    for rest in source_lines {
        append(rest, false);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;
    use std::fs;

    #[test]
    fn image_preview_compares_head_index_and_worktree_versions() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let write = |name, value| {
            ::image::RgbaImage::from_pixel(4, 2, ::image::Rgba([value, 0, 0, 255]))
                .save_with_format(repo.join(name), ::image::ImageFormat::Png)
                .unwrap();
        };
        write("image [literal]", 10);
        write("deleted.png", 40);
        fixture.git(repo, ["add", "."]);
        fixture.git(repo, ["commit", "-m", "Base images"]);
        write("image [literal]", 20);
        fixture.git(repo, ["add", "--", "image [literal]"]);
        write("image [literal]", 30);
        fs::remove_file(repo.join("deleted.png")).unwrap();
        write("untracked.png", 50);

        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let review = |side, name: &str| {
            let pos = changes
                .files(side)
                .iter()
                .position(|change| change.file.path == Path::new(name))
                .unwrap();
            changes.review(side, pos, &cancel).unwrap()
        };
        let pixels = |review: &Review| {
            review.image_previews(&queue, &cancel, |image| {
                Some(image.decode().ok()?.get_pixel(0, 0).0[0])
            })
        };
        assert_eq!(
            pixels(&review(Side::Staged, "image [literal]")),
            [Some(10), Some(20)]
        );
        let unstaged = review(Side::Unstaged, "image [literal]");
        assert_eq!(pixels(&unstaged), [Some(20), Some(30)]);
        assert_eq!(
            pixels(&review(Side::Unstaged, "deleted.png")),
            [Some(40), None]
        );
        assert_eq!(
            pixels(&review(Side::Unstaged, "untracked.png")),
            [None, Some(50)]
        );
        write("image [literal]", 60);
        assert_eq!(pixels(&unstaged), [Some(20), None]);
    }

    #[test]
    fn lightweight_binary_review_rechecks_the_blob_before_whole_file_actions() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let path = repo.join("sample.png");
        let write = |red| {
            ::image::RgbaImage::from_pixel(4, 2, ::image::Rgba([red, 0, 0, 255]))
                .save(&path)
                .unwrap();
            fs::read(&path).unwrap()
        };
        let original = write(10);
        fixture.git(repo, ["add", "sample.png"]);
        fixture.git(repo, ["commit", "-m", "Track image"]);
        write(20);
        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let review = |side| {
            ChangeList::read(&tree, &cancel)
                .unwrap()
                .review(side, 0, &cancel)
                .unwrap()
        };
        let viewed = review(Side::Unstaged);
        assert_eq!(viewed.patch_mode, PatchMode::Preview);
        assert!(binary_header(&viewed.basis.patch).is_some());
        let modified = write(30);
        assert!(matches!(
            viewed.apply(Scope::File, &queue),
            Err(WriteError::Stale)
        ));
        assert!(matches!(viewed.discard(&queue), Err(WriteError::Stale)));
        assert_eq!(fixture.git(repo, ["show", ":sample.png"]), original);
        review(Side::Unstaged).apply(Scope::File, &queue).unwrap();
        assert_eq!(fixture.git(repo, ["show", ":sample.png"]), modified);
        review(Side::Staged).apply(Scope::File, &queue).unwrap();
        assert_eq!(fixture.git(repo, ["show", ":sample.png"]), original);
        assert_eq!(fs::read(&path).unwrap(), modified);
        review(Side::Unstaged).discard(&queue).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn large_svg_image_preview_keeps_the_text_diff_for_line_actions() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let padding = " ".repeat(2 * 1024 * 1024);
        let write = |width| {
            fs::write(
                repo.join("diagram.SVG"),
                format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="8"><!--{padding}--><rect width="8" height="8"/></svg>"#),
            ).unwrap();
        };
        write(12);
        fixture.git(repo, ["add", "."]);
        fixture.git(repo, ["commit", "-m", "Track SVG"]);
        write(16);
        fixture.git(repo, ["add", "."]);
        write(24);
        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        for (side, widths) in [(Side::Staged, [12, 16]), (Side::Unstaged, [16, 24])] {
            let review = changes.review(side, 0, &cancel).unwrap();
            assert!(review.partial());
            assert_eq!(
                review
                    .image_previews(&queue, &cancel, |image| Some(image.decode().ok()?.width()))
                    .map(Option::unwrap),
                widths,
            );
        }
    }

    #[test]
    fn discard_rechecks_review_and_batch_and_preserves_the_index() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        fs::write(repo.join(".gitattributes"), b"*.txt text eol=crlf\n").unwrap();
        for name in ["a [text].txt", "b binary", "c deleted", "outside"] {
            fs::write(repo.join(name), b"base\n").unwrap();
        }
        fixture.git(repo, ["add", "--", "."]);
        fixture.git(repo, ["commit", "-m", "discard base"]);
        fs::write(repo.join("a [text].txt"), b"staged\r\n").unwrap();
        fixture.git(repo, ["add", "--", "a [text].txt"]);
        fs::write(repo.join("a [text].txt"), b"draft\r\n").unwrap();
        fs::write(repo.join("b binary"), b"\0draft\xff").unwrap();
        fs::remove_file(repo.join("c deleted")).unwrap();
        fs::write(repo.join("outside"), b"keep outside\n").unwrap();
        fs::write(repo.join("untracked"), b"keep new file\n").unwrap();

        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let selected = ["a [text].txt", "b binary", "c deleted", "untracked"]
            .map(PathBuf::from)
            .into();
        let position = changes
            .files(Side::Unstaged)
            .iter()
            .position(|file| file.file().path == std::path::Path::new("a [text].txt"))
            .unwrap();
        let review = changes.review(Side::Unstaged, position, &cancel).unwrap();
        let plan = changes.prepare_discard(&selected, &cancel).unwrap();
        fs::write(repo.join("a [text].txt"), b"newer draft\r\n").unwrap();
        assert!(matches!(review.discard(&queue), Err(WriteError::Stale)));
        assert!(matches!(plan.apply(&queue), Err(WriteError::Stale)));
        assert!(!repo.join("c deleted").exists());
        assert_eq!(fs::read(repo.join("b binary")).unwrap(), b"\0draft\xff");

        changes
            .prepare_discard(&selected, &cancel)
            .unwrap()
            .apply(&queue)
            .unwrap();
        assert_eq!(fs::read(repo.join("a [text].txt")).unwrap(), b"staged\r\n");
        assert_eq!(fixture.git(repo, ["show", ":a [text].txt"]), b"staged\n");
        assert_eq!(fs::read(repo.join("b binary")).unwrap(), b"base\n");
        assert_eq!(fs::read(repo.join("c deleted")).unwrap(), b"base\n");
        assert_eq!(fs::read(repo.join("outside")).unwrap(), b"keep outside\n");
        assert_eq!(
            fs::read(repo.join("untracked")).unwrap(),
            b"keep new file\n"
        );

        fs::write(repo.join("a [text].txt"), b"another draft\r\n").unwrap();
        changes
            .review(Side::Unstaged, position, &cancel)
            .unwrap()
            .discard(&queue)
            .unwrap();
        assert_eq!(fs::read(repo.join("a [text].txt")).unwrap(), b"staged\r\n");
    }

    #[test]
    fn whole_file_batch_stages_and_unstages_only_the_selected_paths() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        for name in ["a text", "b[bin]", "c deleted", "outside"] {
            fs::write(repo.join(name), b"base\n").unwrap();
        }
        fixture.git(repo, ["add", "--", "."]);
        fixture.git(repo, ["commit", "-m", "batch base"]);
        fs::write(repo.join("a text"), b"selected text\n").unwrap();
        fs::write(repo.join("b[bin]"), b"\0selected binary\xff").unwrap();
        fs::remove_file(repo.join("c deleted")).unwrap();
        fs::write(repo.join("d untracked"), b"new\n").unwrap();
        fs::create_dir(repo.join("nested")).unwrap();
        fs::write(
            repo.join("nested/d untracked"),
            b"same name, different contents\n",
        )
        .unwrap();
        fs::write(repo.join("-"), b"literal dash\n").unwrap();
        fs::write(repo.join("empty"), b"").unwrap();
        fs::write(repo.join("outside"), b"independently staged\n").unwrap();
        fixture.git(repo, ["add", "--", "outside"]);

        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _wake) = RefreshQueue::channel();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let selected: Vec<_> = (0..7).collect();
        changes
            .apply_files(Side::Unstaged, &selected, &cancel, &queue)
            .unwrap();
        assert_eq!(fixture.git(repo, ["show", ":a text"]), b"selected text\n");
        assert_eq!(
            fixture.git(repo, ["show", ":b[bin]"]),
            b"\0selected binary\xff"
        );
        assert_eq!(fixture.git(repo, ["show", ":d untracked"]), b"new\n");
        assert_eq!(
            fixture.git(repo, ["show", ":nested/d untracked"]),
            b"same name, different contents\n"
        );
        assert_eq!(fixture.git(repo, ["show", ":-"]), b"literal dash\n");
        assert!(fixture.git(repo, ["show", ":empty"]).is_empty());
        assert!(
            fixture
                .git(repo, ["ls-files", "--", "c deleted"])
                .is_empty()
        );

        let changes = ChangeList::read(&tree, &cancel).unwrap();
        changes
            .apply_files(Side::Staged, &selected, &cancel, &queue)
            .unwrap();
        assert_eq!(
            fixture.git(repo, ["diff", "--cached", "--name-only"]),
            b"outside\n"
        );
        assert_eq!(
            fixture.git(repo, ["show", ":outside"]),
            b"independently staged\n"
        );
        assert_eq!(fixture.git(repo, ["show", ":a text"]), b"base\n");
        assert!(queue.drain().worktrees.contains(&tree));
    }

    #[test]
    fn untracked_batch_preserves_literal_paths_types_and_attributes() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        fs::create_dir(repo.join("nested")).unwrap();
        fs::write(repo.join("nested/.gitattributes"), b"*.txt text eol=lf\n").unwrap();
        fixture.git(repo, ["add", "--", "nested/.gitattributes"]);
        fixture.git(repo, ["commit", "-m", "local attributes"]);

        let draft_path = if cfg!(windows) {
            "nested/- draft [x].txt"
        } else {
            "nested/- draft [*].txt"
        };
        fs::write(repo.join(draft_path), b"line\r\n").unwrap();
        fs::write(repo.join("nested/binary"), b"\0draft\xff").unwrap();
        fs::write(repo.join("nested/outside.txt"), b"keep untracked\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("binary", repo.join("nested/link")).unwrap();

        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let selected: Vec<_> = changes
            .files(Side::Unstaged)
            .iter()
            .enumerate()
            .filter(|(_, file)| !file.file.path.ends_with("outside.txt"))
            .map(|(position, _)| position)
            .collect();
        changes
            .apply_files(
                Side::Unstaged,
                &selected,
                &cancel,
                &RefreshQueue::channel().0,
            )
            .unwrap();

        assert_eq!(
            fixture.git(repo, ["show", &format!(":{draft_path}")]),
            b"line\n"
        );
        assert_eq!(
            fixture.git(repo, ["show", ":nested/binary"]),
            b"\0draft\xff"
        );
        assert!(
            fixture
                .git(repo, ["ls-files", "--", "nested/outside.txt"])
                .is_empty()
        );
        #[cfg(unix)]
        {
            assert!(
                fixture
                    .git(repo, ["ls-files", "--stage", "nested/link"])
                    .starts_with(b"120000 ")
            );
            assert_eq!(fixture.git(repo, ["show", ":nested/link"]), b"binary");
        }
    }

    #[test]
    fn a_stale_or_locked_batch_leaves_the_entire_index_untouched() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        for name in ["first", "second"] {
            fs::write(repo.join(name), b"base\n").unwrap();
        }
        fixture.git(repo, ["add", "--", "."]);
        fixture.git(repo, ["commit", "-m", "batch base"]);
        for name in ["first", "second"] {
            fs::write(repo.join(name), b"edited\n").unwrap();
        }
        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _wake) = RefreshQueue::channel();
        let changes = ChangeList::read(&tree, &cancel).unwrap();
        let lock = tree.git_dir.join("index.lock");
        fs::write(&lock, b"somebody else's lock").unwrap();
        assert!(matches!(
            changes.apply_files(Side::Unstaged, &[0, 1], &cancel, &queue),
            Err((0, WriteError::Git(_)))
        ));
        assert_eq!(fs::read(&lock).unwrap(), b"somebody else's lock");
        fs::remove_file(lock).unwrap();

        fs::write(repo.join("second"), b"base\n").unwrap();
        assert!(matches!(
            changes.apply_files(Side::Unstaged, &[0, 1], &cancel, &queue),
            Err((0, WriteError::Stale))
        ));
        assert!(
            fixture
                .git(repo, ["diff", "--cached", "--name-only"])
                .is_empty()
        );
        assert_eq!(fs::read(repo.join("first")).unwrap(), b"edited\n");
    }
}
