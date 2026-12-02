use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::files::ExportDestination;

use super::{
    GitError, Mode, execute, execute_to_file_with,
    history::resolve_commit,
    repository::{Worktree, WorktreeIdentity, git_config_path, git_string},
};

#[derive(Clone, Copy)]
pub enum ArchiveFormat {
    Zip,
    Tar,
}

impl ArchiveFormat {
    fn argument(self) -> &'static OsStr {
        OsStr::new(match self {
            Self::Zip => "--format=zip",
            Self::Tar => "--format=tar",
        })
    }
}

#[derive(Clone)]
pub struct ArchiveVersion {
    tree: Worktree,
    identity: WorktreeIdentity,
    commit: String,
}

impl ArchiveVersion {
    pub fn resolve(
        tree: &Worktree,
        revision: &OsStr,
        cancel: &AtomicBool,
    ) -> Result<Self, GitError> {
        let identity = tree.identity()?;
        let commit = resolve_commit(
            &tree.root_path,
            revision,
            Mode::OfflineBackgroundRead(cancel),
        )?;
        verify_source(tree, &identity)?;
        Ok(Self {
            tree: tree.clone(),
            identity,
            commit,
        })
    }

    pub fn commit_id(&self) -> &str {
        &self.commit
    }

    pub fn prepare(&self, format: ArchiveFormat, path: &Path) -> io::Result<ArchiveExport> {
        Ok(ArchiveExport {
            version: self.clone(),
            format,
            destination: ExportDestination::capture(path)?,
        })
    }
}

pub struct ArchiveExport {
    version: ArchiveVersion,
    format: ArchiveFormat,
    destination: ExportDestination,
}

impl ArchiveExport {
    pub fn destination(&self) -> &Path {
        self.destination.path()
    }

    pub fn export(&self, cancel: &AtomicBool) -> Result<(), GitError> {
        check_cancel(cancel)?;
        let tree = &self.version.tree;
        let identity = &self.version.identity;
        verify_source(tree, identity)?;
        let mode = Mode::OfflineBackgroundRead(cancel);
        let private = tempfile::tempdir()?;
        let objects = tree.git_path("objects")?;
        prepare_repository(private.path(), tree, &self.version.commit, mode)?;
        let mut args = archive_config(tree, mode)?;
        args.extend([
            OsString::from("--no-replace-objects"),
            OsString::from("archive"),
            self.format.argument().to_owned(),
            OsString::from(&self.version.commit),
        ]);
        let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
        self.destination.publish_new(|file| {
            execute_to_file_with(
                private.path(),
                &args,
                mode,
                file,
                |_| {},
                |command| {
                    // Formats and checkout filters are configurable even for a built-in archive name.
                    command
                        .env("GIT_OBJECT_DIRECTORY", dunce::simplified(&objects))
                        .env("GIT_CONFIG_NOSYSTEM", "1")
                        .env("GIT_CONFIG_GLOBAL", private.path().join("no-global-config"))
                        .env_remove("GIT_CONFIG")
                        .env_remove("GIT_CONFIG_COUNT")
                        .env_remove("GIT_CONFIG_PARAMETERS")
                        .env_remove("GIT_ATTR_SOURCE");
                },
            )?
            .checked()?;
            verify_source(tree, identity)?;
            check_cancel(cancel)
        })
    }
}

fn verify_source(tree: &Worktree, identity: &WorktreeIdentity) -> Result<(), GitError> {
    if Worktree::discover(&tree.root_path)? != *tree || tree.identity()? != *identity {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "archive repository changed").into(),
        );
    }
    Ok(())
}

fn prepare_repository(
    private: &Path,
    tree: &Worktree,
    commit: &str,
    mode: Mode<'_>,
) -> Result<(), GitError> {
    fs::create_dir_all(private.join("objects"))?;
    fs::create_dir(private.join("refs"))?;
    fs::create_dir(private.join("info"))?;
    let sha256 = "[core]\n\tbare = true\n\trepositoryFormatVersion = 1\n[extensions]\n\tobjectFormat = sha256\n";
    let sha1 = "[core]\n\tbare = true\n\trepositoryFormatVersion = 0\n";
    fs::write(
        private.join("config"),
        if commit.len() == 64 { sha256 } else { sha1 },
    )?;

    // Retain the repository context used by export-subst placeholders such as %D.
    let refs = [
        "for-each-ref",
        "--sort=refname",
        "--format=%(objectname) %(refname)",
    ]
    .map(OsStr::new);
    let refs = execute(&tree.root_path, &refs, mode, |_| {})?.checked()?;
    fs::write(private.join("packed-refs"), refs)?;
    let args = ["symbolic-ref", "--quiet", "HEAD"].map(OsStr::new);
    let head = execute(&tree.root_path, &args, mode, |_| {})?;
    let head = if head.status.code() == Some(1) {
        format!(
            "{}\n",
            resolve_commit(&tree.root_path, OsStr::new("HEAD"), mode)?
        )
        .into_bytes()
    } else {
        [&b"ref: "[..], &head.checked()?].concat()
    };
    fs::write(private.join("HEAD"), head)?;

    for name in ["info/attributes", "shallow"] {
        match fs::copy(tree.git_path(name)?, private.join(name)) {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn archive_config(tree: &Worktree, mode: Mode<'_>) -> Result<Vec<OsString>, GitError> {
    let keys = "^(core\\.(autocrlf|eol|abbrev)|i18n\\.logoutputencoding|tar\\.umask)$";
    let args = ["config", "--null", "--get-regexp", keys].map(OsStr::new);
    let output = execute(&tree.root_path, &args, mode, |_| {})?;
    let mut args = Vec::new();
    if output.status.code() != Some(1) {
        let output = output.checked()?;
        for line in output
            .split(|&byte| byte == 0)
            .filter(|line| !line.is_empty())
        {
            let mut record = line.to_vec();
            if let Some(separator) = record.iter_mut().find(|byte| **byte == b'\n') {
                *separator = b'=';
            }
            args.extend([OsString::from("-c"), git_string(&record)?]);
        }
    }
    if let Some(path) = git_config_path(&tree.root_path, "core.attributesFile", false)? {
        let mut setting = OsString::from("core.attributesFile=");
        setting.push(tree.root_path.join(path));
        args.extend([OsString::from("-c"), setting]);
    }
    Ok(args)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), GitError> {
    if cancel.load(Ordering::Acquire) {
        Err(GitError::Cancelled)
    } else {
        Ok(())
    }
}
