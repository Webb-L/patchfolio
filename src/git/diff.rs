//! Ordered Git comparisons. References are resolved once; the index and working tree stay live.
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::repository::{Worktree, git_string};
use super::{GitError, Mode, execute};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Endpoint {
    Revision(OsString),
    Index,
    Worktree,
}

#[derive(Clone, Debug)]
pub struct Comparison {
    tree: Worktree,
    base: Endpoint,
    target: Endpoint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
    Copied,
    TypeChanged,
    Unmerged,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
    pub status: FileStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDiff {
    Text(Vec<Hunk>),
    Binary,
    Conflict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffLine {
    pub old_number: Option<usize>,
    pub new_number: Option<usize>,
    pub content: Vec<u8>,
    pub no_newline: bool,
}

fn invalid(reason: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidData, reason).into()
}

fn read(tree: &Worktree, args: &[&OsStr], cancel: &AtomicBool) -> Result<Vec<u8>, GitError> {
    execute(&tree.root_path, args, Mode::BackgroundRead(cancel), |_| {})?.checked()
}

fn object_id(bytes: &[u8]) -> Result<OsString, GitError> {
    let id = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if !matches!(id.len(), 40 | 64) || !id.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid("invalid Git object ID"));
    }
    Ok(OsString::from(
        std::str::from_utf8(id).expect("hex object ID"),
    ))
}

fn commit_id(tree: &Worktree, revision: &OsStr, cancel: &AtomicBool) -> Result<OsString, GitError> {
    let mut commit = revision.to_owned();
    commit.push("^{commit}");
    object_id(&read(
        tree,
        &[
            "rev-parse".as_ref(),
            "--verify".as_ref(),
            "--end-of-options".as_ref(),
            &commit,
        ],
        cancel,
    )?)
}

impl Comparison {
    pub fn between(
        tree: &Worktree,
        base: Endpoint,
        target: Endpoint,
        cancel: &AtomicBool,
    ) -> Result<Self, GitError> {
        let resolve = |side| match side {
            Endpoint::Revision(name) => commit_id(tree, &name, cancel).map(Endpoint::Revision),
            other => Ok(other),
        };
        Ok(Self {
            tree: tree.clone(),
            base: resolve(base)?,
            target: resolve(target)?,
        })
    }

    /// Single-commit review uses the first parent, or the repository format's empty tree.
    pub fn for_commit(
        tree: &Worktree,
        revision: &OsStr,
        cancel: &AtomicBool,
    ) -> Result<Self, GitError> {
        let id = commit_id(tree, revision, cancel)?;
        let parents = read(
            tree,
            &[
                "rev-list".as_ref(),
                "-1".as_ref(),
                "--parents".as_ref(),
                &id,
                "--".as_ref(),
            ],
            cancel,
        )?;
        let first_parent = parents
            .split(|b| b.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .nth(1);
        let base = match first_parent {
            Some(parent) => object_id(parent)?,
            None => object_id(&read(
                tree,
                &[
                    "hash-object".as_ref(),
                    "-t".as_ref(),
                    "tree".as_ref(),
                    "--stdin".as_ref(),
                ],
                cancel,
            )?)?,
        };
        Ok(Self {
            tree: tree.clone(),
            base: Endpoint::Revision(base),
            target: Endpoint::Revision(id),
        })
    }

    pub fn endpoints(&self) -> (&Endpoint, &Endpoint) {
        (&self.base, &self.target)
    }

    pub fn swap(&mut self) {
        std::mem::swap(&mut self.base, &mut self.target);
    }

    fn output(
        &self,
        format: &[&str],
        file: Option<&FileChange>,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, GitError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(GitError::Cancelled);
        }
        if self.base == self.target {
            return Ok(Vec::new());
        }
        let mut args: Vec<&OsStr> = [
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--submodule=short",
            "--ignore-submodules=none",
            "--find-renames",
            "-z",
        ]
        .into_iter()
        .map(OsStr::new)
        .collect();
        args.extend(format.iter().map(OsStr::new));
        match (&self.base, &self.target) {
            (Endpoint::Revision(a), Endpoint::Revision(b)) => {
                args.extend([a.as_os_str(), b.as_os_str()])
            }
            (Endpoint::Revision(a), Endpoint::Index) => {
                args.extend(["--cached".as_ref(), a.as_os_str()])
            }
            (Endpoint::Index, Endpoint::Revision(b)) => {
                args.extend(["-R".as_ref(), "--cached".as_ref(), b.as_os_str()])
            }
            (Endpoint::Revision(a), Endpoint::Worktree) => args.push(a),
            (Endpoint::Worktree, Endpoint::Revision(b)) => {
                args.extend(["-R".as_ref(), b.as_os_str()])
            }
            (Endpoint::Worktree, Endpoint::Index) => args.push("-R".as_ref()),
            _ => {}
        }
        args.push("--".as_ref());
        if let Some(file) = file {
            if let Some(old) = &file.old_path {
                args.push(old.as_os_str());
            }
            args.push(file.path.as_os_str());
        }
        read(&self.tree, &args, cancel)
    }

