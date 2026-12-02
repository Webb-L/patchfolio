use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use cap_fs_ext::MetadataExt;
use cap_std::{ambient_authority, fs::Dir};
use sha2::{Digest, Sha256};

use super::history::oid;
use super::refs::{branch_key, current_branch, git_address};
use super::repository::{RefreshQueue, Worktree, WriteError, git_string};
use super::{GitError, Mode, Progress, execute, git_command, invoke};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SubmoduleAction {
    Init,
    Sync,
    Update,
}

// The raw addresses, including any credentials, never leave the Git layer.
#[derive(Clone, PartialEq, Eq)]
pub struct Submodule {
    pub path: PathBuf,
    pub initialized: bool,
    pub recorded: Option<String>,
    pub head: Option<String>,
    pub branch: Option<OsString>,
    pub conflicted: bool,
    parent: Worktree,
    parent_identity: (u64, u64),
    name: OsString,
    declaration: Option<OsString>,
    declared_url: Option<Address>,
    configured_url: Option<Address>,
    clone_url: Option<Address>,
    child_sync_url: Option<Address>,
    parent_source: Option<(OsString, OsString)>,
    child: Location,
    active: Option<OsString>,
    active_patterns: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Eq)]
struct Address {
    configured: OsString,
    expanded: OsString,
}

#[derive(Clone, PartialEq, Eq)]
enum Location {
    Unsafe,
    Empty,
    Cached(Child),
    CheckedOut(Child),
}

#[derive(Clone, PartialEq, Eq)]
struct Child {
    git_dir: PathBuf,
    git_identity: (u64, u64),
    worktree_identity: Option<(u64, u64)>,
    tree: Option<Worktree>,
    head: Option<String>,
    branch: Option<OsString>,
    remote: OsString,
    url: Option<Address>,
}

impl Child {
    fn cwd(&self) -> &Path {
        self.tree
            .as_ref()
            .map_or(&self.git_dir, |tree| &tree.root_path)
    }
}

