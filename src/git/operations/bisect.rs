use super::*;
use crate::git::{execute, history::ObjectFormat, refs};

const ACTIVE: &str = "BISECT_START";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BisectOrigin {
    Branch(OsString),
    Detached(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BisectPhase {
    Waiting,
    Testing(String),
    FirstBad(String),
    Ambiguous(Vec<String>),
    Interrupted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BisectSession {
    pub origin: BisectOrigin,
    /// Actual HEAD or, in no-checkout mode, BISECT_HEAD.
    pub current: String,
    pub good: BTreeSet<String>,
    pub bad: Option<String>,
    pub skipped: BTreeSet<String>,
    pub no_checkout: bool,
    pub terms: (String, String),
    pub phase: BisectPhase,
    git_dir: PathBuf,
    log: Vec<u8>,
    names: Option<Vec<u8>>,
    first_parent: bool,
    expected: Option<String>,
    head_branch: Option<OsString>,
}

impl BisectSession {
    pub fn writable(&self) -> bool {
        !self.no_checkout && self.terms.0 == "good" && self.terms.1 == "bad"
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BisectAction {
    Good,
    Bad,
    Skip,
    Reset,
}

impl BisectAction {
    fn command(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Bad => "bad",
            Self::Skip => "skip",
            Self::Reset => "reset",
        }
    }
}

enum BisectWrite {
    Start {
        inputs: [OsString; 2],
        good: String,
        bad: String,
    },
    Act(BisectAction),
}

pub struct PreparedBisect {
    selection: MutationSelection<Option<BisectSession>>,
    origin: BisectOrigin,
    origin_id: String,
    write: BisectWrite,
}

impl PreparedBisect {
    pub fn origin(&self) -> (&BisectOrigin, &str) {
        (&self.origin, &self.origin_id)
    }

    /// Commit IDs pinned before the user confirms starting the session.
    pub fn boundaries(&self) -> Option<(&str, &str)> {
        match &self.write {
            BisectWrite::Start { good, bad, .. } => Some((good, bad)),
            BisectWrite::Act(_) => None,
        }
    }

    pub fn execute(
        &self,
        refresh: &RefreshQueue,
        progress: impl FnMut(Progress) + Send,
    ) -> Result<Option<BisectSession>, WriteError> {
        self.selection
            .write_locked(WriteScope::Worktree, refresh, |tree| {
                let current = tree.bisect_session()?;
                if &current != self.selection.snapshot() {
                    return Err(WriteError::Stale);
                }
                let args = match &self.write {
                    BisectWrite::Start { inputs, good, bad } => {
                        if Self::start_origin(tree)? != (self.origin.clone(), self.origin_id.clone())
                            || resolve_commit(tree, &inputs[0]).ok().as_ref() != Some(good)
                            || resolve_commit(tree, &inputs[1]).ok().as_ref() != Some(bad)
                        {
                            return Err(WriteError::Stale);
                        }
                        self.check_start(tree, good, bad)?;
                        vec!["bisect", "start", bad, good, "--"]
                    }
                    BisectWrite::Act(action) => {
                        let session = current.as_ref().expect("confirmed bisect session");
                        self.check_action(tree, session, *action)?;
                        if *action == BisectAction::Reset {
                            vec!["bisect", "reset"]
                        } else {
                            vec!["bisect", action.command(), &session.current]
                        }
                    }
                };
                let mut full_args = mutation_args(&["-c", "checkout.guess=false"]);
                full_args.extend(args.into_iter().map(OsString::from));
                let args = full_args.iter().map(OsString::as_os_str).collect::<Vec<_>>();
                let result = execute(&tree.root_path, &args, Mode::Write, progress);
                let actual = tree.bisect_session();
                let result = result?;
                if result.status.code() == Some(2)
                    && matches!(&actual, Ok(Some(session)) if matches!(session.phase, BisectPhase::Ambiguous(_)))
                {
                    return Ok(actual?);
                }
                result.checked()?;
                let actual = actual?;
                if actual.is_none() != matches!(self.write, BisectWrite::Act(BisectAction::Reset)) {
                    return Err(input("the Git bisect session changed unexpectedly").into());
                }
                Ok(actual)
            })
    }

    fn start_origin(tree: &Worktree) -> Result<(BisectOrigin, String), GitError> {
        let entry = tree
            .worktrees()?
            .into_iter()
            .find(|entry| entry.path == tree.root_path)
            .ok_or_else(|| input("the current worktree is unavailable"))?;
        let id = entry
            .head
            .ok_or_else(|| input("bisect requires an existing HEAD commit"))?;
        let origin = match entry.branch {
            Some(branch) => {
                let name = branch
                    .as_encoded_bytes()
                    .strip_prefix(b"refs/heads/")
                    .ok_or_else(|| input("the bisect starting branch is unavailable"))?;
                if oid(name).is_ok() {
                    return Err(input("the bisect starting branch is unavailable"));
                }
                BisectOrigin::Branch(git_string(name)?)
            }
            None => BisectOrigin::Detached(id.clone()),
        };
        Ok((origin, id))
    }

    fn check_start(&self, tree: &Worktree, good: &str, bad: &str) -> Result<(), WriteError> {
        if good == bad || is_ancestor(tree, bad, good)? {
            return Err(input("the bisect boundaries are reversed or identical").into());
        }
        self.check_origin(tree)?;
        ensure_clean(tree)?;
        protect_checkout_names(tree, None)?;
        protect_untracked_paths(tree, || candidate_paths(tree, bad, [good]))?;
        Ok(())
    }

    fn check_action(
        &self,
        tree: &Worktree,
        session: &BisectSession,
        action: BisectAction,
    ) -> Result<(), WriteError> {
        if !session.writable() {
            return Err(input("this bisect session is read-only").into());
        }
        self.check_origin(tree)?;
        ensure_clean(tree)?;
        if action == BisectAction::Reset {
            if let BisectOrigin::Detached(id) = &self.origin {
                protect_checkout_names(tree, Some(id))?;
            }
            protect_untracked(tree, &self.origin_id, &WorktreeWrite::Checkout)?;
            return Ok(());
        }
        if !matches!(session.phase, BisectPhase::Testing(_)) {
            return Err(input("there is no active bisect candidate to mark").into());
        }
        protect_checkout_names(tree, None)?;
        let bad = match action {
            BisectAction::Bad => session.current.as_str(),
            _ => session
                .bad
                .as_deref()
                .expect("candidate has a bad boundary"),
        };
        let good = session
            .good
            .iter()
            .map(String::as_str)
            .chain((action == BisectAction::Good).then_some(session.current.as_str()));
        protect_untracked_paths(tree, || candidate_paths(tree, bad, good))?;
        Ok(())
    }

    fn check_origin(&self, tree: &Worktree) -> Result<(), WriteError> {
        if resolve_origin(tree, &self.origin)? != self.origin_id {
            return Err(WriteError::Stale);
        }
        if let BisectOrigin::Branch(name) = &self.origin {
            let mut full = OsString::from("refs/heads/");
            full.push(name);
            for entry in tree.worktrees()? {
                if entry.path == tree.root_path || entry.bare {
                    continue;
                }
                if entry.branch.as_ref() == Some(&full)
                    || (entry.branch.is_none()
                        && !entry.prunable
                        && reserves_branch(&Worktree::discover(&entry.path)?, name, &full)?)
                {
                    return Err(
                        input("the bisect starting branch is in use by another worktree").into(),
                    );
                }
            }
        }
        Ok(())
    }
}

impl Worktree {
    pub fn bisect_session(&self) -> Result<Option<BisectSession>, GitError> {
        let Some(start) = start_marker(self)? else {
            return Ok(None);
        };
        let format = ObjectFormat::read(&self.root_path, Mode::Read)?;
        let origin = match format.parse_oid(&start) {
            Ok(id) => BisectOrigin::Detached(id),
            Err(_) => BisectOrigin::Branch(git_string(&start)?),
        };
        let terms = read_terms(self)?;
        let head = operation_ref(self, "BISECT_HEAD")?;
        let no_checkout = head.is_some();
        let current = match head {
            Some(bytes) => format.parse_oid(bytes.trim_ascii())?,
            None => resolve_commit(self, OsStr::new("HEAD"))?,
        };
        let expected = operation_ref(self, "BISECT_EXPECTED_REV")?
            .map(|bytes| format.parse_oid(bytes.trim_ascii()))
            .transpose()?;
        let head_branch = head_branch(self)?;
        let (good, bad, skipped) = read_boundaries(self, format, &terms)?;
        let log = git(self, &["bisect", "log"])?;
        let phase = match (&bad, good.is_empty()) {
            (Some(bad), false) => result_from_log(&log, format, &terms.1, bad, &skipped)
                .unwrap_or_else(|| {
                    if expected.as_deref() == Some(&current)
                        && (no_checkout || head_branch.is_none())
                    {
                        BisectPhase::Testing(current.clone())
                    } else {
                        BisectPhase::Interrupted
                    }
                }),
            _ => BisectPhase::Waiting,
        };
        Ok(Some(BisectSession {
            origin,
            current,
            good,
            bad,
            skipped,
            no_checkout,
            terms,
            phase,
            git_dir: self.git_dir.clone(),
            log,
            names: read_optional(&self.git_dir.join("BISECT_NAMES"))?,
            first_parent: self.git_dir.join("BISECT_FIRST_PARENT").try_exists()?,
            expected,
            head_branch,
        }))
    }

    pub fn prepare_bisect_start(
        &self,
        good: &OsStr,
        bad: &OsStr,
    ) -> Result<PreparedBisect, WriteError> {
        if operation_in_progress(self)? {
            return Err(input("finish or abort the current Git operation first").into());
        }
        let (origin, origin_id) = PreparedBisect::start_origin(self)?;
        let good_id = resolve_commit(self, good)?;
        let bad_id = resolve_commit(self, bad)?;
        let prepared = PreparedBisect {
            selection: self.selection(None),
            origin,
            origin_id,
            write: BisectWrite::Start {
                inputs: [good.to_owned(), bad.to_owned()],
                good: good_id.clone(),
                bad: bad_id.clone(),
            },
        };
        prepared.check_start(self, &good_id, &bad_id)?;
        Ok(prepared)
    }

    pub fn prepare_bisect_action(
        &self,
        session: &BisectSession,
        action: BisectAction,
    ) -> Result<PreparedBisect, WriteError> {
        if self.bisect_session()?.as_ref() != Some(session) {
            return Err(WriteError::Stale);
        }
        if !session.writable() {
            return Err(input("this bisect session is read-only").into());
        }
        let prepared = PreparedBisect {
            selection: self.selection(Some(session.clone())),
            origin: session.origin.clone(),
            origin_id: resolve_origin(self, &session.origin)?,
            write: BisectWrite::Act(action),
        };
        prepared.check_action(self, session, action)?;
        Ok(prepared)
    }
}

pub(super) fn active(tree: &Worktree) -> Result<bool, GitError> {
    Ok(start_marker(tree)?.is_some())
}

fn start_marker(tree: &Worktree) -> Result<Option<Vec<u8>>, GitError> {
    Ok(read_optional(&tree.git_dir.join(ACTIVE))?
        .map(|bytes| bytes.trim_ascii_end().to_vec())
        .filter(|bytes| !bytes.is_empty()))
}

fn resolve_origin(tree: &Worktree, origin: &BisectOrigin) -> Result<String, GitError> {
    let id = match origin {
        BisectOrigin::Detached(id) => resolve_commit(tree, OsStr::new(id))?,
        BisectOrigin::Branch(name) => {
            refs::validate_named_ref(tree, "refs/heads/", name, Mode::Read)
                .map_err(|_| input("the bisect starting branch is unavailable"))?;
            let mut full = OsString::from("refs/heads/");
            full.push(name);
            refs::reference_object_id(tree, &full, Mode::Read)
                .map_err(|_| input("the bisect starting branch is unavailable"))?
        }
    };
    Ok(id)
}

fn reserves_branch(tree: &Worktree, name: &OsStr, full: &OsStr) -> Result<bool, GitError> {
    if start_marker(tree)?.as_deref() == Some(name.as_encoded_bytes()) {
        return Ok(true);
    }
    for marker in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        if read_optional(&tree.git_dir.join(marker))?
            .is_some_and(|value| value.trim_ascii_end() == full.as_encoded_bytes())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_clean(tree: &Worktree) -> Result<(), GitError> {
    if pending(tree)?.is_some() {
        return Err(input("finish or abort the current Git operation first"));
    }
    if tracked_status(tree)?
        .split(|&byte| byte == 0)
        .any(|record| !record.is_empty() && !record.starts_with(b"# "))
    {
        return Err(input(
            "preserve your tracked or staged edits before changing the bisect checkout",
        ));
    }
    Ok(())
}

fn head_branch(tree: &Worktree) -> Result<Option<OsString>, GitError> {
    let output = execute(
        &tree.root_path,
        &["symbolic-ref", "--quiet", "HEAD"].map(OsStr::new),
        Mode::Read,
        |_| {},
    )?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Ok(Some(git_string(output.checked()?.trim_ascii_end())?))
}

fn protect_checkout_names(tree: &Worktree, target: Option<&str>) -> Result<(), GitError> {
    // Bisect passes a bare object ID to checkout, where a same-named branch takes priority.
    let format = ObjectFormat::read(&tree.root_path, Mode::Read)?;
    let names = git(
        tree,
        &["for-each-ref", "--format=%(refname:strip=2)", "refs/heads/"],
    )?;
    if names.split(|&byte| byte == b'\n').any(|name| {
        target.map_or_else(
            || format.parse_oid(name).is_ok(),
            |id| name == id.as_bytes(),
        )
    }) {
        return Err(input("a branch name can shadow a bisect commit ID"));
    }
    Ok(())
}

fn read_terms(tree: &Worktree) -> Result<(String, String), GitError> {
    let Some(bytes) = read_optional(&tree.git_dir.join("BISECT_TERMS"))? else {
        return Ok(("good".into(), "bad".into()));
    };
    let terms = std::str::from_utf8(&bytes).map_err(|_| input("invalid Git bisect terms"))?;
    let mut lines = terms.lines();
    match (lines.next(), lines.next(), lines.next()) {
        (Some(bad), Some(good), None) if !good.is_empty() && !bad.is_empty() && good != bad => {
            Ok((good.into(), bad.into()))
        }
        _ => Err(input("invalid Git bisect terms")),
    }
}

type Boundaries = (BTreeSet<String>, Option<String>, BTreeSet<String>);

fn read_boundaries(
    tree: &Worktree,
    format: ObjectFormat,
    terms: &(String, String),
) -> Result<Boundaries, GitError> {
    let bytes = git(
        tree,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            "refs/bisect/",
        ],
    )?;
    let good_prefix = format!("{}-", terms.0);
    let bad_ref = terms.1.as_bytes();
    let mut good = BTreeSet::new();
    let mut bad = None;
    let mut skipped = BTreeSet::new();
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let mut fields = line.splitn(2, |&byte| byte == 0);
        let name = fields
            .next()
            .and_then(|name| name.strip_prefix(b"refs/bisect/"))
            .ok_or_else(|| input("invalid Git bisect reference"))?;
        let id = format.parse_oid(
            fields
                .next()
                .ok_or_else(|| input("missing Git bisect object ID"))?,
        )?;
        if name == bad_ref {
            bad = Some(id);
        } else if name.strip_prefix(good_prefix.as_bytes()) == Some(id.as_bytes()) {
            good.insert(id);
        } else if name.strip_prefix(b"skip-") == Some(id.as_bytes()) {
            skipped.insert(id);
        }
    }
    Ok((good, bad, skipped))
}

fn result_from_log(
    log: &[u8],
    format: ObjectFormat,
    term: &str,
    bad: &str,
    skipped: &BTreeSet<String>,
) -> Option<BisectPhase> {
    let read_result = |line: &[u8], prefix: &str| {
        let id = [
            format!("# {prefix}{term} commit: ["),
            format!("# {prefix}'{term}' commit: ["),
        ]
        .iter()
        .find_map(|marker| line.strip_prefix(marker.as_bytes()))?;
        let end = id.iter().position(|&byte| byte == b']')?;
        if id.get(end + 1) != Some(&b' ') {
            return None;
        }
        format.parse_oid(&id[..end]).ok()
    };
    let mut lines = log.strip_suffix(b"\n")?.rsplit(|&byte| byte == b'\n');
    let last = lines.next()?;
    if read_result(last, "first ").as_deref() == Some(bad) {
        return Some(BisectPhase::FirstBad(bad.into()));
    }
    let mut candidates = BTreeSet::new();
    for line in std::iter::once(last).chain(lines) {
        if line == b"# only skipped commits left to test" && !candidates.is_empty() {
            return Some(BisectPhase::Ambiguous(candidates.into_iter().collect()));
        }
        let id = read_result(line, "possible first ")?;
        if (id != bad && !skipped.contains(&id)) || !candidates.insert(id) {
            return None;
        }
    }
    None
}

fn is_ancestor(tree: &Worktree, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
    let output = execute(
        &tree.root_path,
        &["merge-base", "--is-ancestor", ancestor, descendant].map(OsStr::new),
        Mode::Read,
        |_| {},
    )?;
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    output.checked()?;
    Ok(true)
}

fn candidate_paths<'a>(
    tree: &Worktree,
    bad: &str,
    good: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<u8>, GitError> {
    let good: Vec<_> = good.into_iter().collect();
    let mut args = vec![
        "log",
        "--format=",
        "--no-notes",
        "--no-show-signature",
        "--name-only",
        "--no-renames",
        "--ignore-submodules=none",
        "--diff-merges=separate",
        "--root",
        "-z",
        bad,
        "--not",
    ];
    args.extend(good.iter().copied());
    args.push("--");
    // A path in an earlier candidate is either in the bad tree or changed on
    // the way to that tree. Include changes from every parent of each merge.
    let mut paths = git(tree, &["ls-tree", "-r", "--name-only", "-z", bad])?;
    paths.extend(git(tree, &args)?);
    // Git can also test merge bases that fall outside the normal candidate range.
    let mut bases = BTreeSet::new();
    for good in good {
        if is_ancestor(tree, good, bad)? {
            continue;
        }
        let output = execute(
            &tree.root_path,
            &["merge-base", "--all", bad, good].map(OsStr::new),
            Mode::Read,
            |_| {},
        )?;
        if output.status.code() != Some(1) {
            bases.extend(
                output
                    .checked()?
                    .split(|&byte| byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(oid)
                    .collect::<io::Result<Vec<_>>>()?,
            );
        }
    }
    for target in bases {
        paths.extend(git(tree, &["ls-tree", "-r", "--name-only", "-z", &target])?);
    }
    Ok(paths)
}