    /// Returns Git's tracked differences. Untracked changes belong to the working-tree status view.
    pub fn files(&self, cancel: &AtomicBool) -> Result<Vec<FileChange>, GitError> {
        let bytes = self.output(&["--name-status"], None, cancel)?;
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let mut fields = bytes
            .strip_suffix(b"\0")
            .ok_or_else(|| invalid("unterminated Git change list"))?
            .split(|&b| b == 0);
        let mut changes = Vec::new();
        let mut conflicts = HashSet::new();
        while let Some(code) = fields.next() {
            let status = match code.first() {
                Some(b'A') => FileStatus::Added,
                Some(b'D') => FileStatus::Deleted,
                Some(b'M') => FileStatus::Modified,
                Some(b'T') => FileStatus::TypeChanged,
                Some(b'U') => FileStatus::Unmerged,
                Some(b'R') => FileStatus::Renamed,
                Some(b'C') => FileStatus::Copied,
                _ => return Err(invalid("unknown Git change status")),
            };
            let mut next_path = || {
                let raw = fields
                    .next()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| invalid("missing Git change path"))?;
                Ok::<PathBuf, GitError>(git_string(raw)?.into())
            };
            let old_path = matches!(status, FileStatus::Renamed | FileStatus::Copied)
                .then(&mut next_path)
                .transpose()?;
            let path = next_path()?;
            if status == FileStatus::Unmerged {
                conflicts.insert(path.clone());
            }
            changes.push(FileChange {
                path,
                old_path,
                status,
            });
        }
        // An unmerged index may emit U and M for the same working-tree path.
        changes.retain(|f| f.status == FileStatus::Unmerged || !conflicts.contains(&f.path));
        Ok(changes)
    }

    pub fn file_diff(&self, file: &FileChange, cancel: &AtomicBool) -> Result<FileDiff, GitError> {
        if file.status == FileStatus::Unmerged {
            return Ok(FileDiff::Conflict);
        }
        let bytes = self.output(
            &[
                "--numstat",
                "--patch",
                "--unified=3",
                "--no-color-moved",
                "--output-indicator-new=+",
                "--output-indicator-old=-",
                "--output-indicator-context= ",
            ],
            Some(file),
            cancel,
        )?;
        let boundary = bytes
            .windows(2)
            .position(|w| w == b"\0\0")
            .ok_or_else(|| invalid("file comparison changed; refresh the file list"))?;
        // A pure binary rename has no patch body indicating its type; numstat still returns -/-.
        let mut fields = bytes[..boundary].split(|&b| b == 0);
        let mut stat = fields.next().unwrap_or_default().splitn(3, |&b| b == b'\t');
        let added = stat.next();
        let deleted = stat.next();
        let path = stat.next().ok_or_else(|| invalid("invalid Git numstat"))?;
        let matches_file = if path.is_empty() {
            let old = git_string(
                fields
                    .next()
                    .ok_or_else(|| invalid("missing rename source"))?,
            )?;
            let new = git_string(
                fields
                    .next()
                    .ok_or_else(|| invalid("missing rename destination"))?,
            )?;
            file.old_path.as_ref().is_some_and(|p| p.as_os_str() == old)
                && file.path.as_os_str() == new
        } else {
            file.old_path.is_none() && file.path.as_os_str() == git_string(path)?
        };
        if !matches_file || fields.next().is_some() {
            return Err(invalid("file comparison changed; refresh the file list"));
        }
        if added == Some(&b"-"[..]) && deleted == Some(&b"-"[..]) {
            return Ok(FileDiff::Binary);
        }
        parse_hunks(&bytes[boundary + 2..]).map(FileDiff::Text)
    }
}