impl Location {
    fn repository(&self) -> Option<&Child> {
        match self {
            Self::Cached(child) | Self::CheckedOut(child) => Some(child),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum SubmoduleError {
    Stale,
    Conflict,
    MissingGitlink,
    MissingAddress,
    NotInitialized,
    UnsafePath,
    Dirty,
    Unreferenced,
    Busy,
    Unexpected,
    Git(GitError),
}

impl From<GitError> for SubmoduleError {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

#[derive(Debug)]
pub enum SubmoduleOutcome {
    Completed,
    Stopped,
    Failed(SubmoduleError),
}

pub struct SubmoduleResult {
    pub path: PathBuf,
    pub outcome: SubmoduleOutcome,
    pub actual: Option<Submodule>,
}

/// Stop at the next item boundary and preserve results from operations already attempted.
pub fn apply(
    tree: &Worktree,
    action: SubmoduleAction,
    selected: &[Submodule],
    refresh: &RefreshQueue,
    stop: &AtomicBool,
    on_progress: impl Fn(Progress) + Send + Sync,
    mut on_result: impl FnMut(&SubmoduleResult),
) -> Vec<SubmoduleResult> {
    let mut results = Vec::with_capacity(selected.len());
    for target in selected {
        let result = if stop.load(Ordering::Acquire) {
            SubmoduleResult {
                path: target.path.clone(),
                outcome: SubmoduleOutcome::Stopped,
                actual: None,
            }
        } else {
            apply_one(tree, target, action, refresh, &on_progress)
        };
        on_result(&result);
        results.push(result);
    }
    results
}

fn apply_one(
    tree: &Worktree,
    target: &Submodule,
    action: SubmoduleAction,
    refresh: &RefreshQueue,
    on_progress: &(impl Fn(Progress) + Sync),
) -> SubmoduleResult {
    let related = target
        .child
        .repository()
        .and_then(|child| child.tree.as_ref());
    let selection = tree.selection(target);
    let mut actual = None;
    let result = if &target.parent != tree {
        Err(SubmoduleError::Stale)
    } else {
        match selection.try_write_group_locked(
            related.map_or(&[], std::slice::from_ref),
            refresh,
            |current| {
                let result = (|| {
                    let _index_lock = lock_index(current)?;
                    let result = run_action(current, target, action, on_progress);
                    actual = read(current, Some(target), Mode::OfflineRead)
                        .ok()
                        .and_then(|mut rows| rows.pop());
                    result
                })();
                Ok(result)
            },
        ) {
            Ok(Some(result)) => result,
            Ok(None) => Err(SubmoduleError::Busy),
            Err(WriteError::Stale) => Err(SubmoduleError::Stale),
            Err(WriteError::Git(error)) => Err(error.into()),
        }
    };
    let outcome = match result {
        Err(error) => SubmoduleOutcome::Failed(error),
        Ok(())
            if actual
                .as_ref()
                .is_some_and(|state| state.completed(target, action)) =>
        {
            SubmoduleOutcome::Completed
        }
        Ok(()) => SubmoduleOutcome::Failed(SubmoduleError::Unexpected),
    };
    SubmoduleResult {
        path: target.path.clone(),
        outcome,
        actual,
    }
}

fn lock_index(tree: &Worktree) -> Result<tempfile::NamedTempFile, SubmoduleError> {
    // Git's native index lock preserves the confirmed gitlink during the entire write.
    let index = tree.git_path("index")?;
    tempfile::Builder::new()
        .prefix(index.file_name().expect("Git index name"))
        .suffix(".lock")
        .rand_bytes(0)
        .tempfile_in(index.parent().expect("Git index parent"))
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                SubmoduleError::Busy
            } else {
                SubmoduleError::Git(error.into())
            }
        })
}

fn run_action(
    tree: &Worktree,
    target: &Submodule,
    action: SubmoduleAction,
    on_progress: &(impl Fn(Progress) + Sync),
) -> Result<(), SubmoduleError> {
    target.recheck(tree)?;
    if target.child == Location::Unsafe {
        return Err(SubmoduleError::UnsafePath);
    }
    if target.conflicted {
        return Err(SubmoduleError::Conflict);
    }
    let recorded = target
        .recorded
        .as_deref()
        .ok_or(SubmoduleError::MissingGitlink)?;
    if action != SubmoduleAction::Init && !target.initialized {
        return Err(SubmoduleError::NotInitialized);
    }
    if (action == SubmoduleAction::Sync || action == SubmoduleAction::Init && !target.initialized)
        && target
            .declared_url
            .as_ref()
            .is_none_or(|url| url.configured.is_empty())
    {
        return Err(SubmoduleError::MissingAddress);
    }
    let mut prefix = [
        "--no-literal-pathspecs",
        "--no-optional-locks",
        "-c",
        "submodule.recurse=false",
        "-c",
        "fetch.recurseSubmodules=false",
    ]
    .map(OsStr::new)
    .to_vec();
    let clone_url;
    let mut args = match action {
        SubmoduleAction::Init => vec!["submodule", "init"],
        SubmoduleAction::Sync => vec!["submodule", "sync"],
        SubmoduleAction::Update => {
            let mut args = vec!["submodule", "update", "--checkout", "--progress"];
            target.protect(tree, recorded)?;
            if let Some(child) = target.child.repository() {
                if !has_commit(child.cwd(), recorded)? {
                    fetch_recorded(child, recorded, on_progress)?;
                    target.recheck(tree)?;
                    target.protect(tree, recorded)?;
                }
                args.push("--no-fetch");
            } else if let Some(url) = &target.clone_url {
                git_address(&url.configured)?;
                git_address(&url.expanded)?;
                clone_url = {
                    let mut key = config_key("submodule.", &target.name, ".url=");
                    key.push(&url.configured);
                    key
                };
                prefix.extend(["-c".as_ref(), clone_url.as_os_str()]);
            }
            args
        }
    };
    args.push("--");
    prefix.extend(args.into_iter().map(OsStr::new));
    // Git for Windows passes submodule arguments through an MSYS shell. The
    // leading colon cannot match a Windows path during argv glob expansion.
    let mut pathspec = OsString::from(":(top,literal)");
    pathspec.push(target.path.as_os_str());
    prefix.push(&pathspec);
    execute(&tree.root_path, &prefix, Mode::Write, on_progress)?.checked()?;
    Ok(())
}

fn fetch_recorded(
    child: &Child,
    recorded: &str,
    on_progress: &(impl Fn(Progress) + Sync),
) -> Result<(), GitError> {
    let url = child
        .url
        .as_ref()
        .ok_or_else(|| invalid("submodule remote has no address"))?;
    git_address(&url.expanded)?;
    let mut command = git_command(child.cwd(), Mode::Write)?;
    // Match submodule transport policy when fetching separately from the checkout.
    command.env("GIT_PROTOCOL_FROM_USER", "0");
    let mut args = [
        "fetch",
        "--no-tags",
        "--no-prune",
        "--no-prune-tags",
        "--no-recurse-submodules",
        "--no-auto-maintenance",
        "--no-write-fetch-head",
        "--refmap=",
        "--progress",
        "--",
    ]
    .map(OsStr::new)
    .to_vec();
    args.extend([child.remote.as_os_str(), recorded.as_ref()]);
    invoke(command, &args, Mode::Write, on_progress)?.checked()?;
    if !has_commit(child.cwd(), recorded)? {
        return Err(invalid("could not fetch recorded submodule commit"));
    }
    Ok(())
}

impl Submodule {
    /// Read only direct declarations. Running a read never contacts a remote.
    pub fn read(tree: &Worktree, mode: Mode<'_>) -> Result<Vec<Self>, GitError> {
        read(tree, None, mode)
    }

