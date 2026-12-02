//! Offline exchange of exact local references through Git's native Bundle format.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fmt,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use cap_fs_ext::MetadataExt;
use sha2::{Digest, Sha256};

use super::{
    GitError, GitOutput, Mode, collect_stdout, execute, execute_to_file, execute_with_input,
    git_command,
    history::ObjectFormat,
    pipe,
    refs::update_ref_checked,
    repository::{RefreshQueue, Worktree, WorktreeIdentity, WriteError, WriteScope, git_string},
};
use crate::files::ExportDestination;

#[derive(Debug)]
pub enum BundleError {
    Git(GitError),
    InvalidHeader,
    UnsupportedFormat,
    MissingPrerequisites(Vec<String>),
    Preflight(GitError),
    Payload(GitError),
    InvalidSelection,
    RefExists,
    CheckedOut,
    OutputExists,
    StaleFile,
    StaleRefs,
    StaleRepository,
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(error) | Self::Preflight(error) | Self::Payload(error) => error.fmt(f),
            Self::InvalidHeader => f.write_str("invalid bundle header"),
            Self::UnsupportedFormat => f.write_str("unsupported bundle or object format"),
            Self::MissingPrerequisites(ids) => {
                write!(f, "missing bundle prerequisites: {}", ids.join(", "))
            }
            Self::InvalidSelection => f.write_str("invalid bundle reference selection"),
            Self::RefExists => f.write_str("bundle destination reference already exists"),
            Self::CheckedOut => f.write_str("bundle destination branch is checked out"),
            Self::OutputExists => f.write_str("bundle destination file already exists"),
            Self::StaleFile => f.write_str("bundle file changed since preflight"),
            Self::StaleRefs => f.write_str("bundle export references changed"),
            Self::StaleRepository => f.write_str("bundle repository changed"),
        }
    }
}

impl std::error::Error for BundleError {}

impl From<GitError> for BundleError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

impl From<io::Error> for BundleError {
    fn from(error: io::Error) -> Self {
        GitError::from(error).into()
    }
}

impl From<WriteError> for BundleError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Stale => Self::StaleRepository,
            WriteError::Git(error) => error.into(),
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct BundleRef {
    pub name: OsString,
    pub object_id: String,
}

pub fn export_refs(tree: &Worktree, cancel: &AtomicBool) -> Result<Vec<BundleRef>, BundleError> {
    Ok(local_refs(tree, Mode::OfflineBackgroundRead(cancel))?
        .into_iter()
        .collect())
}

fn local_refs(tree: &Worktree, mode: Mode<'_>) -> Result<BTreeSet<BundleRef>, BundleError> {
    let cwd = &tree.root_path;
    let format = ObjectFormat::read(cwd, mode)?;
    let listing = git(
        cwd,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads",
            "refs/tags",
        ],
        mode,
    )?;
    git_lines(&listing)
        .map(|line| parse_ref(line, format))
        .collect()
}

pub struct BundleExport {
    tree: Worktree,
    identity: WorktreeIdentity,
    refs: BTreeSet<BundleRef>,
    destination: ExportDestination,
}

impl BundleExport {
    pub fn capture(tree: Worktree, refs: Vec<BundleRef>, path: &Path) -> Result<Self, BundleError> {
        let refs: BTreeSet<_> = refs.into_iter().collect();
        if refs.is_empty()
            || refs
                .iter()
                .any(|reference| ref_namespace(&reference.name).is_none())
        {
            return Err(BundleError::InvalidSelection);
        }
        Ok(Self {
            identity: tree.identity()?,
            tree,
            refs,
            destination: ExportDestination::capture(path)
                .map_err(|error| output_error(error.into()))?,
        })
    }

    pub fn path(&self) -> &Path {
        self.destination.path()
    }

