use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    FileIdentity,
    path::{safe_name, stale},
    platform::{Stage, rename, require_plain_dir, require_plain_file},
};
use crate::git::GitError;

/// A save destination bound to the directory selected before confirmation.
#[derive(Clone)]
pub(crate) struct ExportDestination {
    path: PathBuf,
    parent: Arc<Dir>,
    identity: FileIdentity,
}

impl ExportDestination {
    pub(crate) fn capture(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .filter(|name| {
                path.is_absolute()
                    && safe_name(name)
                    && path
                        .as_os_str()
                        .as_encoded_bytes()
                        .ends_with(name.as_encoded_bytes())
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected an absolute export destination",
                )
            })?;
        let directory = path.parent().expect("absolute file has a parent");
        let parent = Dir::open_ambient_dir(directory.canonicalize()?, ambient_authority())?;
        require_plain_dir(&parent)?;
        require_absent(&parent, name)?;
        let identity = FileIdentity::from(&parent.dir_metadata()?);
        Ok(Self {
            path: path.to_owned(),
            parent: Arc::new(parent),
            identity,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Write through a private file handle and publish it atomically without replacing a file.
    pub(crate) fn publish_new(
        &self,
        write: impl FnOnce(&mut File) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        self.recheck()?;
        let name = self.path.file_name().expect("validated export filename");
        require_absent(&self.parent, name)?;
        let stage = Stage::new(&self.parent)?;
        let output = OsStr::new("output");
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = stage.dir().open_with(output, &options)?;
        require_plain_file(&file)?;
        let identity = FileIdentity::from(&file.metadata()?);
        let mut file = file.into_std();
        write(&mut file)?;
        file.sync_all()?;
        drop(file);

        self.recheck()?;
        let actual = stage.dir().symlink_metadata(output)?;
        if !actual.is_file() || FileIdentity::from(&actual) != identity {
            return Err(stale().into());
        }
        publish_at(stage.dir(), output, &self.parent, name)?;
        Ok(())
    }

    fn recheck(&self) -> io::Result<()> {
        let directory = self.path.parent().expect("validated export parent");
        let current = Dir::open_ambient_dir(directory, ambient_authority())?;
        if FileIdentity::from(&current.dir_metadata()?) != self.identity {
            return Err(stale());
        }
        Ok(())
    }
}

fn publish_at(from: &Dir, name: &OsStr, to: &Dir, target: &OsStr) -> io::Result<()> {
    let result = rename(from, name, to, target, false);
    #[cfg(unix)]
    if result.as_ref().is_err_and(|error| {
        matches!(
            error.kind(),
            io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
        )
    }) {
        // Filesystems without an exclusive rename can still publish a file with a hard link.
        // Stage removes the temporary name after a successful link.
        return from.hard_link(name, to, target);
    }
    result
}

fn require_absent(parent: &Dir, name: &OsStr) -> io::Result<()> {
    match parent.symlink_metadata(name) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "export destination already exists",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::ExportDestination;
    use std::{fs, io::Write};

    #[test]
    fn publish_preserves_a_destination_created_while_writing() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("version.tar");
        let target = ExportDestination::capture(&destination).unwrap();
        assert!(
            target
                .publish_new(|staged| {
                    staged.write_all(b"new")?;
                    fs::write(&destination, b"existing")?;
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(fs::read(&destination).unwrap(), b"existing");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn publish_cleans_partial_output_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("version.tar");
        let target = ExportDestination::capture(&destination).unwrap();
        assert!(
            target
                .publish_new(|staged| {
                    staged.write_all(b"partial")?;
                    Err(crate::git::GitError::Cancelled)
                })
                .is_err()
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn publish_rejects_a_replaced_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        let moved = dir.path().join("moved");
        let destination = parent.join("version.tar");
        fs::create_dir(&parent).unwrap();
        let target = ExportDestination::capture(&destination).unwrap();
        assert!(
            target
                .publish_new(|staged| {
                    fs::rename(&parent, &moved)?;
                    fs::create_dir(&parent)?;
                    staged.write_all(b"new")?;
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(parent.read_dir().unwrap().count(), 0);
        assert_eq!(moved.read_dir().unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn publish_rejects_a_parent_replaced_after_selection_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        let moved = dir.path().join("moved");
        fs::create_dir(&parent).unwrap();
        let target = ExportDestination::capture(&parent.join("version.tar")).unwrap();
        fs::rename(&parent, &moved).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(
            target
                .publish_new(|_| panic!("replaced parent must reject before writing"))
                .is_err()
        );
        assert_eq!(parent.read_dir().unwrap().count(), 0);
        assert_eq!(moved.read_dir().unwrap().count(), 0);
    }
}
