use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

use tempfile::{NamedTempFile, TempDir, TempPath};

use super::super::{execute, pipe_input};
use super::{
    ConflictMode, ConflictStage, GitError, IndexStage, IndexStages, Mode, OperationKind, Pending,
    RefreshQueue, Worktree, WriteError, WriteScope, git_command, input, invoke, oid, pending,
    read_index_stages, recovery_metadata,
};

#[derive(Clone, Debug)]
pub struct Conflict {
    pub(super) tree: Arc<Worktree>,
    pub(super) path: PathBuf,
    pub(super) stages: IndexStages,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ConflictFile {
    Missing,
    File { bytes: Vec<u8>, executable: bool },
    Symlink(PathBuf),
    Directory,
}

pub enum MergeResult {
    /// A missing side resolves the path by deleting it.
    Take(ConflictStage),
    Edit {
        bytes: Vec<u8>,
        executable: bool,
    },
    Delete,
}

pub struct ConflictReview {
    conflict: Conflict,
    basis: Basis,
    blobs: [Option<Vec<u8>>; 3],
}

impl Conflict {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stages(&self) -> &IndexStages {
        &self.stages
    }

    pub fn review(&self, cancel: &AtomicBool) -> Result<Option<ConflictReview>, GitError> {
        let mode = Mode::BackgroundRead(cancel);
        let Some(basis) = self.basis(&self.tree, mode)? else {
            return Ok(None);
        };
        let mut blobs = [None, None, None];
        for (stage, blob) in self.stages.0.iter().zip(&mut blobs) {
            if let Some(stage) = stage
                && stage.mode != ConflictMode::Gitlink
            {
                *blob = Some(
                    execute(
                        &self.tree.root_path,
                        &["cat-file", "blob", &stage.object_id].map(OsStr::new),
                        mode,
                        |_| {},
                    )?
                    .checked()?,
                );
            }
        }
        Ok(Some(ConflictReview {
            conflict: self.clone(),
            basis,
            blobs,
        }))
    }

    fn basis(&self, tree: &Worktree, mode: Mode<'_>) -> Result<Option<Basis>, GitError> {
        let index = read_index_stages(tree, Some(&self.path), mode)?;
        if index.get(&self.path) != Some(&self.stages) {
            return Ok(None);
        }
        let status = execute(
            &tree.root_path,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--no-ahead-behind",
                "--no-renames",
                "--untracked-files=no",
                "--",
            ]
            .map(OsStr::new)
            .into_iter()
            .chain([self.path.as_os_str()])
            .collect::<Vec<_>>(),
            mode,
            |_| {},
        )?
        .checked()?;
        let head = status
            .split_inclusive(|&b| b == 0)
            .filter(|record| {
                record.starts_with(b"# branch.oid ") || record.starts_with(b"# branch.head ")
            })
            .flatten()
            .copied()
            .collect();
        let pending = pending(tree)?;
        Ok(Some(Basis {
            head,
            pending,
            recovery: recovery_metadata(tree, pending)?,
            file: read_file(&destination(tree, &self.path)?)?,
        }))
    }
}

#[derive(PartialEq)]
struct Basis {
    head: Vec<u8>,
    pending: Option<Pending>,
    recovery: BTreeMap<&'static str, Vec<u8>>,
    file: ConflictFile,
}

impl ConflictReview {
    pub fn conflict(&self) -> &Conflict {
        &self.conflict
    }

    pub fn operation(&self) -> OperationKind {
        self.basis
            .pending
            .map_or(OperationKind::Unknown, Pending::kind)
    }