    pub fn write(&self, queue: &RefreshQueue, cancel: &AtomicBool) -> Result<(), BundleError> {
        let mode = Mode::OfflineBackgroundRead(cancel);
        self.tree
            .selection(())
            .write_locked(WriteScope::Shared, queue, |tree| {
                Ok((|| {
                    cancelled(cancel)?;
                    self.recheck(tree, mode)?;
                    let mut generated = Ok(());
                    let published = self.destination.publish_new(|file| {
                        generated = self.generate(tree, file, mode, cancel);
                        if generated.is_err() {
                            return Err(data("bundle output failed validation").into());
                        }
                        Ok(())
                    });
                    generated?;
                    published.map_err(output_error)
                })())
            })?
    }

    fn recheck(&self, tree: &Worktree, mode: Mode<'_>) -> Result<(), BundleError> {
        require_repository(tree, &self.identity)?;
        if !self.refs.is_subset(&local_refs(tree, mode)?) {
            return Err(BundleError::StaleRefs);
        }
        Ok(())
    }

    fn generate(
        &self,
        tree: &Worktree,
        file: &mut File,
        mode: Mode<'_>,
        cancel: &AtomicBool,
    ) -> Result<(), BundleError> {
        let cwd = &tree.root_path;
        let format = ObjectFormat::read(cwd, mode)?;
        let mut args = Vec::from(
            [
                "--no-replace-objects",
                "bundle",
                "create",
                "-",
                "--end-of-options",
            ]
            .map(OsStr::new),
        );
        args.extend(self.refs.iter().map(|reference| reference.name.as_os_str()));
        execute_to_file(cwd, &args, mode, file, |_| {})?.checked()?;
        let header = Header::read(file)?;
        if header.refs != self.refs {
            return Err(BundleError::StaleRefs);
        }
        if header.format != format || !header.prerequisites.is_empty() {
            return Err(BundleError::UnsupportedFormat);
        }

        // Re-read in an empty repository so shallow boundaries or grafts cannot hide missing history.
        let private = private_directory()?;
        let private_path = dunce::simplified(private.path());
        let format_arg = match format {
            ObjectFormat::Sha1 => "--object-format=sha1",
            ObjectFormat::Sha256 => "--object-format=sha256",
        };
        git(
            private_path,
            &["init", "--bare", "--template=", format_arg],
            mode,
        )?;
        header.validate_native(private_path, mode, |subcommand| {
            bundle_stdin(private_path, subcommand, file, mode)
        })?;
        bundle_stdin(private_path, "unbundle", file, mode).map_err(payload_error)?;
        let ids: BTreeSet<_> = self
            .refs
            .iter()
            .map(|reference| reference.object_id.as_str())
            .collect();
        require_reachable(private_path, ids, mode)?;
        self.recheck(tree, mode)?;
        cancelled(cancel)
    }
}

pub struct BundleImport {
    tree: Worktree,
    identity: WorktreeIdentity,
    path: PathBuf,
    source: Source,
    snapshot: tempfile::TempDir,
    header: Header,
}

