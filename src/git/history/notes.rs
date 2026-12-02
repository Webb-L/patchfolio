use super::{ObjectFormat, input, invalid};
use crate::files::FileIdentity;
use crate::git::{
    GitError, GitOutput, Mode, execute, execute_notes,
    refs::update_ref_checked,
    repository::{RefreshQueue, Worktree, WorktreeIdentity, WriteError, WriteScope, git_string},
};
use cap_std::{ambient_authority, fs::Dir};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const PRIVATE_REF: &str = "refs/notes/patchfolio";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    InvalidReference,
    SymbolicReference,
    NonCommitReference,
    NonText,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RefState {
    symbolic: Option<OsString>,
    tip: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RepositoryIdentity {
    worktree: WorktreeIdentity,
    objects: PathBuf,
    objects_identity: FileIdentity,
}

impl RepositoryIdentity {
    fn read(tree: &Worktree) -> Result<Self, GitError> {
        let objects = tree.git_path("objects")?.canonicalize()?;
        let dir = Dir::open_ambient_dir(&objects, ambient_authority())?;
        Ok(Self {
            worktree: tree.identity()?,
            objects,
            objects_identity: FileIdentity::from(&dir.dir_metadata()?),
        })
    }
}

/// The edit base binds a full commit ID and its original note to the configured Notes reference.
#[derive(Clone, Debug)]
pub struct Notes {
    tree: Worktree,
    repository: RepositoryIdentity,
    commit: String,
    reference: OsString,
    reference_state: Option<RefState>,
    blob: Option<String>,
    text: Option<String>,
    read_only: Option<ReadOnly>,
}

pub enum NoteEdit<'a> {
    Save(&'a str),
    Delete,
}

impl Notes {
    pub fn read(tree: &Worktree, commit: &str, cancel: &AtomicBool) -> Result<Self, GitError> {
        Self::read_at(tree, commit, Mode::OfflineBackgroundRead(cancel), None)?
            .ok_or_else(|| invalid("the Notes reference changed while reading").into())
    }

    pub fn reference(&self) -> &OsStr {
        &self.reference
    }

    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    pub fn read_only(&self) -> Option<ReadOnly> {
        self.read_only
    }

    /// Changes to other commits' notes may advance the reference without invalidating this edit.
    pub fn same_version(&self, other: &Self) -> bool {
        self.tree == other.tree
            && self.repository == other.repository
            && self.commit == other.commit
            && self.reference == other.reference
            && self.blob == other.blob
            && self.read_only == other.read_only
    }

    pub fn apply(&self, edit: NoteEdit<'_>, refresh: &RefreshQueue) -> Result<(), WriteError> {
        if self.read_only.is_some() {
            return Err(GitError::from(input("Notes are read-only for this target")).into());
        }
        if matches!(edit, NoteEdit::Delete) && self.blob.is_none() {
            return Err(WriteError::Stale);
        }
        if matches!(edit, NoteEdit::Save(text) if text.contains('\0')) {
            return Err(GitError::from(input("a text note cannot contain NUL")).into());
        }
        self.tree
            .selection(())
            .write_locked(WriteScope::Shared, refresh, |tree| {
                let cwd = &tree.root_path;
                let mode = Mode::OfflineRead;
                let latest = Self::read_at(tree, &self.commit, mode, Some(&self.repository))?
                    .ok_or(WriteError::Stale)?;
                if !self.same_version(&latest) {
                    return Err(WriteError::Stale);
                }
                let state = latest.reference_state.expect("writable Notes reference");
                let format = ObjectFormat::read(cwd, mode)?;
                let candidate = build_candidate(
                    tree,
                    &self.repository.objects,
                    &self.commit,
                    format,
                    state.tip.as_deref(),
                    edit,
                )?;
                let verify_owner = || {
                    if Worktree::discover(cwd)? != *tree
                        || RepositoryIdentity::read(tree)? != self.repository
                        || effective_ref(cwd, mode)? != self.reference
                    {
                        return Err(WriteError::Stale);
                    }
                    Ok(())
                };
                verify_owner()?;
                publish(
                    cwd,
                    &self.reference,
                    &candidate,
                    &state,
                    format,
                    verify_owner,
                )
            })
    }

    fn read_at(
        tree: &Worktree,
        commit: &str,
        mode: Mode<'_>,
        expected_repository: Option<&RepositoryIdentity>,
    ) -> Result<Option<Self>, GitError> {
        let cwd = &tree.root_path;
        let format = ObjectFormat::read(cwd, mode)?;
        let repository = RepositoryIdentity::read(tree)?;
        if expected_repository.is_some_and(|expected| *expected != repository) {
            return Ok(None);
        }
        format.parse_oid(commit.as_bytes())?;
        if object_type(cwd, commit, mode)?.checked()? != b"commit\n" {
            return Err(input("the Notes target must be a commit").into());
        }
        let reference = effective_ref(cwd, mode)?;
        let mut result = Self {
            tree: tree.clone(),
            repository,
            commit: commit.to_owned(),
            reference,
            reference_state: None,
            blob: None,
            text: None,
            read_only: None,
        };
        let reference = &result.reference;
        if !reference.as_encoded_bytes().starts_with(b"refs/notes/")
            || !execute(cwd, &["check-ref-format".as_ref(), reference], mode, |_| {})?
                .status
                .success()
        {
            result.read_only = Some(ReadOnly::InvalidReference);
            return Ok(Some(result));
        }
        let state = reference_state(cwd, reference, format, mode)?;
        if state.symbolic.is_some() {
            result.read_only = Some(ReadOnly::SymbolicReference);
        }
        if let Some(tip) = &state.tip {
            let kind = object_type(cwd, tip, mode)?;
            let commit_tip = kind.status.success() && kind.stdout == b"commit\n";
            if !commit_tip {
                result.read_only.get_or_insert(ReadOnly::NonCommitReference);
            }
            if commit_tip
                || (kind.status.success() && kind.stdout == b"tree\n")
                || (kind.status.success() && kind.stdout == b"tag\n" && has_tree(cwd, tip, mode)?)
            {
                result.blob = note_blob(cwd, reference, commit, format, mode)?;
            }
        }
        if let Some(blob) = &result.blob {
            let bytes = execute(
                cwd,
                &["--no-replace-objects", "cat-file", "blob", blob].map(OsStr::new),
                mode,
                |_| {},
            )?
            .checked()?;
            result.text = String::from_utf8(bytes)
                .ok()
                .filter(|text| !text.contains('\0'));
            if result.text.is_none() {
                result.read_only.get_or_insert(ReadOnly::NonText);
            }
        }
        if reference_state(cwd, reference, format, mode)? != state
            || effective_ref(cwd, mode)? != result.reference
            || RepositoryIdentity::read(tree)? != result.repository
        {
            return Ok(None);
        }
        result.reference_state = Some(state);
        Ok(Some(result))
    }
}

fn effective_ref(cwd: &Path, mode: Mode<'_>) -> Result<OsString, GitError> {
    let bytes = execute(cwd, &["notes", "get-ref"].map(OsStr::new), mode, |_| {})?.checked()?;
    let name = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid("unterminated Notes reference"))?;
    Ok(git_string(name)?)
}

