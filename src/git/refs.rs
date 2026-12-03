use super::repository::{
    RefreshQueue, Worktree, WorktreeEntry, WriteError, WriteScope, git_string,
};
use super::{
    GitError, Mode, Progress, diagnostics, execute, git_command,
    history::{ObjectFormat, oid},
    prepare_git, run,
};
use crate::process::Running;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;

pub enum RefAction {
    CreateBranch { name: OsString, start: OsString },
    SwitchBranch(OsString),
    RenameBranch { name: OsString, new_name: OsString },
    DeleteBranch(OsString),
    CreateTag { name: OsString, start: OsString },
    DeleteTag(OsString),
    AddRemote { name: OsString, address: OsString },
    SetRemote { name: OsString, address: OsString },
    RemoveRemote(OsString),
    Fetch(OsString),
    Pull { remote: OsString, branch: OsString },
    Push { remote: OsString, branch: OsString },
}

/// Retain actual destinations for the write check. URLs may contain credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct RefState {
    pub tree: Worktree,
    pub current: WorktreeEntry,
    pub conflicts: bool,
    refs: BTreeMap<OsString, OsString>,
    tags: BTreeMap<OsString, OsString>,
    remotes: BTreeMap<OsString, (Vec<u8>, Vec<u8>)>,
    remote_config: Vec<u8>,
}

fn input(message: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

pub(super) fn git_address(address: &OsStr) -> Result<&OsStr, GitError> {
    let raw = address.as_encoded_bytes();
    // Native file paths, scp-style addresses and Git's built-in network transports.
    // An arbitrary scheme can launch an external git-remote-* executable.
    let external = raw.iter().position(|c| *c == b':').is_some_and(|colon| {
        let (scheme, tail) = raw.split_at(colon);
        !scheme.contains(&b'/')
            && !scheme.contains(&b'\\')
            && (tail.starts_with(b"::")
                || (tail.starts_with(b"://")
                    && !matches!(
                        scheme,
                        b"git"
                            | b"file"
                            | b"https"
                            | b"http"
                            | b"ftp"
                            | b"ftps"
                            | b"ssh"
                            | b"git+ssh"
                            | b"ssh+git"
                    )))
    });
    if raw.is_empty() || raw == b"-" || external {
        return Err(input("invalid remote address"));
    }
    // Only safe verbatim disk paths change. URLs, scp addresses and relative paths stay literal.
    Ok(dunce::simplified(Path::new(address)).as_os_str())
}

fn full_branch(name: &OsStr) -> OsString {
    full_reference("refs/heads/", name)
}

fn full_reference(prefix: &str, name: &OsStr) -> OsString {
    let mut full = OsString::from(prefix);
    full.push(name);
    full
}

pub(super) fn current_branch(
    tree: &Worktree,
    mode: Mode<'_>,
) -> Result<Option<OsString>, GitError> {
    let head = execute(
        &tree.root_path,
        &["symbolic-ref", "--quiet", "HEAD"].map(OsStr::new),
        mode,
        |_| {},
    )?;
    if head.status.code() == Some(1) {
        return Ok(None);
    }
    let bytes = head.checked()?;
    let branch = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| input("invalid symbolic HEAD"))?;
    Ok(branch
        .starts_with(b"refs/heads/")
        .then(|| git_string(branch))
        .transpose()?)
}

pub(super) fn branch_key(branch: &OsStr, suffix: &str) -> OsString {
    let mut key = OsString::from("branch.");
    // current_branch supplies the full name and retains non-UTF-8 Git ref names.
    key.push(
        git_string(&branch.as_encoded_bytes()[b"refs/heads/".len()..]).expect("branch encoding"),
    );
    key.push(suffix);
    key
}

fn validate_ref_name(tree: &Worktree, name: &OsStr, mode: Mode<'_>) -> Result<(), GitError> {
    validate_named_ref(tree, "refs/heads/", name, mode)
}

pub(super) fn validate_named_ref(
    tree: &Worktree,
    namespace: &str,
    name: &OsStr,
    mode: Mode<'_>,
) -> Result<(), GitError> {
    if name.is_empty() || name.as_encoded_bytes().starts_with(b"-") || name == "HEAD" || name == "@"
    {
        return Err(input("invalid reference name"));
    }
    check_ref_format(tree, &full_reference(namespace, name), mode)
}

fn check_ref_format(tree: &Worktree, full_name: &OsStr, mode: Mode<'_>) -> Result<(), GitError> {
    let status = execute(
        &tree.root_path,
        &["check-ref-format".as_ref(), full_name],
        mode,
        |_| {},
    )?;
    if !status.status.success() {
        return Err(input("invalid reference name"));
    }
    Ok(())
}

