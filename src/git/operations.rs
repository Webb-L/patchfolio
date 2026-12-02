//! History operations use Git's sequencer and bind confirmation to a worktree snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, atomic::AtomicBool};

use super::history::{log_args, oid};
use super::repository::{
    MutationSelection, RefreshQueue, Worktree, WriteError, WriteScope, git_string,
};
use super::{GitError, Mode, Progress, git_command, invoke, pipe, run};

mod bisect;
mod conflicts;
pub use bisect::{BisectAction, BisectOrigin, BisectPhase, BisectSession, PreparedBisect};
pub use conflicts::{Conflict, ConflictFile, ConflictReview, MergeResult};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictStage {
    Base,
    /// Git's stage 2. During a rebase this is the history being replayed onto.
    Current,
    /// Git's stage 3. During a rebase this is the commit being replayed.
    Incoming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictMode {
    File { executable: bool },
    Symlink,
    Gitlink,
}

impl ConflictMode {
    fn index_mode(self) -> &'static str {
        match self {
            Self::File { executable: false } => "100644",
            Self::File { executable: true } => "100755",
            Self::Symlink => "120000",
            Self::Gitlink => "160000",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexStage {
    pub object_id: String,
    pub mode: ConflictMode,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IndexStages([Option<IndexStage>; 3]);

impl IndexStages {
    pub fn get(&self, stage: ConflictStage) -> Option<&IndexStage> {
        self.0[stage as usize].as_ref()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationRequest {
    Merge(OsString),
    Rebase(OsString),
    InteractiveRebase(OsString),
    CherryPick {
        commit: OsString,
        mainline: Option<NonZeroU32>,
    },
    Revert {
        commit: OsString,
        mainline: Option<NonZeroU32>,
    },
    Reset {
        target: OsString,
        mode: ResetMode,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebaseAction {
    Pick,
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl RebaseAction {
    fn command(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Edit => "edit",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebaseStep {
    pub commit: String,
    pub subject: String,
    pub action: RebaseAction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationKind {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    ApplyMailbox,
    Bisect,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    Continue,
    Abort,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OperationProgress {
    pub current: usize,
    pub total: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation {
    pub kind: OperationKind,
    pub progress: Option<OperationProgress>,
    pub conflicts: usize,
}

impl Operation {
    pub fn can_continue(self) -> bool {
        self.can_abort() && self.conflicts == 0
    }

    pub fn can_abort(self) -> bool {
        !matches!(self.kind, OperationKind::Bisect | OperationKind::Unknown)
    }
}

/// Inspect the fixed target and rebase steps before asking for confirmation.
pub struct PreparedOperation {
    selection: MutationSelection<Snapshot>,
    args: Vec<OsString>,
    target: Option<String>,
    steps: Option<Vec<RebaseStep>>,
    worktree_write: Option<WorktreeWrite>,
}

enum WorktreeWrite {
    Checkout,
    Replay(String),
    Patch {
        mainline: Option<NonZeroU32>,
        reverse: bool,
    },
}

impl PreparedOperation {
    pub(crate) fn origin(&self) -> (Option<OsString>, Option<&str>) {
        let snapshot = self.selection.snapshot();
        let branch = snapshot
            .status_header(b"# branch.head ")
            .filter(|&branch| branch != b"(detached)")
            .and_then(|branch| git_string(branch).ok());
        let head = snapshot
            .status_header(b"# branch.oid ")
            .filter(|&head| head != b"(initial)")
            .and_then(|head| std::str::from_utf8(head).ok());
        (branch, head)
    }

    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    pub fn rebase_steps(&self) -> Option<&[RebaseStep]> {
        self.steps.as_deref()
    }

    pub fn set_rebase_steps(&mut self, steps: Vec<RebaseStep>) -> Result<(), GitError> {
        let Some(current) = &mut self.steps else {
            return Err(input("expected an interactive rebase"));
        };
        let commits = |steps: &[RebaseStep]| {
            steps
                .iter()
                .map(|s| s.commit.clone())
                .collect::<BTreeSet<_>>()
        };
        if steps.len() != current.len() || commits(&steps) != commits(current) {
            return Err(input(
                "the rebase plan must include each selected commit once",
            ));
        }
        let mut predecessor = false;
        for step in &steps {
            match step.action {
                RebaseAction::Squash | RebaseAction::Fixup if !predecessor => {
                    return Err(input("squash or fixup requires a preceding commit"));
                }
                RebaseAction::Drop => (),
                _ => predecessor = true,
            }
        }
        *current = steps;
        Ok(())
    }

    /// Blocking. A Git failure can leave a recoverable operation; the refresh queue still fires.
    pub fn execute(
        &self,
        refresh: &RefreshQueue,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<Option<Operation>, WriteError> {
        self.selection
            .write(WriteScope::Shared, refresh, Snapshot::read, |tree| {
                if let (Some(target), Some(write)) = (&self.target, &self.worktree_write) {
                    protect_untracked(tree, target, write)?;
                }
                let mut command = git_command(&tree.root_path, Mode::Write)?;
                // Git can use the message already prepared by its sequencer with piped stdin.
                command.env("GIT_EDITOR", ":");
                let _todo = if let Some(steps) = &self.steps {
                    let mut todo = tempfile::NamedTempFile::new()?;
                    if steps.is_empty() {
                        writeln!(todo, "noop")?;
                    }
                    for step in steps {
                        writeln!(todo, "{} {}", step.action.command(), step.commit)?;
                    }
                    // Pass paths as shell parameters and environment data, never as shell source.
                    command
                        .env("PATCHFOLIO_REBASE_TODO", dunce::simplified(todo.path()))
                        .env(
                            "GIT_SEQUENCE_EDITOR",
                            r#"f() { cat -- "$PATCHFOLIO_REBASE_TODO" > "$1"; }; f"#,
                        );
                    Some(todo)
                } else {
                    None
                };
                let args = self
                    .args
                    .iter()
                    .map(OsString::as_os_str)
                    .collect::<Vec<_>>();
                invoke(command, &args, Mode::Write, progress)?.checked()?;
                tree.operation()
            })
    }
}

impl Worktree {
    /// Read the unmerged entries in this worktree's index, including conflicts without a sequencer.
    pub fn conflicts(&self, cancel: &AtomicBool) -> Result<Vec<Conflict>, GitError> {
        let stages = read_index_stages(self, None, Mode::BackgroundRead(cancel))?;
        let tree = Arc::new(self.clone());
        Ok(stages
            .into_iter()
            .map(|(path, stages)| Conflict {
                tree: tree.clone(),
                path,
                stages,
            })
            .collect())
    }

    pub fn operation(&self) -> Result<Option<Operation>, GitError> {
        let state = pending(self)?;
        let index = git(self, &["ls-files", "--unmerged", "-z"])?;
        let conflicts = conflict_count(&index);
        if state.is_none() && conflicts == 0 && bisect::active(self)? {
            return Ok(Some(Operation {
                kind: OperationKind::Bisect,
                progress: None,
                conflicts,
            }));
        }
        operation(self, state, conflicts)
    }

    pub fn prepare_operation(
        &self,
        request: OperationRequest,
    ) -> Result<PreparedOperation, GitError> {
        let snapshot = Snapshot::read(self)?;
        if snapshot.pending.is_some() || snapshot.bisect || conflict_count(&snapshot.index) != 0 {
            return Err(input("finish or abort the current Git operation first"));
        }
        let (flags, target, mainline): (&[_], _, _) = match &request {
            OperationRequest::Merge(target) => (
                &[
                    "merge",
                    "--no-edit",
                    "--no-autostash",
                    "--no-overwrite-ignore",
                    "--progress",
                ],
                target,
                None,
            ),
            OperationRequest::Rebase(target) => (
                &["rebase", "--no-autostash", "--no-update-refs"],
                target,
                None,
            ),
            OperationRequest::InteractiveRebase(target) => (
                &[
                    "rebase",
                    "--interactive",
                    "--no-autostash",
                    "--no-update-refs",
                    "--no-rebase-merges",
                    "--no-autosquash",
                    "--reapply-cherry-picks",
                ],
                target,
                None,
            ),
            OperationRequest::CherryPick { commit, mainline } => {
                (&["cherry-pick"], commit, *mainline)
            }
            OperationRequest::Revert { commit, mainline } => {
                (&["revert", "--no-edit"], commit, *mainline)
            }
            OperationRequest::Reset { target, mode } => {
                let flags: &[_] = match mode {
                    ResetMode::Soft => &["reset", "--soft"],
                    ResetMode::Mixed => &["reset", "--mixed"],
                    ResetMode::Hard => &["reset", "--hard"],
                };
                (flags, target, None)
            }
        };
        let target = resolve_commit(self, target)?;
        let (worktree_write, steps) = match &request {
            OperationRequest::Merge(_)
            | OperationRequest::Reset {
                mode: ResetMode::Hard,
                ..
            } => (Some(WorktreeWrite::Checkout), None),
            OperationRequest::Rebase(_) | OperationRequest::InteractiveRebase(_) => {
                let head = snapshot
                    .head()?
                    .ok_or_else(|| input("rebase requires an existing HEAD commit"))?;
                let steps = matches!(request, OperationRequest::InteractiveRebase(_))
                    .then(|| rebase_steps(self, &target, &head))
                    .transpose()?;
                (Some(WorktreeWrite::Replay(head)), steps)
            }
            OperationRequest::CherryPick { .. } | OperationRequest::Revert { .. } => (
                Some(WorktreeWrite::Patch {
                    mainline,
                    reverse: matches!(request, OperationRequest::Revert { .. }),
                }),
                None,
            ),
            OperationRequest::Reset { .. } => (None, None),
        };
        if let Some(write) = &worktree_write {
            protect_untracked(self, &target, write)?;
        }
        let mut args = mutation_args(flags);
        if let Some(parent) = mainline {
            args.extend([OsString::from("--mainline"), parent.to_string().into()]);
        }
        args.push(target.clone().into());
        if matches!(request, OperationRequest::Reset { .. }) {
            args.push("--".into());
        }
        Ok(PreparedOperation {
            selection: self.selection(snapshot),
            args,
            target: Some(target),
            steps,
            worktree_write,
        })
    }

    pub fn prepare_recovery(&self, action: RecoveryAction) -> Result<PreparedOperation, GitError> {
        let snapshot = Snapshot::read(self)?;
        let command = match snapshot.pending {
            Some(Pending::Merge) => "merge",
            Some(Pending::RebaseMerge | Pending::RebaseApply) => "rebase",
            Some(Pending::CherryPick) => "cherry-pick",
            Some(Pending::Revert) => "revert",
            Some(Pending::Mailbox) => "am",
            _ => return Err(input("no supported Git operation to recover")),
        };
        let flag = match action {
            RecoveryAction::Continue if conflict_count(&snapshot.index) != 0 => {
                return Err(input("resolve and stage each conflict before continuing"));
            }
            RecoveryAction::Continue => "--continue",
            RecoveryAction::Abort => "--abort",
        };
        let target = match action {
            RecoveryAction::Continue => None,
            RecoveryAction::Abort => {
                let previous = match snapshot.pending {
                    Some(Pending::RebaseMerge | Pending::RebaseApply) => snapshot
                        .recovery
                        .get("orig-head")
                        .or_else(|| snapshot.recovery.get("head")),
                    Some(Pending::CherryPick | Pending::Revert) => {
                        snapshot.recovery.get("sequencer/head")
                    }
                    Some(Pending::Mailbox) => snapshot.recovery.get("ORIG_HEAD"),
                    _ => None,
                };
                let target = match previous {
                    Some(bytes) => Some(oid(bytes.trim_ascii())?),
                    None => snapshot.head()?,
                };
                if let Some(id) = &target {
                    protect_untracked(self, id, &WorktreeWrite::Checkout)?;
                }
                target
            }
        };
        Ok(PreparedOperation {
            selection: self.selection(snapshot),
            args: mutation_args(&[command, flag]),
            worktree_write: target.as_ref().map(|_| WorktreeWrite::Checkout),
            target,
            steps: None,
        })
    }
}

fn mutation_args(args: &[&str]) -> Vec<OsString> {
    // A selection owns one worktree. Submodule worktrees have their own Git state.
    ["--no-literal-pathspecs", "-c", "submodule.recurse=false"]
        .into_iter()
        .chain(args.iter().copied())
        .map(OsString::from)
        .collect()
}

fn rebase_steps(tree: &Worktree, target: &str, head: &str) -> Result<Vec<RebaseStep>, GitError> {
    let range = format!("{target}..{head}");
    let mut args = log_args("log", "--format=%H%x00%s");
    args.extend(["--reverse", "--topo-order", "--no-merges", &range, "--"].map(OsStr::new));
    let output = run(&tree.root_path, &args)?;
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields = output
        .strip_suffix(b"\0")
        .ok_or_else(|| input("unterminated rebase log"))?
        .split(|&b| b == 0);
    let mut steps = Vec::new();
    while let Some(commit) = fields.next() {
        let subject = fields
            .next()
            .ok_or_else(|| input("missing rebase commit subject"))?;
        steps.push(RebaseStep {
            commit: oid(commit)?,
            subject: String::from_utf8_lossy(subject).into_owned(),
            action: RebaseAction::Pick,
        });
    }
    Ok(steps)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Pending {
    Merge,
    RebaseMerge,
    RebaseApply,
    Mailbox,
    CherryPick,
    Revert,
    Unknown,
}

impl Pending {
    fn kind(self) -> OperationKind {
        match self {
            Self::Merge => OperationKind::Merge,
            Self::RebaseMerge | Self::RebaseApply => OperationKind::Rebase,
            Self::Mailbox => OperationKind::ApplyMailbox,
            Self::CherryPick => OperationKind::CherryPick,
            Self::Revert => OperationKind::Revert,
            Self::Unknown => OperationKind::Unknown,
        }
    }
}

pub(super) fn operation_in_progress(tree: &Worktree) -> Result<bool, GitError> {
    Ok(pending(tree)?.is_some() || bisect::active(tree)?)
}

fn pending(tree: &Worktree) -> Result<Option<Pending>, GitError> {
    // These markers belong to the per-worktree Git directory, including linked worktrees.
    let has = |name| tree.git_dir.join(name).try_exists();
    if has("rebase-merge")? {
        return Ok(Some(Pending::RebaseMerge));
    }
    if has("rebase-apply")? {
        return Ok(Some(if has("rebase-apply/rebasing")? {
            Pending::RebaseApply
        } else if has("rebase-apply/applying")? {
            Pending::Mailbox
        } else {
            Pending::Unknown
        }));
    }
    if has("MERGE_HEAD")? {
        return Ok(Some(Pending::Merge));
    }
    for (marker, phase) in [
        ("CHERRY_PICK_HEAD", Pending::CherryPick),
        ("REVERT_HEAD", Pending::Revert),
    ] {
        if operation_ref(tree, marker)?.is_some() {
            return Ok(Some(phase));
        }
    }
    if has("sequencer")? {
        let todo = read_optional(&tree.git_dir.join("sequencer/todo"))?.unwrap_or_default();
        let first = todo
            .split(|&b| b == b'\n')
            .map(|line| line.trim_ascii_start())
            .find(|line| !line.is_empty() && !line.starts_with(b"#"))
            .unwrap_or_default();
        return Ok(Some(if first.starts_with(b"pick ") {
            Pending::CherryPick
        } else if first.starts_with(b"revert ") {
            Pending::Revert
        } else {
            Pending::Unknown
        }));
    }
    Ok(None)
}

fn operation(
    tree: &Worktree,
    state: Option<Pending>,
    conflicts: usize,
) -> Result<Option<Operation>, GitError> {
    if state.is_none() && conflicts == 0 {
        return Ok(None);
    }
    let progress = match state {
        Some(Pending::RebaseMerge) => {
            progress_at(&tree.git_path("rebase-merge")?, "msgnum", "end")?
        }
        Some(Pending::RebaseApply | Pending::Mailbox) => {
            progress_at(&tree.git_path("rebase-apply")?, "next", "last")?
        }
        _ => None,
    };
    Ok(Some(Operation {
        kind: state.map_or(OperationKind::Unknown, Pending::kind),
        progress,
        conflicts,
    }))
}

fn progress_at(
    dir: &Path,
    current: &str,
    total: &str,
) -> Result<Option<OperationProgress>, GitError> {
    let count = |name| -> io::Result<Option<usize>> {
        Ok(read_optional(&dir.join(name))?
            .and_then(|bytes| std::str::from_utf8(&bytes).ok()?.trim().parse().ok()))
    };
    Ok(match (count(current)?, count(total)?) {
        (Some(current), Some(total)) if current > 0 && current <= total => {
            Some(OperationProgress { current, total })
        }
        _ => None,
    })
}

#[derive(PartialEq)]
struct Snapshot {
    status: Vec<u8>,
    index: Vec<u8>,
    changes: Vec<u64>,
    pending: Option<Pending>,
    bisect: bool,
    recovery: BTreeMap<&'static str, Vec<u8>>,
}

impl Snapshot {
    fn status_header(&self, prefix: &[u8]) -> Option<&[u8]> {
        self.status
            .split(|&b| b == 0)
            .find_map(|record| record.strip_prefix(prefix))
    }

    fn head(&self) -> Result<Option<String>, GitError> {
        let bytes = self
            .status_header(b"# branch.oid ")
            .ok_or_else(|| input("Git status omitted the HEAD commit"))?;
        if bytes == b"(initial)" {
            return Ok(None);
        }
        Ok(Some(oid(bytes)?))
    }

    fn read(tree: &Worktree) -> Result<Self, GitError> {
        let pending = pending(tree)?;
        let status = tracked_status(tree)?;
        let index = git(tree, &["ls-files", "--stage", "-v", "-z"])?;
        let mut changes = vec![worktree_digest(tree, "--ours")?];
        if conflict_count(&index) != 0 {
            // A conflicted path can lack either side, or the common ancestor.
            changes.extend([
                worktree_digest(tree, "--theirs")?,
                worktree_digest(tree, "--base")?,
            ]);
        }
        let recovery = recovery_metadata(tree, pending)?;
        Ok(Self {
            status,
            index,
            changes,
            pending,
            bisect: bisect::active(tree)?,
            recovery,
        })
    }
}

fn tracked_status(tree: &Worktree) -> Result<Vec<u8>, GitError> {
    git(
        tree,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--no-ahead-behind",
            "--no-renames",
            "--untracked-files=no",
            "--ignore-submodules=none",
        ],
    )
}

fn recovery_metadata(
    tree: &Worktree,
    pending: Option<Pending>,
) -> Result<BTreeMap<&'static str, Vec<u8>>, GitError> {
    let mut recovery = match pending {
        Some(Pending::RebaseMerge) => metadata(
            &tree.git_path("rebase-merge")?,
            &[
                "head-name",
                "orig-head",
                "head",
                "onto",
                "autostash",
                "stopped-sha",
                "git-rebase-todo",
                "done",
                "message",
            ],
        )?,
        Some(Pending::RebaseApply | Pending::Mailbox) => metadata(
            &tree.git_path("rebase-apply")?,
            &[
                "head-name",
                "orig-head",
                "head",
                "onto",
                "autostash",
                "next",
                "last",
                "patch",
                "final-commit",
                "original-commit",
                "abort-safety",
            ],
        )?,
        Some(Pending::Merge | Pending::CherryPick | Pending::Revert) => metadata(
            &tree.git_dir,
            &[
                "MERGE_HEAD",
                "MERGE_MODE",
                "MERGE_MSG",
                "MERGE_AUTOSTASH",
                "sequencer/todo",
                "sequencer/head",
                "sequencer/opts",
                "sequencer/abort-safety",
            ],
        )?,
        _ => BTreeMap::new(),
    };
    if matches!(
        pending,
        Some(Pending::Merge | Pending::CherryPick | Pending::Revert | Pending::Mailbox)
    ) {
        for name in ["ORIG_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            if let Some(value) = operation_ref(tree, name)? {
                recovery.insert(name, value);
            }
        }
    }
    Ok(recovery)
}

fn worktree_digest(tree: &Worktree, side: &str) -> Result<u64, GitError> {
    let mut args = super::changes::diff_args();
    args.extend(["--no-renames", side, "--"].map(OsStr::new));
    pipe(
        git_command(&tree.root_path, Mode::Read)?,
        &args,
        Stdio::null(),
        Mode::Read,
        |_| {},
        |stdout| {
            let mut digest = DefaultHasher::new();
            loop {
                let bytes = stdout.fill_buf()?;
                let size = bytes.len();
                if size == 0 {
                    return Ok(digest.finish());
                }
                digest.write(bytes);
                stdout.consume(size);
            }
        },
    )?
    .checked()
}

fn conflict_count(index: &[u8]) -> usize {
    index
        .split(|&b| b == 0)
        .filter_map(|record| {
            let mut fields = record.splitn(2, |&b| b == b'\t');
            if fields.next()?.ends_with(b" 0") {
                return None;
            }
            fields.next()
        })
        .collect::<BTreeSet<_>>()
        .len()
}

fn read_index_stages(
    tree: &Worktree,
    path: Option<&Path>,
    mode: Mode<'_>,
) -> Result<BTreeMap<PathBuf, IndexStages>, GitError> {
    let mut args = Vec::from(["ls-files", "--unmerged", "-z", "--"].map(OsStr::new));
    args.extend(path.map(Path::as_os_str));
    let output = super::execute(&tree.root_path, &args, mode, |_| {})?.checked()?;
    let mut conflicts = BTreeMap::<PathBuf, IndexStages>::new();
    if output.is_empty() {
        return Ok(conflicts);
    }
    let corrupt = || io::Error::new(io::ErrorKind::InvalidData, "invalid unmerged index entry");
    let records = output.strip_suffix(b"\0").ok_or_else(corrupt)?;
    for record in records.split(|&b| b == 0) {
        let mut fields = record.splitn(2, |&b| b == b'\t');
        let header = fields.next().ok_or_else(corrupt)?;
        let path = fields.next().ok_or_else(corrupt)?;
        let mut header = header.split(|&b| b == b' ');
        let mode = match header.next() {
            Some(b"100644") => ConflictMode::File { executable: false },
            Some(b"100755") => ConflictMode::File { executable: true },
            Some(b"120000") => ConflictMode::Symlink,
            Some(b"160000") => ConflictMode::Gitlink,
            _ => return Err(corrupt().into()),
        };
        let object_id = oid(header.next().ok_or_else(corrupt)?)?;
        let stage = match header.next() {
            Some(b"1") => ConflictStage::Base,
            Some(b"2") => ConflictStage::Current,
            Some(b"3") => ConflictStage::Incoming,
            _ => return Err(corrupt().into()),
        };
        if header.next().is_some()
            || path.split(|&b| b == b'/').any(|part| {
                part.is_empty()
                    || part == b"."
                    || part == b".."
                    || part.eq_ignore_ascii_case(b".git")
            })
            || (cfg!(windows) && (path.contains(&b'\\') || path.contains(&b':')))
        {
            return Err(corrupt().into());
        }
        let staged = conflicts
            .entry(PathBuf::from(git_string(path)?))
            .or_default();
        if staged.0[stage as usize]
            .replace(IndexStage { object_id, mode })
            .is_some()
        {
            return Err(corrupt().into());
        }
    }
    Ok(conflicts)
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn metadata(dir: &Path, names: &[&'static str]) -> io::Result<BTreeMap<&'static str, Vec<u8>>> {
    let mut result = BTreeMap::new();
    for &name in names {
        if let Some(value) = read_optional(&dir.join(name))? {
            result.insert(name, value);
        }
    }
    Ok(result)
}

fn operation_ref(tree: &Worktree, name: &str) -> Result<Option<Vec<u8>>, GitError> {
    let file = read_optional(&tree.git_dir.join(name))?;
    if file.is_some() || !tree.common_git_dir.join("reftable").try_exists()? {
        return Ok(file);
    }
    // These refs live in the table on reftable repos. Check the exact name before
    // rev-parse so a branch such as refs/heads/CHERRY_PICK_HEAD cannot impersonate it.
    let result = super::execute(
        &tree.root_path,
        &["show-ref", "--exists", name].map(OsStr::new),
        Mode::Read,
        |_| {},
    )?;
    if result.status.code() == Some(2) {
        return Ok(None);
    }
    result.checked()?;
    Ok(Some(git(
        tree,
        &["rev-parse", "--verify", "--end-of-options", name],
    )?))
}

fn resolve_commit(tree: &Worktree, target: &OsStr) -> Result<String, GitError> {
    let mut expression = target.to_os_string();
    expression.push("^{commit}");
    let bytes = run(
        &tree.root_path,
        &[
            "rev-parse".as_ref(),
            "--verify".as_ref(),
            "--end-of-options".as_ref(),
            &expression,
        ],
    )?;
    Ok(oid(bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| input("unterminated commit ID"))?)?)
}

fn protect_untracked(tree: &Worktree, target: &str, write: &WorktreeWrite) -> Result<(), GitError> {
    protect_untracked_paths(tree, || write.paths(tree, target))
}

fn protect_untracked_paths(
    tree: &Worktree,
    write_paths: impl FnOnce() -> Result<Vec<u8>, GitError>,
) -> Result<(), GitError> {
    // Git can replace ignored entries as part of a checkout or a merge.
    let untracked = git(tree, &["ls-files", "--others", "-z"])?;
    if untracked.is_empty() {
        return Ok(());
    }
    let config = super::execute(
        &tree.root_path,
        &["config", "--bool", "--get", "core.ignorecase"].map(OsStr::new),
        Mode::Read,
        |_| {},
    )?;
    let ignore_case = cfg!(windows)
        || if config.status.code() == Some(1) {
            false
        } else {
            config.checked()? == b"true\n"
        };
    let paths = |bytes: Vec<u8>| {
        bytes
            .split(|&b| b == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| {
                let path = git_string(raw)?;
                Ok(if ignore_case {
                    PathBuf::from(path.to_string_lossy().to_lowercase())
                } else {
                    PathBuf::from(path)
                })
            })
            .collect::<io::Result<Vec<_>>>()
    };
    let untracked = paths(untracked)?;
    let target = paths(write_paths()?)?.into_iter().collect::<BTreeSet<_>>();
    let target_and_parents = target
        .iter()
        .flat_map(|path| path.ancestors())
        .collect::<BTreeSet<_>>();
    if untracked.iter().any(|path| {
        target_and_parents.contains(path.as_path())
            || path.ancestors().any(|parent| target.contains(parent))
    }) {
        return Err(input(
            "the operation would overwrite an untracked or ignored path",
        ));
    }
    Ok(())
}

impl WorktreeWrite {
    fn paths(&self, tree: &Worktree, target: &str) -> Result<Vec<u8>, GitError> {
        const WRITES: &str = "--diff-filter=ACMRTUXB";
        match self {
            Self::Checkout | Self::Replay(_) => {
                let mut files = git(tree, &["ls-tree", "-r", "--name-only", "-z", target])?;
                if let Self::Replay(head) = self {
                    let range = format!("{target}..{head}");
                    files.extend(git(
                        tree,
                        &[
                            "log",
                            "--format=",
                            "--name-only",
                            "--no-renames",
                            "--diff-merges=separate",
                            WRITES,
                            "-z",
                            &range,
                            "--",
                        ],
                    )?);
                }
                Ok(files)
            }
            Self::Patch { mainline, reverse } => {
                let mut args = vec![
                    "diff-tree",
                    "--root",
                    "--no-commit-id",
                    "--name-only",
                    "--no-renames",
                    "-r",
                    "-z",
                    WRITES,
                ];
                if *reverse {
                    args.push("-R");
                }
                let parent = mainline.map(|parent| format!("{target}^{parent}"));
                args.extend(parent.as_deref());
                args.extend([target, "--"]);
                git(tree, &args)
            }
        }
    }
}

fn git(tree: &Worktree, args: &[&str]) -> Result<Vec<u8>, GitError> {
    run(
        &tree.root_path,
        &args.iter().map(OsStr::new).collect::<Vec<_>>(),
    )
}

fn input(message: &'static str) -> GitError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}