fn object_type(cwd: &Path, object: &str, mode: Mode<'_>) -> Result<GitOutput, GitError> {
    execute(
        cwd,
        &["--no-replace-objects", "cat-file", "-t", object].map(OsStr::new),
        mode,
        |_| {},
    )
}

fn has_tree(cwd: &Path, tip: &str, mode: Mode<'_>) -> Result<bool, GitError> {
    let tree = format!("{tip}^{{tree}}");
    let output = execute(
        cwd,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--quiet",
            &tree,
        ]
        .map(OsStr::new),
        mode,
        |_| {},
    )?;
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    output.checked()?;
    Ok(true)
}

fn reference_state(
    cwd: &Path,
    reference: &OsStr,
    format: ObjectFormat,
    mode: Mode<'_>,
) -> Result<RefState, GitError> {
    let output = execute(
        cwd,
        &[
            "symbolic-ref".as_ref(),
            "--quiet".as_ref(),
            "--no-recurse".as_ref(),
            reference,
        ],
        mode,
        |_| {},
    )?;
    let symbolic = if output.status.code() == Some(1) {
        None
    } else {
        let bytes = output.checked()?;
        Some(git_string(bytes.strip_suffix(b"\n").ok_or_else(|| {
            invalid("unterminated symbolic Notes reference")
        })?)?)
    };
    let output = execute(
        cwd,
        &["show-ref".as_ref(), "--exists".as_ref(), reference],
        mode,
        |_| {},
    )?;
    let tip = if output.status.code() == Some(2) {
        None
    } else {
        output.checked()?;
        let output = execute(
            cwd,
            &[
                "rev-parse".as_ref(),
                "--verify".as_ref(),
                "--quiet".as_ref(),
                "--end-of-options".as_ref(),
                reference,
            ],
            mode,
            |_| {},
        )?;
        if symbolic.is_some() && output.status.code() == Some(1) {
            None
        } else {
            Some(format.parse_oid_line(&output.checked()?)?)
        }
    };
    Ok(RefState { symbolic, tip })
}