impl BundleImport {
    pub fn preflight(
        tree: &Worktree,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Self, BundleError> {
        let mode = Mode::OfflineBackgroundRead(cancel);
        let identity = tree.identity()?;
        let snapshot = private_directory()?;
        let snapshot_path = snapshot.path().join("input.bundle");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&snapshot_path)?;
        let source = read_source(path, Some(&mut file), cancel)?;
        let header = Header::read(&mut file)?;
        drop(file);
        if ObjectFormat::read(&tree.root_path, mode)? != header.format {
            return Err(BundleError::UnsupportedFormat);
        }
        // Git's stdin variant misreports connectivity for incremental bundles.
        header.validate_native(&tree.root_path, mode, |subcommand| {
            bundle_file(&tree.root_path, subcommand, &snapshot_path, mode)
        })?;
        require_repository(tree, &identity)?;
        Ok(Self {
            tree: tree.clone(),
            identity,
            path: path.to_owned(),
            source,
            snapshot,
            header,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn references(&self) -> impl Iterator<Item = &BundleRef> {
        self.header.refs.iter()
    }

    pub fn import(
        &self,
        from: &OsStr,
        destination: &OsStr,
        queue: &RefreshQueue,
        cancel: &AtomicBool,
    ) -> Result<(), BundleError> {
        let reference = self
            .references()
            .find(|reference| reference.name == from)
            .ok_or(BundleError::InvalidSelection)?;
        let (namespace, name) = ref_namespace(destination).ok_or(BundleError::InvalidSelection)?;
        self.tree
            .selection(())
            .write_locked(WriteScope::Shared, queue, |tree| {
                Ok(self.import_locked(tree, reference, (namespace, &name, destination), cancel))
            })?
    }

    fn import_locked(
        &self,
        tree: &Worktree,
        from: &BundleRef,
        (namespace, name, destination): (&str, &OsStr, &OsStr),
        cancel: &AtomicBool,
    ) -> Result<(), BundleError> {
        let cwd = &tree.root_path;
        let read = Mode::OfflineBackgroundRead(cancel);
        require_repository(tree, &self.identity)?;
        super::refs::validate_named_ref(tree, namespace, name, read).map_err(|error| {
            if matches!(&error, GitError::Io(error) if error.kind() == io::ErrorKind::InvalidInput)
            {
                BundleError::InvalidSelection
            } else {
                error.into()
            }
        })?;
        require_absent(cwd, destination)?;
        require_not_current(tree, destination)?;
        if self.source != read_source(&self.path, None, cancel).map_err(stale_source)? {
            return Err(BundleError::StaleFile);
        }
        if ObjectFormat::read(cwd, read)? != self.header.format {
            return Err(BundleError::UnsupportedFormat);
        }
        self.header.validate_prerequisites(cwd, read)?;
        require_repository(tree, &self.identity)?;
        cancelled(cancel)?;
        // Unbundle writes objects. Let Git finish that write before honoring cancellation.
        bundle_file(
            cwd,
            "unbundle",
            &self.snapshot.path().join("input.bundle"),
            Mode::OfflineWrite,
        )
        .map_err(payload_error)?;
        let id = from.object_id.as_str();
        let kind = git(cwd, &["cat-file", "-t", id], read).map_err(payload_error)?;
        if namespace == "refs/heads/" && kind != b"commit\n" {
            return Err(BundleError::InvalidSelection);
        }
        require_reachable(cwd, [id], read)?;
        require_repository(tree, &self.identity)?;
        create_ref(cwd, destination, id, || {
            cancelled(cancel)?;
            require_repository(tree, &self.identity)?;
            require_not_current(tree, destination)?;
            if self.source.stamp != open_source(&self.path).map_err(stale_source)?.1 {
                return Err(BundleError::StaleFile);
            }
            Ok(())
        })
    }
}

#[derive(Debug)]
struct Header {
    format: ObjectFormat,
    prerequisites: BTreeSet<String>,
    refs: BTreeSet<BundleRef>,
}

impl Header {
    fn read(file: &mut File) -> Result<Self, BundleError> {
        file.rewind()?;
        let mut input = BufReader::new(file);
        let mut line = Vec::new();
        header_line(&mut input, &mut line)?;
        let v3 = match line.as_slice() {
            b"# v2 git bundle" => false,
            b"# v3 git bundle" => true,
            value if value.starts_with(b"# ") && value.ends_with(b" git bundle") => {
                return Err(BundleError::UnsupportedFormat);
            }
            _ => return Err(BundleError::InvalidHeader),
        };
        let mut result = Self {
            format: ObjectFormat::Sha1,
            prerequisites: BTreeSet::new(),
            refs: BTreeSet::new(),
        };
        let mut has_format = false;
        loop {
            header_line(&mut input, &mut line)?;
            if line.is_empty() {
                break;
            }
            if line.starts_with(b"@") {
                if !v3 || has_format || !result.prerequisites.is_empty() || !result.refs.is_empty()
                {
                    return Err(BundleError::UnsupportedFormat);
                }
                result.format = match line.as_slice() {
                    b"@object-format=sha1" => ObjectFormat::Sha1,
                    b"@object-format=sha256" => ObjectFormat::Sha256,
                    _ => return Err(BundleError::UnsupportedFormat),
                };
                has_format = true;
            } else if let Some(prerequisite) = line.strip_prefix(b"-") {
                let raw = prerequisite
                    .splitn(2, |byte| *byte == b' ')
                    .next()
                    .expect("first field");
                result.prerequisites.insert(
                    result
                        .format
                        .parse_oid(raw)
                        .map_err(|_| BundleError::InvalidHeader)?,
                );
            } else {
                result.refs.insert(parse_ref(&line, result.format)?);
            }
        }
        if result.refs.is_empty()
            || result
                .refs
                .iter()
                .map(|reference| &reference.name)
                .collect::<BTreeSet<_>>()
                .len()
                != result.refs.len()
        {
            return Err(BundleError::InvalidHeader);
        }
        Ok(result)
    }

    fn validate_native(
        &self,
        cwd: &Path,
        mode: Mode<'_>,
        mut bundle: impl FnMut(&str) -> Result<Vec<u8>, GitError>,
    ) -> Result<(), BundleError> {
        self.validate_prerequisites(cwd, mode)?;
        bundle("verify").map_err(preflight_error)?;
        let listed = bundle("list-heads").map_err(preflight_error)?;
        let mut expected = self.refs.clone();
        for line in git_lines(&listed) {
            if !expected.remove(&parse_ref(line, self.format)?) {
                return Err(BundleError::InvalidHeader);
            }
        }
        if !expected.is_empty() {
            return Err(BundleError::InvalidHeader);
        }
        Ok(())
    }

    fn validate_prerequisites(&self, cwd: &Path, mode: Mode<'_>) -> Result<(), BundleError> {
        if self.prerequisites.is_empty() {
            return Ok(());
        }
        let mut input = Vec::new();
        for id in &self.prerequisites {
            writeln!(input, "{id}")?;
        }
        let output = execute_with_input(
            cwd,
            &["--no-replace-objects", "cat-file", "--batch-check"].map(OsStr::new),
            mode,
            &input,
            |_| {},
        )?
        .checked()?;
        let missing: Vec<_> = git_lines(&output)
            .filter_map(|line| line.strip_suffix(b" missing"))
            .map(|id| self.format.parse_oid(id))
            .collect::<io::Result<_>>()?;
        if !missing.is_empty() {
            return Err(BundleError::MissingPrerequisites(missing));
        }
        Ok(())
    }
}

fn header_line(input: &mut impl BufRead, line: &mut Vec<u8>) -> Result<(), BundleError> {
    line.clear();
    input.take(65537).read_until(b'\n', line)?;
    if line.len() > 65536 || line.pop() != Some(b'\n') {
        return Err(BundleError::InvalidHeader);
    }
    Ok(())
}

fn parse_ref(line: &[u8], format: ObjectFormat) -> Result<BundleRef, BundleError> {
    let (id, name) = line
        .iter()
        .position(|byte| *byte == b' ')
        .map(|separator| (&line[..separator], &line[separator + 1..]))
        .ok_or(BundleError::InvalidHeader)?;
    if name.is_empty()
        || name
            .iter()
            .any(|byte| byte.is_ascii_control() || *byte == b' ')
    {
        return Err(BundleError::InvalidHeader);
    }
    Ok(BundleRef {
        name: git_string(name).map_err(|_| BundleError::InvalidHeader)?,
        object_id: format
            .parse_oid(id)
            .map_err(|_| BundleError::InvalidHeader)?,
    })
}

fn git_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
}

fn ref_namespace(reference: &OsStr) -> Option<(&'static str, OsString)> {
    ["refs/heads/", "refs/tags/"]
        .into_iter()
        .find_map(|prefix| {
            let name = reference
                .as_encoded_bytes()
                .strip_prefix(prefix.as_bytes())?;
            git_string(name).ok().map(|name| (prefix, name))
        })
}

fn bundle_stdin(
    cwd: &Path,
    subcommand: &str,
    file: &mut File,
    mode: Mode<'_>,
) -> Result<Vec<u8>, GitError> {
    file.rewind()?;
    pipe(
        git_command(cwd, mode)?,
        &["--no-replace-objects", "bundle", subcommand, "-"].map(OsStr::new),
        Stdio::from(file.try_clone()?),
        mode,
        |_| {},
        collect_stdout,
    )?
    .checked()
}

fn bundle_file(
    cwd: &Path,
    subcommand: &str,
    path: &Path,
    mode: Mode<'_>,
) -> Result<Vec<u8>, GitError> {
    execute(
        cwd,
        &[
            "--no-replace-objects".as_ref(),
            "bundle".as_ref(),
            subcommand.as_ref(),
            dunce::simplified(path).as_os_str(),
        ],
        mode,
        |_| {},
    )?
    .checked()
}

fn require_reachable<'a>(
    cwd: &Path,
    ids: impl IntoIterator<Item = &'a str>,
    mode: Mode<'_>,
) -> Result<(), BundleError> {
    let mut args = Vec::from(
        [
            "--no-replace-objects",
            "-c",
            "core.commitGraph=false",
            "rev-list",
            "--objects",
            "--no-object-names",
            "--missing=print",
        ]
        .map(OsStr::new),
    );
    args.extend(ids.into_iter().map(OsStr::new));
    args.push(OsStr::new("--"));
    let missing = pipe(
        git_command(cwd, mode)?,
        &args,
        Stdio::null(),
        mode,
        |_| {},
        |stdout| {
            let mut missing = false;
            let mut line = Vec::new();
            while stdout.read_until(b'\n', &mut line)? != 0 {
                missing |= line.starts_with(b"?");
                line.clear();
            }
            Ok(missing)
        },
    )
    .and_then(GitOutput::checked)
    .map_err(payload_error)?;
    if missing {
        return Err(payload_error(
            data("bundle history contains missing objects").into(),
        ));
    }
    Ok(())
}

fn git(cwd: &Path, args: &[&str], mode: Mode<'_>) -> Result<Vec<u8>, GitError> {
    let mut command = vec![OsStr::new("--no-replace-objects")];
    command.extend(args.iter().map(OsStr::new));
    execute(cwd, &command, mode, |_| {})?.checked()
}

fn require_absent(cwd: &Path, name: &OsStr) -> Result<(), BundleError> {
    let output = execute(
        cwd,
        &[
            "show-ref".as_ref(),
            "--exists".as_ref(),
            "--".as_ref(),
            name,
        ],
        Mode::OfflineRead,
        |_| {},
    )?;
    match output.status.code() {
        Some(0) => Err(BundleError::RefExists),
        Some(2) => Ok(()),
        _ => Err(output
            .checked()
            .expect_err("nonzero reference lookup status")
            .into()),
    }
}

fn require_not_current(tree: &Worktree, name: &OsStr) -> Result<(), BundleError> {
    if name.as_encoded_bytes().starts_with(b"refs/heads/")
        && tree
            .worktrees()?
            .iter()
            .any(|entry| entry.branch.as_deref() == Some(name))
    {
        return Err(BundleError::CheckedOut);
    }
    Ok(())
}

fn require_repository(tree: &Worktree, expected: &WorktreeIdentity) -> Result<(), BundleError> {
    let actual = match tree.identity() {
        Ok(identity) => identity,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(BundleError::StaleRepository);
        }
        Err(error) => return Err(error.into()),
    };
    if &actual != expected || Worktree::discover(&tree.root_path)? != *tree {
        return Err(BundleError::StaleRepository);
    }
    Ok(())
}

