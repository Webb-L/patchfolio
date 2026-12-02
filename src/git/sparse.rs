//! Changes the sparse rules and index through Git for one worktree.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use cap_fs_ext::MetadataExt;
use cap_std::{ambient_authority, fs::Dir};

use super::{
    GitError, Mode, execute, execute_with_input, git_command,
    operations::operation_in_progress,
    repository::{RefreshQueue, Worktree, WriteError, git_string},
};

const ENABLED: &str = "core.sparsecheckout";
const CONE: &str = "core.sparsecheckoutcone";
const WORKTREE_CONFIG: &str = "extensions.worktreeconfig";
const INDEX_OPTIONS: [&str; 6] = [
    "-c",
    "core.sparseCheckout=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "submodule.recurse=false",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SparseMode {
    Disabled,
    Cone,
    Custom,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SparseChange {
    Directories(BTreeSet<PathBuf>),
    Disable,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SparseBlockerKind {
    Directory,
    Modified,
    Untracked,
    Ignored,
    Collision,
    Unmerged,
    Operation,
    Config,
    Submodule,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SparseBlocker {
    pub kind: SparseBlockerKind,
    path: Option<PathBuf>,
}

impl SparseBlocker {
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Setting {
    scope: Vec<u8>,
    origin: Vec<u8>,
    key: String,
    value: Vec<u8>,
}

#[derive(Debug, Eq, PartialEq)]
struct Entry {
    path: PathBuf,
    tag: u8,
    data: Vec<u8>,
}

impl Entry {
    fn skipped(&self) -> bool {
        self.tag.eq_ignore_ascii_case(&b'S')
    }

    fn unmerged(&self) -> bool {
        !self.data.ends_with(b" 0")
    }

    fn gitlink(&self) -> bool {
        self.data.starts_with(b"160000 ")
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Basis {
    directories: [(u64, u64); 3],
    config: Vec<Setting>,
    rules: Option<Vec<u8>>,
    entries: Vec<Entry>,
}

pub struct SparseState {
    tree: Worktree,
    mode: SparseMode,
    directories: BTreeSet<PathBuf>,
    choices: BTreeSet<PathBuf>,
    basis: Arc<Basis>,
    config_origin: Option<PathBuf>,
}

impl SparseState {
    pub fn read(tree: &Worktree, mode: Mode<'_>) -> Result<Self, GitError> {
        let config = config(tree, mode)?;
        let identities = [
            directory_identity(&tree.root_path)?,
            directory_identity(&tree.git_dir)?,
            directory_identity(&tree.common_git_dir)?,
        ];
        let config_origin = setting(&config, ENABLED)
            .and_then(|setting| setting.origin.strip_prefix(b"file:"))
            .map(git_string)
            .transpose()?
            .map(PathBuf::from);
        let rules = read_optional(&rules_path(tree))?;
        let index = git(
            &tree.root_path,
            &[
                &INDEX_OPTIONS[..],
                &["ls-files", "--cached", "-v", "--stage", "-z"],
            ]
            .concat(),
            mode,
        )?;
        let entries = records(&index)
            .map(parse_entry)
            .collect::<Result<Vec<_>, _>>()?;
        let mut directories = BTreeSet::new();
        let state = if !is_configured(&config, ENABLED) {
            SparseMode::Disabled
        } else if rules.is_some() && is_configured(&config, CONE) {
            let list = output(
                &tree.root_path,
                &["-c", "core.quotePath=false", "sparse-checkout", "list"],
                mode,
            )?;
            let has_warning = !list.diagnostic.is_empty();
            let list = list.checked()?;
            if has_warning {
                SparseMode::Custom
            } else {
                for line in list
                    .split(|&byte| byte == b'\n')
                    .filter(|line| !line.is_empty())
                {
                    directories.insert(native_path(&unquote(line)?)?);
                }
                SparseMode::Cone
            }
        } else {
            SparseMode::Custom
        };
        let choices = entries
            .iter()
            .flat_map(|entry| {
                entry
                    .path
                    .ancestors()
                    .skip(usize::from(!entry.gitlink()))
                    .filter(|path| !path.as_os_str().is_empty())
                    .map(Path::to_owned)
            })
            .collect();
        Ok(Self {
            tree: tree.clone(),
            mode: state,
            directories,
            choices,
            basis: Arc::new(Basis {
                directories: identities,
                config,
                rules,
                entries,
            }),
            config_origin,
        })
    }

    pub fn mode(&self) -> SparseMode {
        self.mode
    }

    pub fn directories(&self) -> &BTreeSet<PathBuf> {
        &self.directories
    }

    pub fn choices(&self) -> &BTreeSet<PathBuf> {
        &self.choices
    }

    pub fn rules(&self) -> Option<&[u8]> {
        self.basis.rules.as_deref()
    }

    pub fn retained(&self) -> usize {
        self.basis
            .entries
            .iter()
            .filter(|entry| !entry.skipped())
            .count()
    }

    pub fn can_disable(&self) -> bool {
        self.mode != SparseMode::Disabled || self.basis.entries.iter().any(Entry::skipped)
    }

    pub fn config_source(&self) -> Option<&Path> {
        self.config_origin.as_deref()
    }

    pub fn plan(&self, change: SparseChange, mode: Mode<'_>) -> Result<SparsePlan, WriteError> {
        if Worktree::discover(&self.tree.root_path)? != self.tree {
            return Err(WriteError::Stale);
        }
        let current = Self::read(&self.tree, mode)?;
        if self.basis != current.basis {
            return Err(WriteError::Stale);
        }
        Ok(current.build_plan(change, mode)?)
    }

    fn build_plan(&self, change: SparseChange, mode: Mode<'_>) -> Result<SparsePlan, GitError> {
        let migrates = !is_configured(&self.basis.config, WORKTREE_CONFIG);
        let mut checks = BTreeSet::new();
        let peers = peers(&self.tree, migrates, mode, &mut checks)?;
        check_config(&self.tree, &self.basis.config, migrates, &mut checks)?;
        let rules = match &change {
            SparseChange::Directories(dirs) => directory_rules(self, dirs, mode, &mut checks)?,
            SparseChange::Disable => None,
        };
        let affected = if rules.is_some() || change == SparseChange::Disable {
            affected(self, rules.as_deref(), mode, &mut checks)?
        } else {
            Affected::default()
        };
        Ok(SparsePlan {
            tree: self.tree.clone(),
            basis: self.basis.clone(),
            change,
            rules,
            affected,
            peers,
            migrates,
            replaces: self.mode == SparseMode::Custom,
            blockers: checks.into_iter().collect(),
        })
    }
}

pub struct SparsePlan {
    tree: Worktree,
    basis: Arc<Basis>,
    change: SparseChange,
    rules: Option<Vec<u8>>,
    affected: Affected,
    peers: BTreeMap<Worktree, Vec<Setting>>,
    migrates: bool,
    replaces: bool,
    blockers: Vec<SparseBlocker>,
}

#[derive(Default, Eq, PartialEq)]
struct Affected {
    retained: BTreeSet<PathBuf>,
    removed: BTreeMap<PathBuf, Option<(u64, u64)>>,
    restored: BTreeSet<PathBuf>,
}

#[derive(Debug)]
pub enum SparseFailure {
    Confirmation,
    Blocked(Vec<SparseBlocker>),
    Git(GitError),
    Unverified,
    SetCone(GitError),
}

pub struct SparseOutcome {
    pub result: Result<(), SparseFailure>,
    pub state: Result<SparseState, GitError>,
}

impl SparsePlan {
    pub fn blockers(&self) -> &[SparseBlocker] {
        &self.blockers
    }

    pub fn migrates_config(&self) -> bool {
        self.migrates
    }

    pub fn replaces_custom_rules(&self) -> bool {
        self.replaces
    }

    pub fn removed_count(&self) -> usize {
        self.affected.removed.len()
    }

    pub fn restored_count(&self) -> usize {
        self.affected.restored.len()
    }

    pub fn change(&self) -> &SparseChange {
        &self.change
    }

    pub fn apply(
        &self,
        confirmed: bool,
        refresh: &RefreshQueue,
    ) -> Result<SparseOutcome, WriteError> {
        let related = self.peers.keys().cloned().collect::<Vec<_>>();
        self.tree
            .selection(())
            .write_group_locked(&related, refresh, |tree| {
                let current = SparseState::read(tree, Mode::OfflineRead)?;
                if current.basis != self.basis {
                    return Err(WriteError::Stale);
                }
                let plan = current.build_plan(self.change.clone(), Mode::OfflineRead)?;
                if plan.peers != self.peers || plan.rules != self.rules {
                    return Err(WriteError::Stale);
                }
                let result = if !plan.blockers.is_empty() {
                    Err(SparseFailure::Blocked(plan.blockers))
                } else if !self.blockers.is_empty() || plan.affected != self.affected {
                    return Err(WriteError::Stale);
                } else if !confirmed && (plan.migrates || plan.replaces) {
                    Err(SparseFailure::Confirmation)
                } else {
                    plan.write()
                };
                Ok(SparseOutcome {
                    result,
                    state: SparseState::read(tree, Mode::OfflineRead),
                })
            })
    }

    fn write(&self) -> Result<(), SparseFailure> {
        let cwd = &self.tree.root_path;
        let native_args = |args: &[&'static str]| [&INDEX_OPTIONS[..], args].concat();
        if let Some(rules) = &self.rules {
            let args = native_args(&["sparse-checkout", "set", "--no-cone", "--stdin"]);
            input(cwd, &args, Mode::OfflineWrite, rules).map_err(SparseFailure::Git)?;
            let state =
                SparseState::read(&self.tree, Mode::OfflineRead).map_err(SparseFailure::Git)?;
            if state.mode != SparseMode::Custom
                || state.rules() != Some(rules)
                || !self.matches_index(&state)
                || !self.verify_disk().map_err(SparseFailure::Git)?
            {
                return Err(SparseFailure::Unverified);
            }
            // The matching rule file and index are already durable if this config write fails.
            git(
                cwd,
                &["config", "--worktree", "core.sparseCheckoutCone", "true"],
                Mode::OfflineWrite,
            )
            .map_err(SparseFailure::SetCone)?;
        } else {
            let args = native_args(&["sparse-checkout", "disable"]);
            git(cwd, &args, Mode::OfflineWrite).map_err(SparseFailure::Git)?;
        }
        let state = SparseState::read(&self.tree, Mode::OfflineRead).map_err(SparseFailure::Git)?;
        let expected = if self.rules.is_some() {
            SparseMode::Cone
        } else {
            SparseMode::Disabled
        };
        if state.mode != expected
            || !self.matches_index(&state)
            || !self.verify_disk().map_err(SparseFailure::Git)?
            || self.rules.is_some() && state.rules() != self.rules.as_deref()
        {
            return Err(SparseFailure::Unverified);
        }
        for (peer, before) in &self.peers {
            let after = config(peer, Mode::OfflineRead).map_err(SparseFailure::Git)?;
            let peer_settings = |setting: &&Setting| setting.key != WORKTREE_CONFIG;
            if !before
                .iter()
                .filter(peer_settings)
                .eq(after.iter().filter(peer_settings))
            {
                return Err(SparseFailure::Unverified);
            }
        }
        Ok(())
    }

    fn matches_index(&self, state: &SparseState) -> bool {
        self.basis.entries.len() == state.basis.entries.len()
            && self
                .basis
                .entries
                .iter()
                .zip(&state.basis.entries)
                .all(|(before, after)| {
                    before.path == after.path
                        && before.data == after.data
                        && after.skipped() != self.affected.retained.contains(&after.path)
                })
    }

    fn verify_disk(&self) -> Result<bool, GitError> {
        let root = &self.tree.root_path;
        for path in self.affected.removed.keys() {
            if exists(&root.join(path))? {
                return Ok(false);
            }
        }
        for entry in self
            .basis
            .entries
            .iter()
            .filter(|entry| self.affected.restored.contains(&entry.path))
        {
            if !metadata(&root.join(&entry.path))?
                .is_some_and(|metadata| metadata.is_dir() == entry.gitlink())
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn affected(
    state: &SparseState,
    rules: Option<&[u8]>,
    mode: Mode<'_>,
    blockers: &mut BTreeSet<SparseBlocker>,
) -> Result<Affected, GitError> {
    use SparseBlockerKind::*;

    let tree = &state.tree;
    if operation_in_progress(tree)? {
        block(blockers, Operation, None);
    }
    let cwd = &tree.root_path;
    let root = Dir::open_ambient_dir(cwd, ambient_authority())?;
    let paths = || state.basis.entries.iter().map(|entry| entry.path.as_path());
    let desired = match rules {
        Some(rules) => match_rules(cwd, Some((rules, false)), paths(), mode)?,
        None => paths().map(Path::to_owned).collect(),
    };
    let previous = if state.mode != SparseMode::Disabled && state.rules().is_some() {
        match_rules(cwd, None, paths(), mode)?
    } else {
        paths().map(Path::to_owned).collect()
    };
    let mut result = Affected {
        retained: desired,
        ..Default::default()
    };
    let mut removable = BTreeSet::new();
    for entry in &state.basis.entries {
        let path = &entry.path;
        if entry.unmerged() {
            block(blockers, Unmerged, Some(path));
            continue;
        }
        if result.retained.contains(path) {
            if entry.skipped() || !previous.contains(path) {
                if let Some(collision) = obstructing_path(cwd, path, entry.gitlink())? {
                    block(blockers, Collision, Some(&collision));
                } else if entry.skipped() {
                    result.restored.insert(path.clone());
                }
            }
        } else {
            let occupied = obstructing_path(cwd, path, false)?;
            if entry.skipped() && occupied.is_none() {
                continue;
            }
            let identity = match occupied.as_ref() {
                Some(obstruction) if obstruction != path => {
                    block(blockers, Collision, Some(obstruction));
                    None
                }
                Some(_) => match root.symlink_metadata(path) {
                    Ok(meta) => Some((meta.dev(), meta.ino())),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                },
                None => None,
            };
            result.removed.insert(path.clone(), identity);
            removable.extend(
                path.ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty()),
            );
            if entry.gitlink() {
                if occupied.is_some() {
                    block(blockers, Submodule, Some(path));
                }
            } else if entry.tag.is_ascii_lowercase() {
                block(blockers, Modified, Some(path));
            }
        }
    }
    if !result.removed.is_empty() {
        let dirty = git(
            cwd,
            &[
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=no",
                "--no-renames",
                "--ignore-submodules=none",
            ],
            mode,
        )?;
        for record in records(&dirty) {
            let path = native_path(
                record
                    .get(3..)
                    .ok_or_else(|| invalid("malformed Git status"))?,
            )?;
            if result.removed.contains_key(&path) {
                block(blockers, Modified, Some(&path));
            }
        }
        for (kind, ignored) in [(Untracked, false), (Ignored, true)] {
            let mut args = vec![
                "-c",
                "core.fsmonitor=false",
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
            ];
            if ignored {
                args.push("--ignored");
            }
            let others = git(cwd, &args, mode)?;
            let relevant = records(&others)
                .map(|raw| native_path(raw.strip_suffix(b"/").unwrap_or(raw)))
                .collect::<Result<BTreeSet<_>, _>>()?
                .into_iter()
                .filter(|path| path.ancestors().any(|parent| removable.contains(parent)))
                .collect::<BTreeSet<_>>();
            let wanted = match_rules(
                cwd,
                rules.map(|bytes| (bytes, false)),
                relevant.iter().map(PathBuf::as_path),
                mode,
            )?;
            for path in relevant.difference(&wanted) {
                block(blockers, kind, Some(path));
            }
        }
    }
    Ok(result)
}

fn obstructing_path(cwd: &Path, relative: &Path, gitlink: bool) -> io::Result<Option<PathBuf>> {
    let mut path = PathBuf::new();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(cwd.join(&path)) {
            Ok(metadata) if metadata.is_dir() && (parts.peek().is_some() || gitlink) => (),
            Ok(_) => return Ok(Some(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = Dir::open_ambient_dir(path, ambient_authority())?.dir_metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn directory_rules(
    state: &SparseState,
    dirs: &BTreeSet<PathBuf>,
    mode: Mode<'_>,
    blockers: &mut BTreeSet<SparseBlocker>,
) -> Result<Option<Vec<u8>>, GitError> {
    let mut selections = Vec::new();
    let mut valid = true;
    for path in dirs {
        let raw = git_path_bytes(path);
        if !state.choices.contains(path) || raw.iter().any(|byte| matches!(byte, b'\r' | b'\n')) {
            block(blockers, SparseBlockerKind::Directory, Some(path));
            valid = false;
        } else {
            selections.push(b'/');
            selections.extend_from_slice(&raw);
            selections.extend_from_slice(b"/\n");
        }
    }
    if !valid {
        return Ok(None);
    }
    let temp = tempfile::tempdir()?;
    git(temp.path(), &["init", "--quiet", "--template="], mode)?;
    input(
        temp.path(),
        &[
            "--git-dir=.git",
            "--work-tree=.",
            "sparse-checkout",
            "set",
            "--cone",
            "--no-sparse-index",
            "--skip-checks",
            "--stdin",
        ],
        mode,
        &selections,
    )?;
    let rules = fs::read(temp.path().join(".git/info/sparse-checkout"))?;
    let sample = dirs
        .iter()
        .flat_map(|path| {
            path.ancestors()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(|parent| parent.join(".patchfolio-sparse-check"))
        })
        .collect::<BTreeSet<_>>();
    let paths = || {
        sample
            .iter()
            .map(PathBuf::as_path)
            .chain(state.basis.entries.iter().map(|entry| entry.path.as_path()))
    };
    let non_cone = match_rules(&state.tree.root_path, Some((&rules, false)), paths(), mode)?;
    let cone = match_rules(
        &state.tree.root_path,
        Some((&selections, true)),
        paths(),
        mode,
    )?;
    if non_cone != cone || !sample.is_subset(&cone) {
        for path in dirs {
            block(blockers, SparseBlockerKind::Directory, Some(path));
        }
        return Ok(None);
    }
    Ok(Some(rules))
}

fn match_rules<'a>(
    cwd: &Path,
    rules: Option<(&[u8], bool)>,
    paths: impl Iterator<Item = &'a Path>,
    mode: Mode<'_>,
) -> Result<BTreeSet<PathBuf>, GitError> {
    let bytes = paths.fold(Vec::new(), |mut bytes, path| {
        bytes.extend_from_slice(&git_path_bytes(path));
        bytes.push(0);
        bytes
    });
    if bytes.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut args = vec![
        OsStr::new("sparse-checkout"),
        OsStr::new("check-rules"),
        OsStr::new("-z"),
    ];
    let temp;
    if let Some((rules, cone)) = rules {
        temp = tempfile::NamedTempFile::new()?;
        temp.as_file().write_all(rules)?;
        args.extend([
            OsStr::new(if cone { "--cone" } else { "--no-cone" }),
            "--rules-file".as_ref(),
            temp.path().as_os_str(),
        ]);
    }
    let matched = execute_with_input(cwd, &args, mode, &bytes, |_| {})?.checked()?;
    records(&matched).map(native_path).collect()
}

fn config(tree: &Worktree, mode: Mode<'_>) -> Result<Vec<Setting>, GitError> {
    let mut settings = Vec::new();
    for (kind, regex) in [
        (
            "--type=bool",
            r"^(core\.(sparsecheckout|sparsecheckoutcone|bare)|index\.sparse|extensions\.worktreeconfig)$",
        ),
        (
            "--type=path",
            r"^(core\.worktree|include\.path|includeif\..*\.path)$",
        ),
    ] {
        let args = [
            "config",
            "-z",
            "--show-scope",
            "--show-origin",
            kind,
            "--get-regexp",
            regex,
        ];
        let output = output(&tree.root_path, &args, mode)?;
        if output.status.code() == Some(1) && output.diagnostic.is_empty() {
            continue;
        }
        let bytes = output.checked()?;
        let mut records = records(&bytes);
        while let Some(scope) = records.next() {
            let origin = records
                .next()
                .ok_or_else(|| invalid("missing Git config origin"))?;
            let value = records
                .next()
                .ok_or_else(|| invalid("missing Git config key"))?;
            let (key, value) =
                split_record(value, b'\n').ok_or_else(|| invalid("malformed Git config value"))?;
            let key = String::from_utf8_lossy(key).into_owned();
            settings.push(Setting {
                scope: scope.to_vec(),
                origin: origin.to_vec(),
                key,
                value: value.to_vec(),
            });
        }
    }
    Ok(settings)
}

fn setting<'a>(settings: &'a [Setting], key: &str) -> Option<&'a Setting> {
    settings.iter().rev().find(|setting| setting.key == key)
}

fn is_configured(settings: &[Setting], key: &str) -> bool {
    setting(settings, key).is_some_and(|setting| setting.value == b"true")
}

fn check_config(
    tree: &Worktree,
    settings: &[Setting],
    migrates: bool,
    blockers: &mut BTreeSet<SparseBlocker>,
) -> Result<(), GitError> {
    let common = tree.common_git_dir.join("config");
    let owned = tree.git_dir.join("config.worktree");
    for file in [&owned, &rules_path(tree)] {
        if !writable_path(file)? {
            block(blockers, SparseBlockerKind::Config, Some(file));
        }
    }
    if migrates
        && (!writable_path(&common)?
            || is_configured(settings, "core.bare")
            || setting(settings, "core.worktree").is_some()
            || exists(&owned)?
            || exists(&tree.common_git_dir.join("config.worktree"))?)
    {
        block(blockers, SparseBlockerKind::Config, Some(&common));
    }
    if settings.iter().any(|setting| setting.scope == b"command")
        || settings
            .iter()
            .any(|setting| include_points_to(tree, setting, &owned))
        || setting(settings, WORKTREE_CONFIG).is_some_and(|setting| {
            setting.scope != b"local" || origin(tree, setting).as_deref() != Some(&common)
        })
    {
        block(blockers, SparseBlockerKind::Config, Some(&common));
    }
    Ok(())
}

fn peers(
    tree: &Worktree,
    migrates: bool,
    mode: Mode<'_>,
    blockers: &mut BTreeSet<SparseBlocker>,
) -> Result<BTreeMap<Worktree, Vec<Setting>>, GitError> {
    let mut peers = BTreeMap::new();
    for entry in tree
        .worktrees()?
        .into_iter()
        .filter(|entry| !entry.bare && entry.path != tree.root_path)
    {
        let peer = match Worktree::discover(&entry.path) {
            Ok(peer)
                if peer.common_git_dir == tree.common_git_dir && peer.root_path == entry.path =>
            {
                peer
            }
            _ => {
                block(blockers, SparseBlockerKind::Config, Some(&entry.path));
                continue;
            }
        };
        let selected_config = tree.git_dir.join("config.worktree");
        let peer_config = peer.git_dir.join("config.worktree");
        if (migrates && exists(&peer_config)?) || !writable_path(&peer_config)? {
            block(blockers, SparseBlockerKind::Config, Some(&peer_config));
        }
        let peer_rules = rules_path(&peer);
        if !writable_path(&peer_rules)? {
            block(blockers, SparseBlockerKind::Config, Some(&peer_rules));
        }
        let settings = config(&peer, mode)?;
        if settings
            .iter()
            .any(|setting| include_points_to(&peer, setting, &selected_config))
        {
            block(blockers, SparseBlockerKind::Config, Some(&peer_config));
        }
        peers.insert(peer, settings);
    }
    Ok(peers)
}

fn origin(tree: &Worktree, setting: &Setting) -> Option<PathBuf> {
    let path = PathBuf::from(git_string(setting.origin.strip_prefix(b"file:")?).ok()?);
    tree.root_path.join(path).canonicalize().ok()
}

fn include_points_to(tree: &Worktree, setting: &Setting, target: &Path) -> bool {
    if !setting.key.starts_with("include") {
        return false;
    }
    let Ok(path) = git_string(&setting.value).map(PathBuf::from) else {
        return true;
    };
    let resolved = if path.is_absolute() {
        path
    } else {
        let Some(source) = origin(tree, setting) else {
            return true;
        };
        source.parent().unwrap_or(&source).join(path)
    };
    resolved == target
        || resolved.canonicalize().is_ok_and(|path| path == target)
        || resolved
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| {
                resolved
                    .file_name()
                    .is_some_and(|name| parent.join(name) == target)
            })
}

fn rules_path(tree: &Worktree) -> PathBuf {
    tree.git_dir.join("info/sparse-checkout")
}

fn writable_path(file: &Path) -> io::Result<bool> {
    let parent = file.parent().expect("Git metadata path has a parent");
    let dir_ok = metadata(parent)?.is_none_or(|meta| meta.is_dir());
    let file_ok = metadata(file)?.is_none_or(|meta| meta.is_file());
    Ok(dir_ok && file_ok)
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    Ok(metadata(path)?.is_some())
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    if !writable_path(path)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe sparse rule file",
        ));
    }
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse_entry(record: &[u8]) -> Result<Entry, GitError> {
    let (head, path) =
        split_record(record, b'\t').ok_or_else(|| invalid("malformed sparse index entry"))?;
    if head.get(1) != Some(&b' ') {
        return Err(invalid("missing sparse index tag"));
    }
    Ok(Entry {
        path: native_path(path)?,
        tag: head[0],
        data: head[2..].to_vec(),
    })
}

fn native_path(raw: &[u8]) -> Result<PathBuf, GitError> {
    let path = PathBuf::from(git_string(raw)?);
    if raw.is_empty()
        || raw.split(|&byte| byte == b'/').any(|part| {
            part.is_empty() || part == b"." || part == b".." || part.eq_ignore_ascii_case(b".git")
        })
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(invalid("unsafe Git path in sparse checkout"));
    }
    Ok(path)
}

fn git_path_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for part in path.iter() {
        if !bytes.is_empty() {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(part.as_encoded_bytes());
    }
    bytes
}

fn unquote(line: &[u8]) -> Result<Vec<u8>, GitError> {
    if !line.starts_with(b"\"") {
        return Ok(line.to_vec());
    }
    let raw = line
        .strip_prefix(b"\"")
        .and_then(|line| line.strip_suffix(b"\""))
        .ok_or_else(|| invalid("malformed quoted sparse directory"))?;
    let mut decoded = Vec::new();
    let mut bytes = raw.iter().copied();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte != b'\\' {
            byte
        } else {
            match bytes.next() {
                Some(b'\\') => b'\\',
                Some(b'"') => b'"',
                Some(b'a') => 7,
                Some(b'b') => 8,
                Some(b't') => b'\t',
                Some(b'n') => b'\n',
                Some(b'v') => 11,
                Some(b'f') => 12,
                Some(b'r') => b'\r',
                Some(first @ b'0'..=b'3') => {
                    let second = bytes.next().filter(|byte| matches!(byte, b'0'..=b'7'));
                    let third = bytes.next().filter(|byte| matches!(byte, b'0'..=b'7'));
                    let (Some(second), Some(third)) = (second, third) else {
                        return Err(invalid("malformed Git octal escape"));
                    };
                    (first - b'0') * 64 + (second - b'0') * 8 + (third - b'0')
                }
                _ => return Err(invalid("unknown Git path escape")),
            }
        });
    }
    Ok(decoded)
}

fn block(blockers: &mut BTreeSet<SparseBlocker>, kind: SparseBlockerKind, path: Option<&Path>) {
    blockers.insert(SparseBlocker {
        kind,
        path: path.map(Path::to_owned),
    });
}

fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
}

fn split_record(record: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let mut parts = record.splitn(2, |&byte| byte == delimiter);
    Some((parts.next()?, parts.next()?))
}

fn output(cwd: &Path, args: &[&str], mode: Mode<'_>) -> Result<super::GitOutput, GitError> {
    let reads_or_writes_config = args.first() == Some(&"config");
    let args = args.iter().map(OsStr::new).collect::<Vec<_>>();
    if reads_or_writes_config {
        let mut command = git_command(cwd, mode)?;
        command.env_remove("GIT_CONFIG");
        super::invoke(command, &args, mode, |_| {})
    } else {
        execute(cwd, &args, mode, |_| {})
    }
}

fn git(cwd: &Path, args: &[&str], mode: Mode<'_>) -> Result<Vec<u8>, GitError> {
    output(cwd, args, mode)?.checked()
}

fn input(cwd: &Path, args: &[&str], mode: Mode<'_>, bytes: &[u8]) -> Result<Vec<u8>, GitError> {
    let args = args.iter().map(OsStr::new).collect::<Vec<_>>();
    execute_with_input(cwd, &args, mode, bytes, |_| {})?.checked()
}

fn invalid(message: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}