fn note_blob(
    cwd: &Path,
    reference: &OsStr,
    commit: &str,
    format: ObjectFormat,
    mode: Mode<'_>,
) -> Result<Option<String>, GitError> {
    let mut option = OsString::from("--ref=");
    option.push(reference);
    let output = execute(
        cwd,
        &[
            "--no-replace-objects".as_ref(),
            "notes".as_ref(),
            &option,
            "list".as_ref(),
            commit.as_ref(),
        ],
        mode,
        |_| {},
    )?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Ok(Some(format.parse_oid_line(&output.checked()?)?))
}

fn build_candidate(
    tree: &Worktree,
    objects: &Path,
    commit: &str,
    format: ObjectFormat,
    old: Option<&str>,
    edit: NoteEdit<'_>,
) -> Result<String, GitError> {
    let private = tempfile::tempdir()?;
    let private_dir = dunce::simplified(private.path());
    let object_format = match format {
        ObjectFormat::Sha1 => "--object-format=sha1",
        ObjectFormat::Sha256 => "--object-format=sha256",
    };
    execute(
        private_dir,
        &["init", "--bare", "--template=", object_format].map(OsStr::new),
        Mode::OfflineWrite,
        |_| {},
    )?
    .checked()?;
    let objects = dunce::simplified(objects);
    let args = |tail: &[&OsStr], bytes: &[u8]| {
        let mut args =
            Vec::from(["--no-replace-objects", "-c", "core.hooksPath=hooks"].map(OsStr::new));
        args.extend_from_slice(tail);
        execute_notes(private_dir, &args, objects, bytes, |_| {})?.checked()
    };
    if let Some(old) = old {
        args(
            &["update-ref", "--no-deref", PRIVATE_REF, old].map(OsStr::new),
            b"",
        )?;
    }
    let identity = identity(&tree.root_path)?;
    let mut command = Vec::new();
    for value in &identity {
        command.extend([OsStr::new("-c"), value.as_os_str()]);
    }
    if matches!(edit, NoteEdit::Save("")) {
        // Git 2.43 opens an editor for zero-byte input. Truncate only its private edit file.
        command.extend(
            [
                "-c",
                "alias.patchfolio-empty-note=!GIT_EDITOR=': >' git notes",
                "patchfolio-empty-note",
            ]
            .map(OsStr::new),
        );
    } else {
        command.push(OsStr::new("notes"));
    }
    command.push(OsStr::new("--ref=refs/notes/patchfolio"));
    match edit {
        NoteEdit::Save(text) => {
            command.extend(
                [
                    "add",
                    "--force",
                    "--allow-empty",
                    "--no-stripspace",
                    "-F",
                    "-",
                    commit,
                ]
                .map(OsStr::new),
            );
            args(&command, text.as_bytes())?;
        }
        NoteEdit::Delete => {
            command.extend(["remove", commit].map(OsStr::new));
            args(&command, b"")?;
        }
    }
    let candidate = args(
        &["rev-parse", "--verify", "--end-of-options", PRIVATE_REF].map(OsStr::new),
        b"",
    )?;
    Ok(format.parse_oid_line(&candidate)?)
}

fn identity(cwd: &Path) -> Result<[OsString; 4], GitError> {
    fn fields(
        cwd: &Path,
        key: &str,
        name_key: &str,
        email_key: &str,
    ) -> Result<[OsString; 2], GitError> {
        let bytes = execute(
            cwd,
            &["var", key].map(OsStr::new),
            Mode::OfflineRead,
            |_| {},
        )?
        .checked()?;
        let end = bytes.iter().rposition(|byte| *byte == b'>');
        let (name, email) = end
            .and_then(|end| {
                let head = &bytes[..end];
                let start = head.windows(2).rposition(|part| part == b" <")?;
                Some((&head[..start], &head[start + 2..]))
            })
            .ok_or_else(|| invalid("invalid Git identity"))?;
        let config = |key, bytes| -> Result<_, GitError> {
            let mut value = OsString::from(key);
            value.push(git_string(bytes)?);
            Ok(value)
        };
        Ok([config(name_key, name)?, config(email_key, email)?])
    }
    let [author, author_email] = fields(cwd, "GIT_AUTHOR_IDENT", "author.name=", "author.email=")?;
    let [committer, committer_email] = fields(
        cwd,
        "GIT_COMMITTER_IDENT",
        "committer.name=",
        "committer.email=",
    )?;
    Ok([author, author_email, committer, committer_email])
}