fn private_directory() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("patchfolio-bundle-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

fn create_ref(
    cwd: &Path,
    name: &OsStr,
    id: &str,
    recheck: impl FnOnce() -> Result<(), BundleError>,
) -> Result<(), BundleError> {
    let update = [b"create ", name.as_encoded_bytes(), b" ", id.as_bytes()].concat();
    let mut ready_to_commit = false;
    let result = update_ref_checked(cwd, &update, || -> Result<(), BundleError> {
        // Git 2.43 can prepare a no-deref create over a dangling symref. The ref lock
        // acquired by prepare makes this existence check and the following commit safe.
        require_absent(cwd, name)?;
        recheck()?;
        ready_to_commit = true;
        Ok(())
    });
    match result {
        Ok(verified) => verified?,
        Err(_)
            if !ready_to_commit
                && matches!(require_absent(cwd, name), Err(BundleError::RefExists)) =>
        {
            return Err(BundleError::RefExists);
        }
        Err(_) if ready_to_commit && matches!(read_back_ref(cwd, name, id), Ok(true)) => {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    }
    if !read_back_ref(cwd, name, id)? {
        return Err(BundleError::StaleRefs);
    }
    Ok(())
}

fn read_back_ref(cwd: &Path, name: &OsStr, id: &str) -> Result<bool, GitError> {
    let current = execute(
        cwd,
        &[
            "for-each-ref".as_ref(),
            "--format=%(refname)%00%(objectname)%00%(symref)".as_ref(),
            "--".as_ref(),
            name,
        ],
        Mode::OfflineRead,
        |_| {},
    )?
    .checked()?;
    let reviewed = [name.as_encoded_bytes(), b"\0", id.as_bytes(), b"\0"].concat();
    Ok(git_lines(&current).any(|line| line == reviewed))
}

#[derive(Eq, PartialEq)]
struct FileStamp {
    device: u64,
    inode: u64,
    modified: SystemTime,
    len: u64,
}

#[derive(Eq, PartialEq)]
struct Source {
    stamp: FileStamp,
    digest: [u8; 32],
}

fn open_source(path: &Path) -> Result<(File, FileStamp), BundleError> {
    if !path.is_absolute() || !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute bundle file",
        )
        .into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = cap_std::fs::File::from_std(options.open(path)?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(BundleError::StaleFile);
    }
    let stamp = FileStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        modified: metadata.modified()?.into_std(),
        len: metadata.len(),
    };
    Ok((file.into_std(), stamp))
}