    pub(crate) fn context_commit(&self, stage: ConflictStage) -> Option<&str> {
        let raw = match stage {
            ConflictStage::Base => return None,
            ConflictStage::Current => self
                .basis
                .head
                .split(|&byte| byte == 0)
                .find_map(|record| record.strip_prefix(b"# branch.oid "))?,
            ConflictStage::Incoming => {
                let key = match self.basis.pending? {
                    Pending::Merge => "MERGE_HEAD",
                    Pending::RebaseMerge => "stopped-sha",
                    Pending::RebaseApply | Pending::Mailbox => "original-commit",
                    Pending::CherryPick => "CHERRY_PICK_HEAD",
                    Pending::Revert => "REVERT_HEAD",
                    Pending::Unknown => return None,
                };
                self.basis.recovery.get(key)?.trim_ascii()
            }
        };
        if matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit) {
            std::str::from_utf8(raw).ok()
        } else {
            None
        }
    }

    /// Gitlinks have an object ID in the index, with no blob in this repository.
    pub fn blob(&self, stage: ConflictStage) -> Option<&[u8]> {
        self.blobs[stage as usize].as_deref()
    }

    pub fn worktree(&self) -> &ConflictFile {
        &self.basis.file
    }

    pub fn resolve(&self, result: MergeResult, refresh: &RefreshQueue) -> Result<(), WriteError> {
        let conflict = &self.conflict;
        conflict
            .tree
            .selection(())
            .write_locked(WriteScope::Worktree, refresh, |tree| {
                let mut index = IndexUpdate::lock(tree)?;
                let check = || {
                    if conflict.basis(tree, Mode::Read)?.as_ref() != Some(&self.basis) {
                        return Err(WriteError::Stale);
                    }
                    Ok(())
                };
                check()?;
                let entry = self.result_entry(tree, &result)?;
                let draft = index.prepare(tree, conflict, entry.as_ref())?;
                let edit = WorktreeEdit::prepare(
                    tree,
                    conflict.path(),
                    &self.basis.file,
                    &result,
                    entry.as_ref(),
                    &draft,
                )?;
                check()?;
                match edit {
                    Some(edit) => edit.publish(&self.basis.file, &mut index),
                    None => Ok(index.commit()?),
                }
            })
    }

    fn result_entry(
        &self,
        tree: &Worktree,
        result: &MergeResult,
    ) -> Result<Option<IndexStage>, GitError> {
        Ok(match result {
            MergeResult::Take(stage) => self.conflict.stages.get(*stage).cloned(),
            MergeResult::Delete => None,
            MergeResult::Edit { bytes, executable } => {
                let mut path = OsString::from("--path=");
                path.push(self.conflict.path());
                let output = pipe_input(
                    git_command(&tree.root_path, Mode::Write)?,
                    &[
                        "hash-object".as_ref(),
                        "-w".as_ref(),
                        "--stdin".as_ref(),
                        &path,
                    ],
                    bytes,
                    |stdout| {
                        let mut object_id = Vec::new();
                        stdout.read_to_end(&mut object_id)?;
                        Ok(object_id)
                    },
                )?;
                Some(IndexStage {
                    object_id: oid(output
                        .strip_suffix(b"\n")
                        .ok_or_else(|| input("unterminated Git blob ID"))?)?,
                    mode: ConflictMode::File {
                        executable: *executable,
                    },
                })
            }
        })
    }
}

struct IndexUpdate {
    index: PathBuf,
    lock: Option<NamedTempFile>,
}

impl IndexUpdate {
    fn lock(tree: &Worktree) -> Result<Self, GitError> {
        let index = tree.git_path("index")?;
        let lock = tempfile::Builder::new()
            .prefix(index.file_name().expect("Git index file name"))
            .suffix(".lock")
            .rand_bytes(0)
            .tempfile_in(index.parent().expect("Git index parent"))?;
        Ok(Self {
            index,
            lock: Some(lock),
        })
    }