fn publish(
    cwd: &Path,
    reference: &OsStr,
    candidate: &str,
    expected: &RefState,
    format: ObjectFormat,
    verify_owner: impl FnOnce() -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    let mut update = if expected.tip.is_some() {
        b"update ".to_vec()
    } else {
        b"create ".to_vec()
    };
    update.extend_from_slice(reference.as_encoded_bytes());
    update.push(b' ');
    update.extend_from_slice(candidate.as_bytes());
    if let Some(old) = &expected.tip {
        update.push(b' ');
        update.extend_from_slice(old.as_bytes());
    }
    let current = || reference_state(cwd, reference, format, Mode::OfflineRead);
    match update_ref_checked(cwd, &update, || {
        verify_owner()?;
        // The expected OID alone can match a newly created symbolic reference.
        if current()? != *expected {
            return Err(WriteError::Stale);
        }
        Ok(())
    }) {
        Ok(result) => result,
        Err(_) if current()? != *expected => Err(WriteError::Stale),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;

    #[test]
    fn publication_preserves_the_real_ref_after_an_external_writer_wins() {
        let fixture = GitFixture::new();
        let cwd = &fixture.repo;
        let tree = Worktree::discover(cwd).unwrap();
        let repository = RepositoryIdentity::read(&tree).unwrap();
        let format = ObjectFormat::read(cwd, Mode::OfflineRead).unwrap();
        let commit = format
            .parse_oid_line(&fixture.git(cwd, ["rev-parse", "HEAD"]))
            .unwrap();
        let reference = OsStr::new("refs/notes/commits");
        for with_old_tip in [false, true] {
            let old = reference_state(cwd, reference, format, Mode::OfflineRead).unwrap();
            assert_eq!(old.tip.is_some(), with_old_tip);
            let candidate = build_candidate(
                &tree,
                &repository.objects,
                &commit,
                format,
                old.tip.as_deref(),
                NoteEdit::Save("draft"),
            )
            .unwrap();
            let text = if with_old_tip {
                "New external"
            } else {
                "External"
            };
            fixture.git(cwd, ["notes", "add", "-f", "-m", text, &commit]);
            let actual = fixture.git(cwd, ["rev-parse", "refs/notes/commits"]);
            assert!(matches!(
                publish(cwd, reference, &candidate, &old, format, || Ok(())),
                Err(WriteError::Stale)
            ));
            assert_eq!(
                fixture.git(cwd, ["rev-parse", "refs/notes/commits"]),
                actual
            );
        }
    }

    #[test]
    fn publication_preserves_a_new_symbolic_reference_with_the_expected_tip() {
        let fixture = GitFixture::new();
        let cwd = &fixture.repo;
        let tree = Worktree::discover(cwd).unwrap();
        let repository = RepositoryIdentity::read(&tree).unwrap();
        let format = ObjectFormat::read(cwd, Mode::OfflineRead).unwrap();
        let commit = format
            .parse_oid_line(&fixture.git(cwd, ["rev-parse", "HEAD"]))
            .unwrap();
        let reference = OsStr::new("refs/notes/commits");
        let destination = "refs/notes/other";
        for with_old_tip in [false, true] {
            if with_old_tip {
                fixture.git(cwd, ["symbolic-ref", "--delete", "refs/notes/commits"]);
                fixture.git(cwd, ["notes", "add", "-m", "Original", &commit]);
            }
            let old = reference_state(cwd, reference, format, Mode::OfflineRead).unwrap();
            assert_eq!(old.tip.is_some(), with_old_tip);
            let candidate = build_candidate(
                &tree,
                &repository.objects,
                &commit,
                format,
                old.tip.as_deref(),
                NoteEdit::Save("Draft"),
            )
            .unwrap();
            if let Some(tip) = &old.tip {
                fixture.git(cwd, ["update-ref", destination, tip]);
            }
            fixture.git(cwd, ["symbolic-ref", "refs/notes/commits", destination]);

            let mut prepared = false;
            assert!(matches!(
                publish(cwd, reference, &candidate, &old, format, || {
                    prepared = true;
                    Ok(())
                }),
                Err(WriteError::Stale)
            ));
            if with_old_tip {
                assert!(prepared);
            }
            let result = reference_state(cwd, reference, format, Mode::OfflineRead).unwrap();
            assert_eq!(result.symbolic.as_deref(), Some(OsStr::new(destination)));
            assert_eq!(result.tip, old.tip);
        }
    }
}