pub(super) fn parse_hunks(patch: &[u8]) -> Result<Vec<Hunk>, GitError> {
    let mut hunks = Vec::new();
    let mut active = None;
    let mut old = 0;
    let mut new = 0;
    for line in patch.split_inclusive(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if line.starts_with(b"diff --git ") {
            // A file type change starts a second patch section for the same path.
            hunks.extend(active.take());
            continue;
        }
        if let Some(header) = line.strip_prefix(b"@@ ") {
            let mut fields = header.split(|&b| b == b' ');
            let mut start = |prefix| -> Result<usize, GitError> {
                let range = fields
                    .next()
                    .and_then(|f| f.strip_prefix(&[prefix][..]))
                    .and_then(|f| f.split(|&b| b == b',').next());
                range
                    .and_then(|s| std::str::from_utf8(s).ok()?.parse().ok())
                    .ok_or_else(|| invalid("invalid Git hunk coordinates"))
            };
            old = start(b'-')?;
            new = start(b'+')?;
            hunks.extend(active.replace(Hunk {
                header: String::from_utf8_lossy(line).into_owned(),
                lines: Vec::new(),
            }));
            continue;
        }
        let Some(hunk) = active.as_mut() else {
            continue;
        };
        if line == b"\\ No newline at end of file" {
            let previous = hunk
                .lines
                .last_mut()
                .ok_or_else(|| invalid("orphan Git newline marker"))?;
            previous.no_newline = true;
            continue;
        }
        let (prefix, content) = line
            .split_first()
            .ok_or_else(|| invalid("empty Git patch line"))?;
        if !matches!(prefix, b'+' | b'-' | b' ') {
            return Err(invalid("invalid Git patch line"));
        }
        let old_number = (*prefix != b'+').then_some(old);
        let new_number = (*prefix != b'-').then_some(new);
        old += usize::from(old_number.is_some());
        new += usize::from(new_number.is_some());
        hunk.lines.push(DiffLine {
            old_number,
            new_number,
            content: content.to_vec(),
            no_newline: false,
        });
    }
    hunks.extend(active);
    Ok(hunks)
}

impl Hunk {
    /// Context occupies both sides. Within a replacement, pair removed and added lines by position.
    pub fn side_by_side(&self) -> Vec<(Option<&DiffLine>, Option<&DiffLine>)> {
        self.paired_indices()
            .into_iter()
            .map(|(left, right)| (left.map(|i| &self.lines[i]), right.map(|i| &self.lines[i])))
            .collect()
    }

    pub(crate) fn paired_indices(&self) -> Vec<(Option<usize>, Option<usize>)> {
        let mut rows = Vec::new();
        let mut start = 0;
        while let Some(line) = self.lines.get(start) {
            if line.old_number.is_some() && line.new_number.is_some() {
                rows.push((Some(start), Some(start)));
                start += 1;
            } else {
                let lines = &self.lines[start..];
                let removed = lines.iter().take_while(|l| l.new_number.is_none()).count();
                let added = lines[removed..]
                    .iter()
                    .take_while(|l| l.old_number.is_none())
                    .count();
                rows.extend((0..removed.max(added)).map(|i| {
                    (
                        (i < removed).then_some(start + i),
                        (i < added).then_some(start + removed + i),
                    )
                }));
                start += removed + added;
            }
        }
        rows
    }
}