/// Prepare a single validated no-deref update and let the caller recheck its owner
/// and reference type while Git holds the transaction lock.
pub(super) fn update_ref_checked<T>(
    cwd: &Path,
    update: &[u8],
    verify_locked: impl FnOnce() -> Result<(), T>,
) -> Result<Result<(), T>, GitError> {
    fn wait_for_reply(output: &mut impl Read, expected: &[u8]) -> Result<(), GitError> {
        let mut reply = vec![0; expected.len()];
        output.read_exact(&mut reply)?;
        if reply != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected Git reference transaction response",
            )
            .into());
        }
        Ok(())
    }

    let update = update.strip_suffix(b"\n").unwrap_or(update);
    if update.is_empty() || update.contains(&b'\n') || update.contains(&0) {
        return Err(input("expected one Git reference update"));
    }
    let mode = Mode::OfflineWrite;
    let mut command = git_command(cwd, mode)?;
    prepare_git(
        &mut command,
        &["update-ref", "--stdin"].map(OsStr::new),
        mode,
    );
    let mut errors = tempfile::tempfile()?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?);
    let mut process = Running::spawn(command, false)?;
    let mut input = process.child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(process.child.stdout.take().expect("piped stdout"));
    let mut finished = false;
    let result = (|| {
        input.write_all(b"start\noption no-deref\n")?;
        input.write_all(update)?;
        input.write_all(b"\nprepare\n")?;
        input.flush()?;
        wait_for_reply(&mut output, b"start: ok\n")?;
        wait_for_reply(&mut output, b"prepare: ok\n")?;
        let result = verify_locked();
        let (action, reply): (&[u8], &[u8]) = if result.is_ok() {
            (b"commit\n", b"commit: ok\n")
        } else {
            (b"abort\n", b"abort: ok\n")
        };
        input.write_all(action)?;
        finished = true;
        input.flush()?;
        wait_for_reply(&mut output, reply)?;
        Ok(result)
    })();
    if !finished {
        let _ = input.write_all(b"abort\n");
    }
    drop(input);
    io::copy(&mut output, &mut io::sink())?;
    let status = process.wait()?;
    if !status.success() {
        errors.rewind()?;
        let diagnostic = diagnostics::read(errors, |_| {})?;
        return Err(GitError::Exit { status, diagnostic });
    }
    result
}

/// Reads the exact full reference's object ID without peeling an annotated tag.
pub fn reference_object_id(
    tree: &Worktree,
    full_name: &OsStr,
    mode: Mode<'_>,
) -> Result<String, GitError> {
    if !full_name.as_encoded_bytes().starts_with(b"refs/") {
        return Err(input("expected a full reference name"));
    }
    check_ref_format(tree, full_name, mode)?;
    let format = ObjectFormat::read(&tree.root_path, mode)?;
    let output = execute(
        &tree.root_path,
        &[
            "show-ref".as_ref(),
            "--verify".as_ref(),
            "--hash".as_ref(),
            "--".as_ref(),
            full_name,
        ],
        mode,
        |_| {},
    )?;
    Ok(format.parse_oid_line(&output.checked()?)?)
}

fn fetch_arguments(remote: &OsStr, batch: bool) -> Vec<OsString> {
    let mut args: Vec<_> = ["fetch", "--progress"].map(OsString::from).into();
    if batch {
        args.extend(["--no-all", "--no-recurse-submodules"].map(OsString::from));
    }
    args.extend([OsString::from("--"), remote.to_owned()]);
    args
}