    fn prepare(
        &mut self,
        tree: &Worktree,
        conflict: &Conflict,
        entry: Option<&IndexStage>,
    ) -> Result<TempPath, GitError> {
        let mut draft = NamedTempFile::new_in(self.index.parent().expect("Git index parent"))?;
        let mut original = File::open(&self.index)?;
        io::copy(&mut original, &mut draft)?;
        // Git replaces the draft by renaming it. An open handle prevents this on Windows.
        let draft = draft.into_temp_path();
        let lock = self.lock.as_mut().expect("held index lock");
        lock.as_file()
            .set_permissions(original.metadata()?.permissions())?;

        // Git edits the copied index while its normal index.lock excludes external writers.
        let run = |args: &[&OsStr]| {
            let mut command = git_command(&tree.root_path, Mode::Write)?;
            command.env("GIT_INDEX_FILE", dunce::simplified(&draft));
            invoke(command, args, Mode::Write, |_| {})?.checked()
        };
        let path = conflict.path.as_os_str();
        if let Some(entry) = entry {
            // --cacheinfo without --replace refuses to discard an indexed parent or child.
            run(&[
                "update-index".as_ref(),
                "--add".as_ref(),
                "--cacheinfo".as_ref(),
                entry.mode.index_mode().as_ref(),
                entry.object_id.as_ref(),
                path,
            ])?;
        } else {
            run(&[
                "update-index".as_ref(),
                "--force-remove".as_ref(),
                "--".as_ref(),
                path,
            ])?;
        }
        let staged = run(&[
            "ls-files".as_ref(),
            "--stage".as_ref(),
            "-z".as_ref(),
            "--".as_ref(),
            path,
        ])?;
        let expected =
            entry.map(|entry| format!("{} {} 0", entry.mode.index_mode(), entry.object_id));
        let selected = staged.split(|&b| b == 0).filter_map(|record| {
            let mut fields = record.splitn(2, |&b| b == b'\t');
            let header = fields.next()?;
            (fields.next()? == path.as_encoded_bytes()).then_some(header)
        });
        if !selected.eq(expected.as_deref().map(str::as_bytes)) {
            return Err(input("Git did not update the selected conflict stages"));
        }
        io::copy(&mut File::open(&draft)?, lock)?;
        lock.as_file().sync_all()?;
        Ok(draft)
    }

    fn commit(&mut self) -> Result<(), GitError> {
        let lock = self.lock.take().expect("held index lock");
        match lock.persist(&self.index) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.lock = Some(error.file);
                Err(error.error.into())
            }
        }
    }
}

struct WorktreeEdit {
    scratch: TempDir,
    destination: PathBuf,
    replacement: Option<PathBuf>,
    after: ConflictFile,
}

impl WorktreeEdit {
    fn prepare(
        tree: &Worktree,
        path: &Path,
        before: &ConflictFile,
        result: &MergeResult,
        entry: Option<&IndexStage>,
        draft_index: &Path,
    ) -> Result<Option<Self>, GitError> {
        // A gitlink resolution stages the selected commit while retaining the submodule checkout.
        if entry.is_some_and(|entry| entry.mode == ConflictMode::Gitlink)
            || (entry.is_none()
                && matches!(before, ConflictFile::Missing | ConflictFile::Directory))
        {
            return Ok(None);
        }
        if *before == ConflictFile::Directory {
            return Err(input("a directory obstructs the conflict result"));
        }
        let target = destination(tree, path)?;
        let parent = target.parent().expect("validated conflict path parent");
        fs::create_dir_all(parent)?;
        destination(tree, path)?;
        let scratch = tempfile::Builder::new()
            .prefix(".patchfolio-conflict-")
            .tempdir_in(parent)?;
        let replacement = match result {
            MergeResult::Edit { bytes, executable } => {
                let file = scratch.path().join("result");
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(if *executable { 0o777 } else { 0o666 });
                }
                #[cfg(not(unix))]
                let _ = executable;
                let mut output = options.open(&file)?;
                output.write_all(bytes)?;
                output.sync_all()?;
                Some(file)
            }
            MergeResult::Take(_) if entry.is_some() => {
                let directory = scratch.path().join("result");
                let mut prefix = OsString::from("--prefix=");
                prefix.push(dunce::simplified(&directory));
                prefix.push("/");
                let mut command = git_command(&tree.root_path, Mode::Write)?;
                command.env("GIT_INDEX_FILE", dunce::simplified(draft_index));
                invoke(
                    command,
                    &[
                        "checkout-index".as_ref(),
                        &prefix,
                        "--".as_ref(),
                        path.as_os_str(),
                    ],
                    Mode::Write,
                    |_| {},
                )?
                .checked()?;
                Some(directory.join(path))
            }
            _ => None,
        };
        let after = match &replacement {
            Some(file) => {
                let after = read_file(file)?;
                if matches!(after, ConflictFile::Missing | ConflictFile::Directory) {
                    return Err(input("Git did not produce the selected conflict result"));
                }
                after
            }
            None => ConflictFile::Missing,
        };
        Ok(Some(Self {
            scratch,
            destination: target,
            replacement,
            after,
        }))
    }

    fn publish(self, before: &ConflictFile, index: &mut IndexUpdate) -> Result<(), WriteError> {
        let destination = &self.destination;
        let backup = self.scratch.path().join("original");
        let had_file = *before != ConflictFile::Missing;
        if had_file {
            fs::rename(destination, &backup).map_err(GitError::from)?;
        }
        let mut installed = false;
        let publish = (|| -> Result<(), WriteError> {
            if had_file && read_file(&backup)? != *before {
                return Err(WriteError::Stale);
            }
            if let Some(source) = self.replacement {
                TempPath::try_from_path(source)
                    .map_err(GitError::from)?
                    .persist_noclobber(destination)
                    .map_err(|error| GitError::from(error.error))?;
                installed = true;
            }
            Ok(index.commit()?)
        })();
        if let Err(error) = publish {
            let rollback = (|| -> Result<(), GitError> {
                let expected = if installed {
                    &self.after
                } else {
                    &ConflictFile::Missing
                };
                if read_file(destination)? != *expected {
                    return Err(input("worktree changed during conflict resolution"));
                }
                if had_file {
                    fs::rename(&backup, destination)?;
                } else if installed {
                    fs::remove_file(destination)?;
                }
                Ok(())
            })();
            if let Err(rollback_error) = rollback {
                let recovery = self.scratch.keep();
                return Err(GitError::from(io::Error::other(format!(
                    "{error}. {rollback_error}. Conflict files retained at {}",
                    recovery.display()
                )))
                .into());
            }
            return Err(error);
        }
        Ok(())
    }
}