    pub fn address(&self, action: SubmoduleAction) -> Option<String> {
        let parent = match action {
            SubmoduleAction::Init => self.configured_url.as_ref().or(self.declared_url.as_ref()),
            SubmoduleAction::Sync => self.declared_url.as_ref(),
            SubmoduleAction::Update => {
                if let Some(child) = self.child.repository() {
                    return child.url.as_ref().map(|url| show_address(&url.expanded));
                }
                self.clone_url.as_ref()
            }
        }?;
        let mut shown = show_address(&parent.expanded);
        if action == SubmoduleAction::Sync
            && let Some(child) = &self.child_sync_url
        {
            let child = show_address(&child.expanded);
            if shown != child {
                shown.push_str(" · ");
                shown.push_str(&child);
            }
        }
        Some(shown)
    }

    fn recheck(&self, tree: &Worktree) -> Result<(), SubmoduleError> {
        if read(tree, Some(self), Mode::OfflineRead)?.first() != Some(self) {
            return Err(SubmoduleError::Stale);
        }
        Ok(())
    }

    fn protect(&self, tree: &Worktree, recorded: &str) -> Result<(), SubmoduleError> {
        let root = tree.root_path.join(&self.path);
        if let Location::CheckedOut(child) = &self.child {
            let dirty = git(
                child.cwd(),
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignored",
                    "--ignore-submodules=none",
                ],
                Mode::OfflineRead,
            )?;
            if !dirty.is_empty()
                || super::operations::operation_in_progress(
                    child.tree.as_ref().expect("checked-out tree"),
                )?
            {
                return Err(SubmoduleError::Dirty);
            }
        } else {
            match fs::read_dir(&root) {
                Ok(mut entries) => {
                    if entries
                        .next()
                        .transpose()
                        .map_err(GitError::from)?
                        .is_some()
                    {
                        return Err(SubmoduleError::Dirty);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(GitError::from(error).into()),
            }
        }
        if let Some(child) = self.child.repository()
            && let Some(head) = &child.head
            && head != recorded
        {
            let option = format!("--contains={head}");
            let refs = git(
                child.cwd(),
                &[
                    "for-each-ref",
                    &option,
                    "--count=1",
                    "--format=%(refname)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ],
                Mode::OfflineRead,
            )?;
            if refs.is_empty()
                && !(has_commit(child.cwd(), recorded)?
                    && status(
                        child.cwd(),
                        &["merge-base", "--is-ancestor", head, recorded],
                        Mode::OfflineRead,
                        1,
                    )?
                    .is_some())
            {
                return Err(SubmoduleError::Unreferenced);
            }
        }
        Ok(())
    }

    fn completed(&self, before: &Self, action: SubmoduleAction) -> bool {
        match action {
            SubmoduleAction::Init => {
                self.initialized
                    && self.configured_url.as_ref()
                        == before
                            .configured_url
                            .as_ref()
                            .or(before.declared_url.as_ref())
            }
            SubmoduleAction::Sync => {
                self.configured_url == before.declared_url
                    && match (&self.child, &before.child_sync_url) {
                        (Location::CheckedOut(child), Some(expected)) => {
                            child.url.as_ref() == Some(expected)
                        }
                        (Location::CheckedOut(_), None) => false,
                        _ => true,
                    }
            }
            SubmoduleAction::Update => self.head.is_some() && self.head == before.recorded,
        }
    }
}

fn has_commit(cwd: &Path, id: &str) -> Result<bool, GitError> {
    let revision = format!("{id}^{{commit}}");
    Ok(status(
        cwd,
        &["rev-parse", "--verify", "--quiet", &revision],
        Mode::OfflineRead,
        1,
    )?
    .is_some())
}

type Config = Vec<(Vec<u8>, Vec<u8>)>;

fn read(
    tree: &Worktree,
    target: Option<&Submodule>,
    mode: Mode<'_>,
) -> Result<Vec<Submodule>, GitError> {
    let cwd = &tree.root_path;
    let gitmodules = Path::new(".gitmodules");
    let conflicts = git(cwd, &["ls-files", "--unmerged", "--", ".gitmodules"], mode)?;
    if !conflicts.is_empty() {
        return Err(invalid("submodule declarations are conflicted"));
    }
    let metadata = match fs::symlink_metadata(cwd.join(gitmodules)) {
        Ok(meta) if meta.is_file() => Some(("--file", ".gitmodules")),
        Ok(_) => return Err(invalid("unsafe submodule declaration file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut found = None;
            for blob in [":.gitmodules", "HEAD:.gitmodules"] {
                if status(cwd, &["rev-parse", "--verify", "--quiet", blob], mode, 1)?.is_some() {
                    found = Some(("--blob", blob));
                    break;
                }
            }
            found
        }
        Err(error) => return Err(error.into()),
    };
    let Some((source, value)) = metadata else {
        return Ok(Vec::new());
    };
    let raw = git(
        cwd,
        &["config", "--no-includes", "--null", source, value, "--list"],
        mode,
    )?;
    let mut declarations = BTreeMap::<OsString, (Option<PathBuf>, Option<OsString>)>::new();
    for (key, value) in config(&raw)? {
        let Some(key) = key.strip_prefix(b"submodule.") else {
            continue;
        };
        if value.starts_with(b"-") {
            continue;
        }
        // Git takes the last accepted value in its current .gitmodules declaration.
        if let Some(name) = key.strip_suffix(b".path") {
            let path = PathBuf::from(git_string(&value)?);
            declarations.entry(git_string(name)?).or_default().0 = Some(path);
        } else if let Some(name) = key.strip_suffix(b".url") {
            declarations.entry(git_string(name)?).or_default().1 = Some(git_string(&value)?);
        }
    }
    let mut paths = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    for (path, _) in declarations.values() {
        if let Some(path) = path
            && !paths.insert(path)
        {
            aliases.insert(path);
        }
    }
    let config = configuration(cwd, None, mode)?;
    let parent_identity = directory_identity(&tree.git_dir)?;
    let modules = tree.git_path("modules")?;
    let mut rows = Vec::new();
    for (name, (path, declaration)) in &declarations {
        let Some(path) = path else { continue };
        if target.is_some_and(|target| target.name != *name || target.path != *path) {
            continue;
        }
        // Newer Git can honor a configured admin directory even before cloning.
        let admin_override = value_of(&config, &config_key("submodule.", name, ".gitdir"))?;
        let has_external_admin = admin_override.is_some_and(|admin| {
            dunce::simplified(&cwd.join(admin)) != dunce::simplified(&modules.join(name))
        });
        let blocked = aliases.contains(path)
            || !safe_path(path)
            || !safe_path(Path::new(name))
            || has_external_admin;
        let (recorded, conflicted) = if blocked {
            (None, false)
        } else {
            gitlink(tree, path, mode)?
        };
        let child = if blocked {
            Location::Unsafe
        } else {
            match child_location(tree, &modules, name, path, mode) {
                Ok(child) => child,
                Err(error @ GitError::Cancelled) => return Err(error),
                Err(_) => Location::Unsafe,
            }
        };
        let url_key = config_key("submodule.", name, ".url");
        let configured_url = value_of(&config, &url_key)?
            .map(|url| address(url, &config))
            .transpose()?;
        let parent_source = if declaration
            .as_ref()
            .is_some_and(|url| relative(url.as_encoded_bytes()))
        {
            let remote = default_remote(current_branch(tree, mode)?.as_deref(), &config)?;
            let key = config_key("remote.", &remote, ".url");
            let base = value_of(&config, &key)?.unwrap_or_else(|| cwd.as_os_str().to_owned());
            Some((remote, base))
        } else {
            None
        };
        let declared_url = declaration
            .as_ref()
            .map(|url| address(resolve(url, parent_source.as_ref(), None)?, &config))
            .transpose()?;
        let clone_url = if child == Location::Empty {
            configured_url
                .as_ref()
                .or(declared_url.as_ref())
                .map(|url| clone_address(cwd, &modules.join(name), &url.configured, mode))
                .transpose()?
        } else {
            None
        };
        let child_sync_url = match (&child, declaration) {
            (Location::CheckedOut(child), Some(url)) => {
                let child_config = configuration(child.cwd(), None, mode)?;
                Some(address(
                    resolve(url, parent_source.as_ref(), Some(path))?,
                    &child_config,
                )?)
            }
            _ => None,
        };
        rows.push(Submodule {
            path: path.clone(),
            parent: tree.clone(),
            parent_identity,
            name: name.clone(),
            declaration: declaration.clone(),
            declared_url,
            initialized: configured_url.is_some(),
            configured_url,
            clone_url,
            child_sync_url,
            parent_source,
            active: value_of(&config, &config_key("submodule.", name, ".active"))?,
            active_patterns: values(&config, OsStr::new("submodule.active"))
                .map(<[u8]>::to_vec)
                .collect(),
            recorded,
            conflicted,
            head: match &child {
                Location::CheckedOut(child) => child.head.clone(),
                _ => None,
            },
            branch: match &child {
                Location::CheckedOut(child) => child.branch.clone(),
                _ => None,
            },
            child,
        });
    }
    rows.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(rows)
}

fn gitlink(
    tree: &Worktree,
    path: &Path,
    mode: Mode<'_>,
) -> Result<(Option<String>, bool), GitError> {
    let raw = git(
        &tree.root_path,
        &[
            "ls-files".as_ref(),
            "--stage".as_ref(),
            "-z".as_ref(),
            "--".as_ref(),
            path.as_os_str(),
        ],
        mode,
    )?;
    let mut recorded = None;
    let mut conflict = false;
    for row in records(&raw) {
        let (entry, entry_path) =
            split(row, b'\t').ok_or_else(|| invalid("invalid Git index entry"))?;
        if entry_path != path.as_os_str().as_encoded_bytes() {
            continue;
        }
        let (kind, entry) = split(entry, b' ').ok_or_else(|| invalid("invalid Git index mode"))?;
        let (id, stage) = split(entry, b' ').ok_or_else(|| invalid("invalid Git index stage"))?;
        match stage {
            b"0" if kind == b"160000" => recorded = Some(oid(id)?),
            b"0" => (),
            b"1" | b"2" | b"3" => conflict = true,
            _ => return Err(invalid("invalid Git index stage")),
        }
    }
    Ok((recorded, conflict))
}

fn safe_path(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
        && !(cfg!(windows) && raw.contains(&b'\\'))
        && raw.split(|&byte| byte == b'/').all(|part| {
            !part.is_empty() && part != b"." && part != b".." && !part.eq_ignore_ascii_case(b".git")
        })
}

fn child_location(
    tree: &Worktree,
    modules: &Path,
    name: &OsStr,
    path: &Path,
    mode: Mode<'_>,
) -> Result<Location, GitError> {
    let mut root = tree.root_path.clone();
    for part in path.components() {
        root.push(part);
        match plain_metadata(&root) {
            Ok(metadata) if metadata.is_dir() => (),
            Ok(_) => return Ok(Location::Unsafe),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    let git_entry = root.join(".git");
    match plain_metadata(&git_entry) {
        Ok(metadata) if metadata.is_dir() || metadata.is_file() => {
            // An absorbed module belongs to this parent's per-worktree modules directory.
            // Git otherwise follows a gitfile into an unrelated repository.
            let expected = if metadata.is_dir() {
                git_entry.canonicalize()?
            } else if let Some(expected) = module_admin_dir(modules, name)? {
                expected
            } else {
                return Ok(Location::Unsafe);
            };
            let worktree = Worktree::discover(&root)?;
            if worktree.root_path != root.canonicalize()?
                || worktree.common_git_dir == tree.common_git_dir
                || worktree.common_git_dir != expected
                || worktree.git_dir != expected
            {
                return Ok(Location::Unsafe);
            }
            let dir = worktree.git_dir.clone();
            return Ok(Location::CheckedOut(read_child(dir, Some(worktree), mode)?));
        }
        Ok(_) => return Ok(Location::Unsafe),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let Some(dir) = module_admin_dir(modules, name)? else {
        return Ok(Location::Empty);
    };
    // Discovery in a broken cache can walk upward into the parent repository.
    for field in ["--absolute-git-dir", "--git-common-dir"] {
        let output = git(&dir, &["rev-parse", "--path-format=absolute", field], mode)?;
        let path = output
            .strip_suffix(b"\n")
            .ok_or_else(|| invalid("unterminated Git directory"))?;
        if PathBuf::from(git_string(path)?).canonicalize()? != dir {
            return Ok(Location::Unsafe);
        }
    }
    Ok(Location::Cached(read_child(dir, None, mode)?))
}

fn module_admin_dir(modules: &Path, name: &OsStr) -> io::Result<Option<PathBuf>> {
    let mut dir = PathBuf::new();
    for part in std::iter::once(modules).chain(Path::new(name).iter().map(Path::new)) {
        dir.push(part);
        match plain_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => (),
            Ok(_) => {
                return Err(io::Error::other(
                    "submodule Git directory is not a directory",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    dir.canonicalize().map(Some)
}

fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    let linked = metadata.is_symlink();
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        linked || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    if linked {
        return Err(io::Error::other(
            "submodule path redirects outside its location",
        ));
    }
    Ok(metadata)
}

fn read_child(git_dir: PathBuf, tree: Option<Worktree>, mode: Mode<'_>) -> Result<Child, GitError> {
    let cwd = tree
        .as_ref()
        .map_or(git_dir.as_path(), |tree| &tree.root_path);
    let git_identity = directory_identity(&git_dir)?;
    let worktree_identity = tree
        .as_ref()
        .map(|tree| directory_identity(&tree.root_path))
        .transpose()?;
    let head = status(
        cwd,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        mode,
        1,
    )?
    .map(|raw| oid(raw.strip_suffix(b"\n").unwrap_or(&raw)))
    .transpose()?;
    let branch = status(cwd, &["symbolic-ref", "--quiet", "HEAD"], mode, 1)?
        .map(|raw| git_string(raw.strip_suffix(b"\n").unwrap_or(&raw)))
        .transpose()?;
    let config = configuration(cwd, None, mode)?;
    let remote = default_remote(branch.as_deref(), &config)?;
    let url_key = config_key("remote.", &remote, ".url");
    let url = values(&config, &url_key)
        .next()
        .map(git_string)
        .transpose()?
        .map(|url| address(url, &config))
        .transpose()?;
    Ok(Child {
        git_dir,
        git_identity,
        worktree_identity,
        tree,
        head,
        branch,
        remote,
        url,
    })
}

fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
    let meta = Dir::open_ambient_dir(path, ambient_authority())?.dir_metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn default_remote(branch: Option<&OsStr>, config: &Config) -> Result<OsString, GitError> {
    let remote = match branch.filter(|name| name.as_encoded_bytes().starts_with(b"refs/heads/")) {
        Some(branch) => value_of(config, &branch_key(branch, ".remote"))?,
        None => None,
    };
    Ok(remote.unwrap_or_else(|| "origin".into()))
}

fn configuration(cwd: &Path, git_dir: Option<&Path>, mode: Mode<'_>) -> Result<Config, GitError> {
    let mut command = git_command(cwd, mode)?;
    // GIT_CONFIG only changes the `git config` command, not submodule or fetch.
    command.env_remove("GIT_CONFIG");
    let mut args = Vec::new();
    let override_dir;
    if let Some(git_dir) = git_dir {
        override_dir = {
            let mut flag = OsString::from("--git-dir=");
            flag.push(git_dir.as_os_str());
            flag
        };
        args.push(override_dir.as_os_str());
    }
    args.extend(["config", "--null", "--list"].map(OsStr::new));
    let raw = invoke(command, &args, mode, |_| {})?.checked()?;
    config(&raw)
}

fn clone_address(
    cwd: &Path,
    git_dir: &Path,
    source: &OsStr,
    mode: Mode<'_>,
) -> Result<Address, GitError> {
    // The clone opens its own Git directory and cannot see the parent's local rewrites.
    let config = configuration(cwd, Some(git_dir), mode)?;
    let mut result = address(source.to_owned(), &config)?;
    if result.expanded != result.configured {
        // Git prefers a real repository or bundle on disk over transport rewriting.
        let candidate = |suffix| {
            let mut candidate = source.to_owned();
            candidate.push(suffix);
            cwd.join(candidate)
        };
        for suffix in ["/.git", "", ".git/.git", ".git"] {
            let path = candidate(suffix);
            if path.is_file() || path.is_dir() {
                if status(
                    cwd,
                    &[
                        "rev-parse".as_ref(),
                        "--resolve-git-dir".as_ref(),
                        path.as_os_str(),
                    ],
                    mode,
                    128,
                )?
                .is_none()
                {
                    continue;
                }
                result.expanded = result.configured.clone();
                return Ok(result);
            }
        }
        if candidate(".bundle").is_file() || candidate("").is_file() {
            result.expanded = result.configured.clone();
        }
    }
    Ok(result)
}

fn config(raw: &[u8]) -> Result<Config, GitError> {
    if !raw.is_empty() && !raw.ends_with(&[0]) {
        return Err(invalid("unterminated Git config"));
    }
    Ok(records(raw)
        .map(|row| {
            let (key, value) = split(row, b'\n').unwrap_or((row, b""));
            (key.to_vec(), value.to_vec())
        })
        .collect())
}

fn values<'a>(config: &'a Config, key: &'a OsStr) -> impl DoubleEndedIterator<Item = &'a [u8]> {
    config.iter().filter_map(move |(name, value)| {
        (name == key.as_encoded_bytes()).then_some(value.as_slice())
    })
}

fn value_of(config: &Config, key: &OsStr) -> Result<Option<OsString>, GitError> {
    Ok(values(config, key)
        .next_back()
        .map(git_string)
        .transpose()?)
}

fn config_key(prefix: &str, name: &OsStr, suffix: &str) -> OsString {
    let mut key = OsString::from(prefix);
    key.push(name);
    key.push(suffix);
    key
}

fn relative(raw: &[u8]) -> bool {
    raw.starts_with(b"./") || raw.starts_with(b"../")
}

fn resolve(
    url: &OsStr,
    source: Option<&(OsString, OsString)>,
    child: Option<&Path>,
) -> Result<OsString, GitError> {
    let Some((_, base)) = source else {
        return Ok(url.to_owned());
    };
    let mut base_raw = base.as_encoded_bytes();
    if base_raw.is_empty() {
        return Err(invalid("empty submodule base address"));
    }
    let separator = |byte: &u8| *byte == b'/' || cfg!(windows) && *byte == b'\\';
    if base_raw.last().is_some_and(separator) {
        base_raw = &base_raw[..base_raw.len() - 1];
    }
    let local = !base_raw
        .iter()
        .take_while(|&&byte| byte != b'/')
        .any(|&byte| byte == b':');
    let relative_base = local && !Path::new(base).is_absolute();
    let mut base = Vec::new();
    if relative_base && !relative(base_raw) {
        base.extend(b"./");
    }
    base.extend(base_raw);
    let mut rest = url.as_encoded_bytes();
    let mut colon = false;
    while relative(rest) {
        if let Some(tail) = rest.strip_prefix(b"../") {
            rest = tail;
            if let Some(last) = base.iter().rposition(separator) {
                base.truncate(last);
            } else if let Some(last) = base.iter().rposition(|&byte| byte == b':') {
                base.truncate(last);
                colon = true;
            } else if relative_base || base == b"." {
                return Err(invalid("submodule relative address exceeds its base"));
            } else {
                base = b".".to_vec();
            }
        } else {
            rest = &rest[2..];
        }
    }
    base.push(if colon { b':' } else { b'/' });
    base.extend(rest.strip_suffix(b"/").unwrap_or(rest));
    let base = base.strip_prefix(b"./").unwrap_or(&base);
    let mut resolved = Vec::new();
    if relative_base && let Some(child) = child {
        for _ in child.components() {
            resolved.extend(b"../");
        }
    }
    resolved.extend(base);
    Ok(git_string(&resolved)?)
}

fn address(configured: OsString, config: &Config) -> Result<Address, GitError> {
    let mut best = None;
    let mut base_order = BTreeMap::new();
    let raw = configured.as_encoded_bytes();
    for (order, (key, prefix)) in config.iter().enumerate() {
        let Some(base) = key
            .strip_prefix(b"url.")
            .and_then(|key| key.strip_suffix(b".insteadof"))
        else {
            continue;
        };
        let order = *base_order.entry(base).or_insert(order);
        if raw.starts_with(prefix)
            && best.is_none_or(|(_, size, prior)| {
                prefix.len() > size || prefix.len() == size && order < prior
            })
        {
            best = Some((base, prefix.len(), order));
        }
    }
    let expanded = match best {
        Some((base, size, _)) => git_string(&[base, &raw[size..]].concat())?,
        None => configured.clone(),
    };
    Ok(Address {
        configured,
        expanded,
    })
}

fn show_address(address: &OsStr) -> String {
    let text = address.to_string_lossy();
    if let Some((scheme, _)) = text.split_once("://") {
        let Ok(parsed) = url::Url::parse(&text) else {
            return "…".into();
        };
        if scheme == "file" && parsed.host_str().is_none() {
            return format!("file://{}", parsed.path());
        }
        if let Some(host) = parsed.host_str() {
            let port = parsed
                .port()
                .map_or_else(String::new, |port| format!(":{port}"));
            return format!(
                "{}://{host}{port}/… [{}]",
                parsed.scheme(),
                address_fingerprint(parsed.path())
            );
        }
        return "…".into();
    }
    if !Path::new(address).is_absolute()
        && let Some((host, path)) = text.split_once(':')
        && !host.contains('/')
    {
        let host = host.rsplit('@').next().unwrap_or("");
        if !path.starts_with(':')
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return format!("{host}:… [{}]", address_fingerprint(path));
        }
        return "…".into();
    }
    let mut shown = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            shown.extend(ch.escape_default());
        } else {
            shown.push(ch);
        }
    }
    shown
}

fn address_fingerprint(path: &str) -> String {
    let mut fingerprint = String::with_capacity(12);
    for byte in &Sha256::digest(path.as_bytes())[..6] {
        write!(fingerprint, "{byte:02x}").expect("writing to String cannot fail");
    }
    fingerprint
}

fn records(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    raw.split(|&byte| byte == 0).filter(|row| !row.is_empty())
}

fn split(raw: &[u8], byte: u8) -> Option<(&[u8], &[u8])> {
    let at = raw.iter().position(|&item| item == byte)?;
    Some((&raw[..at], &raw[at + 1..]))
}

fn git(cwd: &Path, args: &[impl AsRef<OsStr>], mode: Mode<'_>) -> Result<Vec<u8>, GitError> {
    execute(
        cwd,
        &args.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        mode,
        |_| {},
    )?
    .checked()
}

fn status(
    cwd: &Path,
    args: &[impl AsRef<OsStr>],
    mode: Mode<'_>,
    absent: i32,
) -> Result<Option<Vec<u8>>, GitError> {
    let output = execute(
        cwd,
        &args.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        mode,
        |_| {},
    )?;
    if output.status.code() == Some(absent) {
        Ok(None)
    } else {
        output.checked().map(Some)
    }
}

fn invalid(detail: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidData, detail).into()
}