fn read_source(
    path: &Path,
    mut snapshot: Option<&mut File>,
    cancel: &AtomicBool,
) -> Result<Source, BundleError> {
    let (mut source, stamp) = open_source(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        cancelled(cancel)?;
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        if let Some(file) = &mut snapshot {
            file.write_all(chunk)?;
        }
        digest.update(chunk);
    }
    if open_source(path).map_err(stale_source)?.1 != stamp {
        return Err(BundleError::StaleFile);
    }
    Ok(Source {
        stamp,
        digest: digest.finalize().into(),
    })
}

fn cancelled(cancel: &AtomicBool) -> Result<(), BundleError> {
    if cancel.load(Ordering::Acquire) {
        return Err(GitError::Cancelled.into());
    }
    Ok(())
}

fn data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn stale_source(error: BundleError) -> BundleError {
    match error {
        BundleError::Git(GitError::Io(error))
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
            ) =>
        {
            BundleError::StaleFile
        }
        error => error,
    }
}

fn output_error(error: GitError) -> BundleError {
    if matches!(&error, GitError::Io(error) if error.kind() == io::ErrorKind::AlreadyExists) {
        BundleError::OutputExists
    } else {
        error.into()
    }
}

fn preflight_error(error: GitError) -> BundleError {
    match error {
        GitError::Cancelled => error.into(),
        _ => BundleError::Preflight(error),
    }
}

fn payload_error(error: GitError) -> BundleError {
    match error {
        GitError::Cancelled => error.into(),
        _ => BundleError::Payload(error),
    }
}

#[cfg(test)]
mod tests {
    use super::{BundleError, create_ref};
    use crate::git::support::GitFixture;
    use std::ffi::OsStr;

    #[test]
    fn bundle_create_ref_does_not_overwrite_a_dangling_symref_at_prepare() {
        let fixture = GitFixture::new();
        let name = "refs/heads/dangling";
        let target = "refs/heads/missing";
        let id = fixture.git(&fixture.repo, ["rev-parse", "HEAD"]);
        fixture.git(&fixture.repo, ["symbolic-ref", name, target]);
        assert!(matches!(
            create_ref(
                &fixture.repo,
                OsStr::new(name),
                std::str::from_utf8(&id).unwrap().trim(),
                || Ok(())
            ),
            Err(BundleError::RefExists)
        ));
        assert_eq!(
            fixture.git(&fixture.repo, ["symbolic-ref", name]),
            format!("{target}\n").as_bytes()
        );
    }
}