fn destination(tree: &Worktree, path: &Path) -> Result<PathBuf, GitError> {
    let mut parent = tree.root_path.clone();
    for component in path
        .parent()
        .expect("validated conflict path parent")
        .components()
    {
        parent.push(component.as_os_str());
        match fs::symlink_metadata(&parent) {
            Ok(info) if info.is_dir() && !is_link(&info) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(input("the conflict path has an unsafe parent")),
        }
    }
    Ok(tree.root_path.join(path))
}

fn is_link(info: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        info.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    info.is_symlink()
}

fn read_file(path: &Path) -> Result<ConflictFile, GitError> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_symlink() => Ok(ConflictFile::Symlink(fs::read_link(path)?)),
        Ok(info) if info.is_dir() && !is_link(&info) => Ok(ConflictFile::Directory),
        Ok(info) if info.is_file() && !is_link(&info) => {
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                info.permissions().mode() & 0o100 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            Ok(ConflictFile::File {
                bytes: fs::read(path)?,
                executable,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ConflictFile::Missing),
        Err(error) => Err(error.into()),
        Ok(_) => Err(input("unsupported conflict worktree file type")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_index_publish_restores_the_original_worktree_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        let index = root.path().join("index");
        fs::write(&file, b"original").unwrap();
        fs::create_dir(&index).unwrap();
        let before = read_file(&file).unwrap();
        let scratch = tempfile::tempdir_in(root.path()).unwrap();
        let replacement = scratch.path().join("result");
        fs::write(&replacement, b"resolved").unwrap();
        let edit = WorktreeEdit {
            after: read_file(&replacement).unwrap(),
            scratch,
            destination: file.clone(),
            replacement: Some(replacement),
        };
        let mut locked = IndexUpdate {
            index: index.clone(),
            lock: Some(NamedTempFile::new_in(root.path()).unwrap()),
        };

        assert!(edit.publish(&before, &mut locked).is_err());
        assert_eq!(read_file(&file).unwrap(), before);
        assert!(index.is_dir());
        assert!(locked.lock.as_ref().unwrap().path().exists());
    }
}