impl RefState {
    pub fn read(tree: &Worktree) -> Result<Self, GitError> {
        let cwd = &tree.root_path;
        let current = tree
            .worktrees()?
            .into_iter()
            .find(|e| e.path == *cwd)
            .ok_or_else(|| io::Error::other("worktree disappeared"))?;
        let records = run(
            cwd,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ]
            .map(OsStr::new),
        )?;
        let mut refs = BTreeMap::new();
        let mut tags = BTreeMap::new();
        for line in records.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
            let split = line
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid ref record"))?;
            let value = git_string(&line[split + 1..])?;
            if let Some(tag) = line[..split].strip_prefix(b"refs/tags/") {
                tags.insert(git_string(tag)?, value);
            } else {
                refs.insert(git_string(&line[..split])?, value);
            }
        }
        let mut remotes = BTreeMap::new();
        for name in run(cwd, &[OsStr::new("remote")])?
            .split(|&b| b == b'\n')
            .filter(|s| !s.is_empty())
        {
            let name = git_string(name)?;
            let fetch = run(
                cwd,
                &["remote".as_ref(), "get-url".as_ref(), "--".as_ref(), &name],
            )?;
            let push = run(
                cwd,
                &[
                    "remote".as_ref(),
                    "get-url".as_ref(),
                    "--push".as_ref(),
                    "--all".as_ref(),
                    "--".as_ref(),
                    &name,
                ],
            )?;
            remotes.insert(name, (fetch, push));
        }
        let conflicts = !run(cwd, &["ls-files", "--unmerged", "-z"].map(OsStr::new))?.is_empty();
        let config = execute(
            cwd,
            &["config", "--null", "--get-regexp", "^remote\\."].map(OsStr::new),
            Mode::Read,
            |_| {},
        )?;
        let remote_config = if config.status.code() == Some(1) {
            Vec::new()
        } else {
            config.checked()?
        };
        Ok(Self {
            tree: tree.clone(),
            current,
            refs,
            tags,
            remotes,
            remote_config,
            conflicts,
        })
    }

    pub fn references(&self) -> impl Iterator<Item = &OsStr> {
        self.refs.keys().map(OsString::as_os_str)
    }

    pub fn tags(&self) -> impl Iterator<Item = &OsStr> {
        self.tags.keys().map(OsString::as_os_str)
    }

    pub fn remotes(&self) -> impl Iterator<Item = &OsStr> {
        self.remotes.keys().map(OsString::as_os_str)
    }

    /// The effective fetch URL. Only expose this to the editable, masked address field.
    pub fn fetch_address(&self, name: &OsStr) -> Option<OsString> {
        git_string(self.remotes.get(name)?.0.strip_suffix(b"\n")?).ok()
    }

    pub fn apply(
        &self,
        action: &RefAction,
        refresh: &RefreshQueue,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<(), WriteError> {
        let snapshot = |mut state: Self| {
            if !matches!(
                action,
                RefAction::CreateTag { .. } | RefAction::DeleteTag(_)
            ) {
                state.tags.clear();
            }
            state
        };
        self.tree.selection(snapshot(self.clone())).write(
            WriteScope::Shared,
            refresh,
            |tree| Self::read(tree).map(snapshot),
            |tree| {
                let args = self.arguments(action)?;
                let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
                execute(&tree.root_path, &args, Mode::Write, progress)?.checked()?;
                Ok(())
            },
        )
    }

    fn arguments(&self, action: &RefAction) -> Result<Vec<OsString>, GitError> {
        let args = |flags: &[&str], values: &[&OsStr]| -> Vec<OsString> {
            flags
                .iter()
                .map(OsString::from)
                .chain(values.iter().map(OsString::from))
                .collect()
        };
        let name = |value: &OsStr, remote: bool| -> Result<(), GitError> {
            validate_ref_name(&self.tree, value, Mode::Read)?;
            if remote && !self.remotes.contains_key(value) {
                return Err(input("unknown remote"));
            }
            Ok(())
        };
        let local = |value: &OsStr| -> Result<(), GitError> {
            name(value, false)?;
            if !self.refs.contains_key(&full_branch(value)) {
                return Err(input("unknown local branch"));
            }
            Ok(())
        };
        Ok(match action {
            RefAction::CreateBranch {
                name: branch,
                start,
            } => {
                name(branch, false)?;
                let start = if start.is_empty() || start == "HEAD" {
                    OsStr::new("HEAD")
                } else if self.refs.contains_key(start) {
                    start.as_os_str()
                } else {
                    return Err(input("unknown starting reference"));
                };
                args(&["branch", "--"], &[branch, start])
            }
            RefAction::SwitchBranch(branch) => {
                local(branch)?;
                args(
                    &["switch", "--no-guess", "--no-overwrite-ignore", "--"],
                    &[branch],
                )
            }
            RefAction::RenameBranch {
                name: old,
                new_name,
            } => {
                if self.current.branch.as_deref() == Some(&full_branch(old)) {
                    name(old, false)?;
                } else {
                    local(old)?;
                }
                name(new_name, false)?;
                args(&["branch", "-m", "--"], &[old, new_name])
            }
            RefAction::DeleteBranch(branch) => {
                local(branch)?;
                args(&["branch", "-d", "--"], &[branch])
            }
            RefAction::CreateTag { name, start } => {
                validate_named_ref(&self.tree, "refs/tags/", name, Mode::Read)?;
                let mut object: OsString = if start.is_empty() || start == "HEAD" {
                    self.current.head.as_deref().map(OsString::from)
                } else if let Some(tag) = start.as_encoded_bytes().strip_prefix(b"refs/tags/") {
                    self.tags.get(&git_string(tag)?).cloned()
                } else if let Some(reference) = self.refs.get(start) {
                    Some(reference.clone())
                } else {
                    oid(start.as_encoded_bytes()).ok().map(OsString::from)
                }
                .ok_or_else(|| input("unknown starting commit or reference"))?;
                object.push("^{commit}");
                // Supply the annotation so Git can honor tag.gpgSign without an editor.
                args(
                    &["tag", "--cleanup=verbatim", "-m"],
                    &[name, OsStr::new("--"), name, &object],
                )
            }
            RefAction::DeleteTag(name) => {
                validate_named_ref(&self.tree, "refs/tags/", name, Mode::Read)?;
                let expected = self.tags.get(name).ok_or_else(|| input("unknown tag"))?;
                let reference = full_reference("refs/tags/", name);
                args(
                    &["update-ref", "--no-deref", "-d", "--"],
                    &[&reference, expected],
                )
            }
            RefAction::AddRemote {
                name: remote,
                address,
            }
            | RefAction::SetRemote {
                name: remote,
                address,
            } => {
                let edit = matches!(action, RefAction::SetRemote { .. });
                name(remote, edit)?;
                let address = git_address(address)?;
                args(
                    &["remote", if edit { "set-url" } else { "add" }, "--"],
                    &[remote, address],
                )
            }
            RefAction::RemoveRemote(remote) | RefAction::Fetch(remote) => {
                name(remote, true)?;
                if matches!(action, RefAction::Fetch(_)) {
                    fetch_arguments(remote, false)
                } else {
                    args(&["remote", "remove", "--"], &[remote])
                }
            }
            RefAction::Pull { remote, branch } | RefAction::Push { remote, branch } => {
                name(remote, true)?;
                name(branch, false)?;
                let current = self
                    .current
                    .branch
                    .as_deref()
                    .ok_or_else(|| input("detached HEAD"))?;
                let other = full_branch(branch);
                if matches!(action, RefAction::Pull { .. }) {
                    args(
                        &["pull", "--progress", "--no-edit", "--"],
                        &[remote, &other],
                    )
                } else {
                    let mut refspec = current.to_owned();
                    refspec.push(":");
                    refspec.push(other);
                    args(
                        &["push", "--no-follow-tags", "--progress", "--"],
                        &[remote, &refspec],
                    )
                }
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BatchAction {
    #[default]
    Fetch,
    Pull,
    Push,
}

pub(crate) enum BatchSkip {
    NoUpstreamRemote,
    InvalidRemote(Option<OsString>),
    UnsupportedUpstream(OsString, UpstreamIssue),
    ConflictingConfig,
    Stale,
    Git(GitError),
}

pub(crate) enum UpstreamIssue {
    Branch,
    NoCommit,
    MultiplePushUrls,
}

pub(crate) struct BatchBranch {
    pub local: OsString,
    pub upstream: OsString,
    pub head: Option<String>,
}

impl From<GitError> for BatchSkip {
    fn from(error: GitError) -> Self {
        Self::Git(error)
    }
}

// Keep credential-bearing configuration private to comparison and discard it after execution.
#[derive(PartialEq, Eq)]
struct BatchTarget {
    branch: OsString,
    merge: Vec<Vec<u8>>,
    remote: OsString,
    address: OsString,
    config: Vec<u8>,
    head: Option<String>,
}

impl BatchTarget {
    fn read(tree: &Worktree, action: BatchAction, mode: Mode<'_>) -> Result<Self, BatchSkip> {
        let Some(branch) = current_branch(tree, mode)? else {
            return Err(BatchSkip::NoUpstreamRemote);
        };
        let cwd = &tree.root_path;
        let config = execute(
            cwd,
            &["config", "--null", "--list", "--includes"].map(OsStr::new),
            mode,
            |_| {},
        )?
        .checked()?;
        let entries: Vec<_> = config
            .split(|&b| b == 0)
            .filter(|r| !r.is_empty())
            .map(|record| {
                let mut fields = record.splitn(2, |&b| b == b'\n');
                (
                    fields.next().unwrap_or_default(),
                    fields.next().unwrap_or_default(),
                    record,
                )
            })
            .collect();
        let remote_key = branch_key(&branch, ".remote");
        let merge_key = branch_key(&branch, ".merge");
        let remote = entries
            .iter()
            .rfind(|(key, _, _)| *key == remote_key.as_encoded_bytes())
            .map(|(_, value, _)| *value)
            .filter(|&value| !value.is_empty() && value != b".");
        let merge: Vec<_> = entries
            .iter()
            .filter(|(key, _, _)| *key == merge_key.as_encoded_bytes())
            .map(|(_, value, _)| value.to_vec())
            .collect();
        let Some(remote) =
            remote.filter(|_| !merge.is_empty() && merge.iter().all(|value| !value.is_empty()))
        else {
            return Err(BatchSkip::NoUpstreamRemote);
        };
        let remote = git_string(remote).map_err(GitError::from)?;
        let invalid = || BatchSkip::InvalidRemote(Some(remote.clone()));
        match validate_ref_name(tree, &remote, mode) {
            Ok(()) => {}
            Err(GitError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput => {
                return Err(BatchSkip::InvalidRemote(None));
            }
            Err(e) => return Err(e.into()),
        }
        let mut group = b"remotes.".to_vec();
        group.extend(remote.as_encoded_bytes().iter().map(u8::to_ascii_lowercase));
        if entries.iter().any(|(key, _, _)| *key == group) {
            return Err(invalid());
        }
        let unsupported = |issue| BatchSkip::UnsupportedUpstream(remote.clone(), issue);
        let head = if action == BatchAction::Fetch {
            None
        } else {
            let [upstream] = merge.as_slice() else {
                return Err(unsupported(UpstreamIssue::Branch));
            };
            if !upstream.starts_with(b"refs/heads/")
                || !execute(
                    cwd,
                    &[
                        "check-ref-format".as_ref(),
                        &git_string(upstream).map_err(GitError::from)?,
                    ],
                    mode,
                    |_| {},
                )?
                .status
                .success()
            {
                return Err(unsupported(UpstreamIssue::Branch));
            }
            let output = execute(
                cwd,
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"].map(OsStr::new),
                mode,
                |_| {},
            )?;
            if output.status.code() == Some(1) {
                if action == BatchAction::Push {
                    return Err(unsupported(UpstreamIssue::NoCommit));
                }
                None
            } else {
                Some(oid(output.checked()?.trim_ascii_end()).map_err(GitError::from)?)
            }
        };
        let mut address_args = vec![OsStr::new("remote"), OsStr::new("get-url")];
        if action == BatchAction::Push {
            address_args.extend(["--push", "--all"].map(OsStr::new));
        }
        address_args.extend([OsStr::new("--"), &remote]);
        let address = execute(cwd, &address_args, mode, |_| {})?;
        if address.status.code() == Some(2) {
            return Err(invalid());
        }
        let address = address.checked()?;
        let address = address
            .strip_suffix(b"\n")
            .filter(|value| !value.is_empty())
            .ok_or_else(invalid)?;
        if action == BatchAction::Push && address.contains(&b'\n') {
            return Err(unsupported(UpstreamIssue::MultiplePushUrls));
        }
        let mut address = git_string(address).map_err(GitError::from)?;
        let path = Path::new(&address);
        let scp_or_url = address
            .as_encoded_bytes()
            .split(|&b| b == b'/')
            .next()
            .is_some_and(|prefix| prefix.contains(&b':'));
        if path.is_relative() && !scp_or_url {
            let absolute = cwd.join(path);
            address = absolute.canonicalize().unwrap_or(absolute).into_os_string();
        }
        // Branches may track different refs at the same remote. They are checked individually.
        let config = entries
            .into_iter()
            .filter(|(key, _, _)| !key.starts_with(b"branch.") && *key != b"core.worktree")
            .flat_map(|(_, _, record)| record.iter().copied().chain([0]))
            .collect();
        Ok(Self {
            branch,
            merge,
            remote,
            address,
            config,
            head,
        })
    }

    fn same_remote_config(&self, other: &Self) -> bool {
        self.remote == other.remote && self.address == other.address && self.config == other.config
    }

    fn preview(&self) -> Result<BatchBranch, GitError> {
        Ok(BatchBranch {
            local: self.branch.clone(),
            upstream: git_string(&self.merge[0])?,
            head: self.head.clone(),
        })
    }

    fn arguments(&self, action: BatchAction) -> Result<Vec<OsString>, GitError> {
        if action == BatchAction::Fetch {
            return Ok(fetch_arguments(&self.remote, true));
        }
        let upstream = git_string(&self.merge[0])?;
        let (flags, target) = match action {
            BatchAction::Fetch => unreachable!(),
            BatchAction::Pull => (
                &[
                    "pull",
                    "--progress",
                    "--ff-only",
                    "--no-rebase",
                    "--no-autostash",
                    "--no-recurse-submodules",
                    "--",
                ][..],
                upstream,
            ),
            BatchAction::Push => {
                let mut refspec =
                    OsString::from(self.head.as_deref().expect("confirmed source commit"));
                refspec.push(":");
                refspec.push(&upstream);
                (
                    &[
                        "push",
                        "--progress",
                        "--no-mirror",
                        "--no-force",
                        "--no-follow-tags",
                        "--recurse-submodules=no",
                        "--",
                    ][..],
                    refspec,
                )
            }
        };
        let mut args: Vec<_> = flags.iter().map(OsString::from).collect();
        if action == BatchAction::Push {
            // Git applies a configured mirror flag even with --no-mirror.
            let mut setting = OsString::from("remote.");
            setting.push(&self.remote);
            setting.push(".mirror=false");
            args.splice(..0, [OsString::from("-c"), setting]);
        }
        args.extend([self.remote.clone(), target]);
        Ok(args)
    }
}

pub(crate) struct BatchGroup {
    pub trees: Vec<Worktree>,
    pub remote: Option<OsString>,
    pub target: Option<crate::git::credentials::CredentialTarget>,
    pub branch: Option<BatchBranch>,
    pub job: Result<BatchJob, BatchSkip>,
}

pub(crate) struct BatchJob {
    action: BatchAction,
    trees: Vec<Worktree>,
    targets: Vec<BatchTarget>,
}

impl BatchJob {
    pub fn plan(action: BatchAction, trees: Vec<Worktree>, cancel: &AtomicBool) -> Vec<BatchGroup> {
        let mut ready: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut groups = Vec::new();
        for tree in trees {
            let target = match Worktree::discover(&tree.root_path) {
                Ok(current) if current == tree => {
                    BatchTarget::read(&tree, action, Mode::BackgroundRead(cancel))
                }
                Ok(_) => Err(BatchSkip::Stale),
                Err(e) => Err(BatchSkip::Git(e)),
            };
            match target {
                Ok(target) => ready
                    .entry((
                        tree.common_git_dir.clone(),
                        target.remote.clone(),
                        (action != BatchAction::Fetch).then(|| tree.root_path.clone()),
                    ))
                    .or_default()
                    .push((tree, target)),
                Err(reason) => {
                    let remote = match &reason {
                        BatchSkip::InvalidRemote(remote) => remote.clone(),
                        BatchSkip::UnsupportedUpstream(remote, _) => Some(remote.clone()),
                        _ => None,
                    };
                    groups.push(BatchGroup {
                        trees: vec![tree],
                        remote,
                        target: None,
                        branch: None,
                        job: Err(reason),
                    });
                }
            }
        }
        for ((_, remote, _), candidates) in ready {
            let (trees, targets): (Vec<_>, Vec<_>) = candidates.into_iter().unzip();
            let conflict = targets
                .iter()
                .skip(1)
                .any(|target| !target.same_remote_config(&targets[0]));
            let branch = if action == BatchAction::Fetch {
                Ok(None)
            } else {
                targets[0].preview().map(Some)
            };
            let credential_target = crate::git::credentials::CredentialTarget::parse(
                &targets[0].address.to_string_lossy(),
            );
            let (branch, job) = match branch {
                _ if conflict => (None, Err(BatchSkip::ConflictingConfig)),
                Err(e) => (None, Err(e.into())),
                Ok(branch) => (
                    branch,
                    Ok(Self {
                        action,
                        trees: trees.clone(),
                        targets,
                    }),
                ),
            };
            groups.push(BatchGroup {
                trees,
                remote: Some(remote),
                target: credential_target,
                branch,
                job,
            });
        }
        groups.sort_by(|a, b| a.trees[0].root_path.cmp(&b.trees[0].root_path));
        groups
    }

    pub fn apply(
        self,
        refresh: &RefreshQueue,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<(), WriteError> {
        let args = self.targets[0].arguments(self.action)?;
        self.trees[0].selection(Some(self.targets)).write(
            WriteScope::Shared,
            refresh,
            |_| {
                let mut confirmed = Vec::with_capacity(self.trees.len());
                for tree in &self.trees {
                    if Worktree::discover(&tree.root_path)? != *tree {
                        return Ok(None);
                    }
                    match BatchTarget::read(tree, self.action, Mode::Read) {
                        Ok(target) => confirmed.push(target),
                        Err(BatchSkip::Git(e)) => return Err(e),
                        Err(_) => return Ok(None),
                    }
                }
                Ok(Some(confirmed))
            },
            |tree| {
                let args: Vec<_> = args.iter().map(OsString::as_os_str).collect();
                execute(&tree.root_path, &args, Mode::Write, progress)?.checked()?;
                Ok(())
            },
        )
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use crate::git::history::{resolve_commit, resolve_object};
    use crate::git::support::GitFixture;

    #[test]
    fn reference_object_id_pins_tags_and_peels_only_on_request() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        fixture.git(root, ["tag", "-a", "inner", "-m", "Inner"]);
        fixture.git(root, ["tag", "-a", "outer", "inner", "-m", "Outer"]);
        let tree = Worktree::discover(root).unwrap();
        let tag = OsStr::new("refs/tags/outer");
        let expected = fixture.git(root, ["rev-parse", "refs/tags/outer"]);
        let id = reference_object_id(&tree, tag, Mode::Read).unwrap();
        assert_eq!(id.as_bytes(), expected.strip_suffix(b"\n").unwrap());
        assert_eq!(resolve_object(root, tag, Mode::Read).unwrap(), id);
        let commit = resolve_commit(root, OsStr::new("HEAD"), Mode::Read).unwrap();
        assert_ne!(id, commit);
        fixture.git(root, ["update-ref", "refs/tags/outer", &commit]);
        assert_eq!(reference_object_id(&tree, tag, Mode::Read).unwrap(), commit);
        assert_eq!(
            resolve_commit(root, OsStr::new(&id), Mode::Read).unwrap(),
            commit
        );

        let tree_id = resolve_object(root, OsStr::new("HEAD^{tree}"), Mode::Read).unwrap();
        fixture.git(root, ["tag", "tree-tag", &tree_id]);
        let tree_tag = OsStr::new("refs/tags/tree-tag");
        assert_eq!(
            reference_object_id(&tree, tree_tag, Mode::Read).unwrap(),
            tree_id
        );
        assert!(resolve_commit(root, tree_tag, Mode::Read).is_err());
        assert!(resolve_object(root, OsStr::new(&"0".repeat(40)), Mode::Read).is_err());
        for invalid in ["outer", "refs/tags/out", "refs/tags/outer^{commit}"] {
            assert!(reference_object_id(&tree, OsStr::new(invalid), Mode::Read).is_err());
        }

        let cancel = AtomicBool::new(true);
        let mode = Mode::BackgroundRead(&cancel);
        assert!(matches!(
            reference_object_id(&tree, tag, mode),
            Err(GitError::Cancelled)
        ));
        assert!(matches!(
            resolve_commit(root, tag, mode),
            Err(GitError::Cancelled)
        ));
    }

    #[test]
    fn reference_object_id_checks_sha256_repository_format() {
        let fixture = GitFixture::new();
        let root = fixture.root().join("sha256");
        std::fs::create_dir(&root).unwrap();
        fixture.git(
            &root,
            [
                "init",
                "--template=",
                "--object-format=sha256",
                "-b",
                "main",
            ],
        );
        fixture.git(&root, ["config", "user.name", "Patchfolio"]);
        fixture.git(&root, ["config", "user.email", "fixture@example.invalid"]);
        fixture.git(&root, ["commit", "--allow-empty", "-m", "Initial"]);
        let tree = Worktree::discover(&root).unwrap();
        let branch = OsStr::new("refs/heads/main");
        let id = reference_object_id(&tree, branch, Mode::Read).unwrap();
        assert_eq!(id.len(), 64);
        assert_eq!(resolve_commit(&root, branch, Mode::Read).unwrap(), id);
        let format = ObjectFormat::read(&root, Mode::Read).unwrap();
        assert_eq!(format, ObjectFormat::Sha256);
        assert_eq!(format.parse_oid(id.as_bytes()).unwrap(), id);
        assert!(format.parse_oid(&id.as_bytes()[..40]).is_err());
        assert!(ObjectFormat::Sha1.parse_oid(id.as_bytes()).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn reference_object_id_keeps_native_names() {
        use std::os::unix::ffi::OsStrExt;

        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let name = OsStr::from_bytes(b"refs/tags/native-\xff");
        let head = fixture.git(root, ["rev-parse", "HEAD"]);
        let head = head.strip_suffix(b"\n").unwrap();
        let tree = Worktree::discover(root).unwrap();
        // APFS rejects non-UTF-8 filenames, but Git can read these names from packed refs.
        std::fs::write(
            tree.common_git_dir.join("packed-refs"),
            [head, b" ", name.as_bytes(), b"\n"].concat(),
        )
        .unwrap();
        let id = reference_object_id(&tree, name, Mode::Read).unwrap();
        assert_eq!(id.as_bytes(), head);
        assert_eq!(resolve_commit(root, name, Mode::Read).unwrap(), id);
        assert_eq!(resolve_object(root, name, Mode::Read).unwrap(), id);
    }

    #[test]
    fn combines_linked_targets_fetches_missing_refs_and_checks_a_fresh_queue_item() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let bare = fixture.root().join("upstream.git");
        fixture.git(
            root,
            [
                "clone".as_ref(),
                "--bare".as_ref(),
                root.as_os_str(),
                bare.as_os_str(),
            ],
        );
        for remote in ["origin", "second"] {
            fixture.git(
                root,
                [
                    "remote".as_ref(),
                    "add".as_ref(),
                    remote.as_ref(),
                    bare.as_os_str(),
                ],
            );
        }
        fixture.git(root, ["remote", "add", "broken", "missing-third.git"]);
        fixture.git(root, ["config", "fetch.all", "true"]);
        let linked = fixture.add_worktree("linked");
        fixture.git(&linked, ["switch", "-c", "linked"]);
        let second = fixture.add_worktree("second");
        fixture.git(&second, ["switch", "-c", "second"]);
        let detached = fixture.add_worktree("detached");
        for (branch, remote) in [
            ("main", "origin"),
            ("linked", "origin"),
            ("second", "second"),
        ] {
            fixture.git(root, ["config", &format!("branch.{branch}.remote"), remote]);
            fixture.git(
                root,
                [
                    "config",
                    &format!("branch.{branch}.merge"),
                    "refs/heads/main",
                ],
            );
        }
        let trees: Vec<_> = [&linked, root, &second, &detached]
            .into_iter()
            .map(|p| Worktree::discover(p).unwrap())
            .collect();
        let cancel = AtomicBool::default();
        let groups = BatchJob::plan(BatchAction::Fetch, trees, &cancel);
        assert_eq!(groups.len(), 3);
        assert!(
            groups
                .iter()
                .any(|group| matches!(group.job, Err(BatchSkip::NoUpstreamRemote)))
        );
        assert_eq!(
            groups
                .iter()
                .find(|g| g.remote.as_deref() == Some("origin".as_ref()))
                .unwrap()
                .trees
                .len(),
            2
        );
        let (refresh, _) = RefreshQueue::channel();
        for group in groups {
            if let Ok(job) = group.job {
                job.apply(&refresh, |_| {}).unwrap();
            }
        }
        for name in ["refs/remotes/origin/main", "refs/remotes/second/main"] {
            assert_eq!(
                fixture.git(root, ["rev-parse", name]),
                fixture.git(root, ["rev-parse", "HEAD"])
            );
        }
        assert!(
            fixture
                .git(root, ["for-each-ref", "refs/remotes/broken"])
                .is_empty()
        );
    }

    #[test]
    fn checks_linked_effective_config_again_after_confirmation() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let linked = fixture.add_worktree("linked");
        fixture.git(&linked, ["switch", "-c", "linked"]);
        fixture.git(root, ["config", "extensions.worktreeConfig", "true"]);
        fixture.git(root, ["remote", "add", "origin", "/missing.git"]);
        for branch in ["main", "linked"] {
            fixture.git(
                root,
                ["config", &format!("branch.{branch}.remote"), "origin"],
            );
            fixture.git(
                root,
                [
                    "config",
                    &format!("branch.{branch}.merge"),
                    "refs/heads/main",
                ],
            );
        }
        let trees: Vec<_> = [root, &linked]
            .into_iter()
            .map(|p| Worktree::discover(p).unwrap())
            .collect();
        let cancel = AtomicBool::default();
        let mut plan = BatchJob::plan(BatchAction::Fetch, trees.clone(), &cancel);
        assert_eq!(plan.len(), 1);
        let job = plan
            .pop()
            .unwrap()
            .job
            .ok()
            .expect("matching fetch configuration");
        fixture.git(
            &linked,
            ["config", "--worktree", "remote.origin.prune", "true"],
        );
        let (queue, _) = RefreshQueue::channel();
        assert!(matches!(job.apply(&queue, |_| {}), Err(WriteError::Stale)));
        let conflict = BatchJob::plan(BatchAction::Fetch, trees, &cancel);
        assert_eq!(conflict.len(), 1);
        assert!(matches!(conflict[0].job, Err(BatchSkip::ConflictingConfig)));
    }

    #[test]
    fn batch_pull_fast_forwards_each_linked_worktree_and_preserves_diverged_head() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let linked = fixture.add_worktree("linked");
        fixture.git(&linked, ["switch", "-c", "linked"]);
        let bare = fixture.root().join("pull-upstream.git");
        fixture.git(
            root,
            [
                "clone".as_ref(),
                "--bare".as_ref(),
                root.as_os_str(),
                bare.as_os_str(),
            ],
        );
        let other = fixture.root().join("source");
        fixture.git(
            root,
            ["clone".as_ref(), bare.as_os_str(), other.as_os_str()],
        );
        fixture.git(
            &other,
            [
                "-c",
                "user.name=Patchfolio",
                "-c",
                "user.email=qa@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "upstream",
            ],
        );
        fixture.git(&other, ["push", "origin", "main"]);
        fixture.git(
            root,
            [
                "remote".as_ref(),
                "add".as_ref(),
                "origin".as_ref(),
                bare.as_os_str(),
            ],
        );
        for branch in ["main", "linked"] {
            fixture.git(
                root,
                ["config", &format!("branch.{branch}.remote"), "origin"],
            );
            fixture.git(
                root,
                [
                    "config",
                    &format!("branch.{branch}.merge"),
                    "refs/heads/main",
                ],
            );
        }
        fixture.git(root, ["config", "pull.rebase", "true"]);
        fixture.git(&linked, ["commit", "--allow-empty", "-m", "diverged"]);
        let local_before = fixture.git(&linked, ["rev-parse", "HEAD"]);
        let trees = [root, &linked]
            .map(|path| Worktree::discover(path).unwrap())
            .to_vec();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let planned = BatchJob::plan(BatchAction::Pull, trees, &cancel);
        assert_eq!(planned.len(), 2);
        for group in planned {
            let linked_target = group.trees[0].root_path == linked.canonicalize().unwrap();
            let result = group
                .job
                .ok()
                .expect("valid upstream")
                .apply(&queue, |_| {});
            if linked_target {
                assert!(matches!(result, Err(WriteError::Git(_))));
                assert_eq!(fixture.git(&linked, ["rev-parse", "HEAD"]), local_before);
            } else {
                result.unwrap();
                assert_eq!(
                    fixture.git(root, ["rev-parse", "HEAD"]),
                    fixture.git(&other, ["rev-parse", "HEAD"])
                );
            }
        }
    }

    #[test]
    fn batch_push_confirms_the_commit_and_updates_only_the_explicit_branch() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let bare = fixture.root().join("push-upstream.git");
        fixture.git(
            root,
            [
                "clone".as_ref(),
                "--bare".as_ref(),
                root.as_os_str(),
                bare.as_os_str(),
            ],
        );
        fixture.git(
            root,
            [
                "remote".as_ref(),
                "add".as_ref(),
                "origin".as_ref(),
                bare.as_os_str(),
            ],
        );
        for (key, value) in [
            ("branch.main.remote", "origin"),
            ("branch.main.merge", "refs/heads/publish"),
            ("remote.origin.mirror", "true"),
            ("push.followTags", "true"),
        ] {
            fixture.git(root, ["config", key, value]);
        }
        let tree = Worktree::discover(root).unwrap();
        let cancel = AtomicBool::default();
        let plan = || {
            BatchJob::plan(BatchAction::Push, vec![tree.clone()], &cancel)
                .pop()
                .unwrap()
        };
        let initial = fixture.git(root, ["rev-parse", "HEAD"]);
        let prior = plan().job.ok().expect("first preview");
        fixture.git(root, ["commit", "--allow-empty", "-m", "new commit"]);
        fixture.git(root, ["branch", "unrelated"]);
        fixture.git(root, ["tag", "-a", "not-for-push", "-m", "local only"]);
        let (queue, _) = RefreshQueue::channel();
        assert!(matches!(
            prior.apply(&queue, |_| {}),
            Err(WriteError::Stale)
        ));
        assert!(
            fixture
                .git(&bare, ["for-each-ref", "refs/heads/publish"])
                .is_empty()
        );
        let current = plan();
        assert_eq!(
            current.branch.as_ref().unwrap().upstream,
            "refs/heads/publish"
        );
        current
            .job
            .ok()
            .expect("renewed preview")
            .apply(&queue, |_| {})
            .unwrap();
        assert_eq!(
            fixture.git(&bare, ["rev-parse", "refs/heads/main"]),
            initial
        );
        assert_eq!(
            fixture.git(&bare, ["rev-parse", "refs/heads/publish"]),
            fixture.git(root, ["rev-parse", "HEAD"])
        );
        assert!(
            fixture
                .git(&bare, ["for-each-ref", "refs/heads/unrelated", "refs/tags"])
                .is_empty()
        );
        for _ in 0..2 {
            fixture.git(
                root,
                [
                    "config".as_ref(),
                    "--add".as_ref(),
                    "remote.origin.pushurl".as_ref(),
                    bare.as_os_str(),
                ],
            );
        }
        assert!(matches!(
            plan().job,
            Err(BatchSkip::UnsupportedUpstream(
                _,
                UpstreamIssue::MultiplePushUrls
            ))
        ));
    }
}
