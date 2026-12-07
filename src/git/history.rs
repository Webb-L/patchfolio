//! A history query captures its tips and filters once. Run resolution and traversal off the UI thread.

pub mod notes;
pub mod range_diff;
mod search;

pub use search::{PathPreview, PathSearchResult, preview_path, search_paths};

use super::repository::{Worktree, git_string};
use super::{GitError, Mode, execute, input_file, stream, stream_with_mode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufWriter, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
use std::{thread, time::Duration};

const COMMIT_FIELDS: &str = "%H%x00%P%x00%at%x00%an%x00%ae%x00%s";
const PAGE_ORDER: &str = "--author-date-order";
pub(crate) const ACTIVITY_LIMIT: usize = 12;

pub(super) fn log_args<'a>(command: &'a str, format: &'a str) -> Vec<&'a OsStr> {
    [
        command,
        "--no-patch",
        "--no-show-signature",
        "--no-notes",
        "--no-decorate",
        "--no-color",
        "--encoding=UTF-8",
        "-z",
        format,
    ]
    .map(OsStr::new)
    .into()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HistoryFilter {
    /// Full names from the reference list. An empty selection includes all browsable tips and HEAD.
    pub refs: Vec<OsString>,
    pub author: String,
    /// Git date expressions, evaluated against committer dates.
    pub since: String,
    pub until: String,
    #[serde(with = "native_path")]
    pub path: Option<PathBuf>,
    pub keyword: String,
}

mod native_path {
    use super::*;

    pub(super) fn serialize<S: serde::Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_deref().map(Path::as_os_str).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<OsString>::deserialize(deserializer)?.map(PathBuf::from))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub name: OsString,
    pub commit_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// Author time in Unix seconds.
    pub timestamp: i64,
}

#[derive(Debug)]
pub struct HistoryPage {
    pub generation: u64,
    pub commits: Vec<Commit>,
}

pub struct HistoryQuery {
    cwd: PathBuf,
    generation: u64,
    roots: Vec<String>,
    references: Vec<Reference>,
    filter: HistoryFilter,
    follow: bool,
}

type PageResult = Result<Vec<Commit>, GitError>;
struct PageRequest {
    limit: usize,
    output: async_channel::Sender<PageResult>,
}

/// Keep one cancellable Git walk while the caller continues paging.
pub(crate) struct HistoryPager {
    requests: SyncSender<PageRequest>,
    cancel: Arc<AtomicBool>,
    offset: usize,
}

impl HistoryPager {
    pub(crate) fn start(query: Arc<HistoryQuery>, offset: usize) -> io::Result<Self> {
        let cancel = Arc::<AtomicBool>::default();
        let running = cancel.clone();
        let (requests, input) = mpsc::sync_channel(1);
        // An idle history walk must not occupy a GPUI executor thread.
        thread::Builder::new()
            .name("patchfolio-history".into())
            .spawn(move || Self::serve(&query, offset, &running, input, Duration::from_secs(5)))?;
        Ok(Self {
            requests,
            cancel,
            offset,
        })
    }

    pub(crate) fn read(
        &mut self,
        offset: usize,
        limit: usize,
    ) -> Option<async_channel::Receiver<PageResult>> {
        if offset != self.offset || limit == 0 {
            return None;
        }
        let (output, result) = async_channel::bounded(1);
        self.requests.try_send(PageRequest { limit, output }).ok()?;
        self.offset += limit;
        Some(result)
    }

    fn serve(
        query: &HistoryQuery,
        offset: usize,
        cancel: &AtomicBool,
        input: Receiver<PageRequest>,
        idle: Duration,
    ) {
        let Ok(first) = input.recv_timeout(idle) else {
            return;
        };
        let mut request = Some(first);
        let mut remaining = Vec::new();
        let (pending, tail) = (&mut request, &mut remaining);
        let result = query.read_walk(
            Some(PAGE_ORDER),
            COMMIT_FIELDS,
            &[format!("--skip={offset}")],
            cancel,
            move |reader| {
                let mut fields = Default::default();
                loop {
                    let limit = pending.as_ref().expect("read request").limit;
                    let rows = read_commits(reader, &mut fields, limit, cancel)?;
                    if rows.len() < limit {
                        *tail = rows;
                        return Ok(());
                    }
                    pending
                        .take()
                        .expect("filled request")
                        .output
                        .try_send(Ok(rows))
                        .map_err(|_| GitError::Cancelled)?;
                    *pending = Some(input.recv_timeout(idle).map_err(|_| GitError::Cancelled)?);
                }
            },
        );
        if let Some(request) = request {
            let _ = request.output.try_send(result.map(|()| remaining));
        }
    }
}

impl Drop for HistoryPager {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl HistoryQuery {
    pub fn resolve(
        tree: &Worktree,
        mut filter: HistoryFilter,
        generation: u64,
        cancel: &AtomicBool,
    ) -> Result<Self, GitError> {
        if let Some(path) = &filter.path {
            check_path(path)?;
        }
        let cwd = &tree.root_path;
        let refs = snapshot_refs(cwd, cancel)?;
        // Relative dates such as "yesterday" must keep their meaning for this generation.
        for (date, flag, prefix) in [
            (&mut filter.since, "--since", "--max-age="),
            (&mut filter.until, "--until", "--min-age="),
        ] {
            if !date.is_empty() {
                let option = format!("{flag}={date}");
                let args = ["rev-parse", &option].map(OsStr::new);
                let bytes = execute(cwd, &args, Mode::BackgroundRead(cancel), |_| {})?.checked()?;
                let seconds = bytes
                    .strip_prefix(prefix.as_bytes())
                    .and_then(|b| b.strip_suffix(b"\n"))
                    .ok_or_else(|| invalid("invalid Git date bound"))?;
                *date = format!("@{} +0000", number::<u64>(seconds)?);
            }
        }
        let roots: BTreeSet<String> = if filter.refs.is_empty() {
            refs.values().cloned().collect()
        } else {
            filter
                .refs
                .iter()
                .map(|name| {
                    refs.get(name)
                        .cloned()
                        .ok_or_else(|| input("selected history reference no longer exists"))
                })
                .collect::<Result<_, _>>()?
        };
        Ok(Self {
            cwd: cwd.clone(),
            generation,
            roots: roots.into_iter().collect(),
            references: refs
                .into_iter()
                .map(|(name, commit_id)| Reference { name, commit_id })
                .collect(),
            filter,
            follow: false,
        })
    }

    /// Follow renames backwards from the exact version of the selected file.
    pub fn for_file(
        tree: &Worktree,
        commit_id: &str,
        path: &Path,
        generation: u64,
    ) -> Result<Self, GitError> {
        check_id(commit_id)?;
        check_path(path)?;
        Ok(Self {
            cwd: tree.root_path.clone(),
            generation,
            roots: vec![commit_id.to_owned()],
            references: Vec::new(),
            filter: HistoryFilter {
                path: Some(path.to_owned()),
                ..Default::default()
            },
            follow: true,
        })
    }

    pub(crate) fn select_references(&mut self, names: &[OsString]) {
        self.roots = self
            .references
            .iter()
            .filter(|r| names.contains(&r.name))
            .map(|r| r.commit_id.clone())
            .collect();
    }

    pub fn references(&self) -> &[Reference] {
        &self.references
    }
    pub fn root_commit_ids(&self) -> &[String] {
        &self.roots
    }

    /// One topological walk emits full pages immediately and the last partial page at EOF.
    /// The consumer can apply backpressure but must release its callback on cancellation.
    pub fn stream(
        &self,
        page_size: usize,
        cancel: &AtomicBool,
        on_page: impl FnMut(HistoryPage) + Send,
    ) -> Result<(), GitError> {
        self.walk(
            page_size,
            Some("--topo-order"),
            COMMIT_FIELDS,
            &[],
            cancel,
            on_page,
        )
    }

    /// Read a bounded slice from this query's pinned roots without holding a Git process open.
    pub(crate) fn page(
        &self,
        offset: usize,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<Commit>, GitError> {
        let bounds = [format!("--skip={offset}"), format!("--max-count={limit}")];
        let mut rows = Vec::new();
        self.walk(
            limit,
            Some(PAGE_ORDER),
            COMMIT_FIELDS,
            &bounds,
            cancel,
            |page| rows.extend(page.commits),
        )?;
        Ok(rows)
    }

    pub(super) fn recent_local(
        tree: &Worktree,
        detached: &[String],
        cancel: &AtomicBool,
    ) -> Result<Vec<Commit>, GitError> {
        let args = ["for-each-ref", "--format=%(objectname)", "refs/heads"].map(OsStr::new);
        let bytes =
            execute(&tree.root_path, &args, Mode::BackgroundRead(cancel), |_| {})?.checked()?;
        let mut roots = bytes
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(oid)
            .collect::<Result<BTreeSet<_>, _>>()?;
        roots.extend(detached.iter().cloned());
        let query = Self {
            cwd: tree.root_path.clone(),
            generation: 0,
            roots: roots.into_iter().collect(),
            references: Vec::new(),
            filter: HistoryFilter::default(),
            follow: false,
        };
        let mut commits = Vec::new();
        query.walk(
            ACTIVITY_LIMIT,
            None,
            "%H%x00%P%x00%ct%x00%an%x00%ae%x00%s",
            &[format!("--max-count={ACTIVITY_LIMIT}")],
            cancel,
            |page| commits.extend(page.commits),
        )?;
        Ok(commits)
    }

    fn walk(
        &self,
        page_size: usize,
        order: Option<&str>,
        fields: &str,
        bounds: &[String],
        cancel: &AtomicBool,
        mut on_page: impl FnMut(HistoryPage) + Send,
    ) -> Result<(), GitError> {
        if page_size == 0 {
            return Err(input("history page size must be positive").into());
        }
        self.read_walk(order, fields, bounds, cancel, |reader| {
            let mut fields = Default::default();
            loop {
                let commits = read_commits(reader, &mut fields, page_size, cancel)?;
                let done = commits.len() < page_size;
                if !commits.is_empty() {
                    on_page(HistoryPage {
                        generation: self.generation,
                        commits,
                    });
                }
                if done {
                    return check_cancel(cancel);
                }
            }
        })
    }

    fn read_walk(
        &self,
        order: Option<&str>,
        fields: &str,
        bounds: &[String],
        cancel: &AtomicBool,
        read: impl FnOnce(&mut dyn BufRead) -> Result<(), GitError> + Send,
    ) -> Result<(), GitError> {
        check_cancel(cancel)?;
        if self.roots.is_empty() {
            return Ok(());
        }
        // --stdin avoids platform command-line limits when a repository has thousands of refs.
        let mut tips = tempfile::tempfile()?;
        {
            let mut writer = BufWriter::new(&mut tips);
            for id in &self.roots {
                check_cancel(cancel)?;
                writeln!(writer, "{id}")?;
            }
            writer.flush()?;
        }
        tips.rewind()?;
        let filter = &self.filter;
        let format = format!("--format=tformat:{fields}");
        let mut args = log_args("log", &format);
        args.extend(order.map(OsStr::new));
        args.extend(
            [
                "--stdin",
                "--fixed-strings",
                "--regexp-ignore-case",
                if self.follow {
                    "--follow"
                } else {
                    "--no-follow"
                },
            ]
            .map(OsStr::new),
        );
        let selections: Vec<_> = [
            ("--author=", &filter.author),
            ("--since-as-filter=", &filter.since),
            ("--until=", &filter.until),
            ("--grep=", &filter.keyword),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(flag, value)| OsString::from(format!("{flag}{value}")))
        .collect();
        args.extend(bounds.iter().map(OsStr::new));
        args.extend(selections.iter().map(OsString::as_os_str));
        args.push("--".as_ref());
        if let Some(path) = &filter.path {
            args.push(path.as_os_str());
        }
        stream(&self.cwd, &args, Stdio::from(tips), cancel, read)
    }
}

fn snapshot_refs(cwd: &Path, cancel: &AtomicBool) -> Result<BTreeMap<OsString, String>, GitError> {
    let args = [
        "for-each-ref",
        "--sort=refname",
        "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)",
        "refs/heads",
        "refs/remotes",
        "refs/tags",
    ]
    .map(OsStr::new);
    let bytes = execute(cwd, &args, Mode::BackgroundRead(cancel), |_| {})?.checked()?;
    let mut refs = BTreeMap::new();
    for line in bytes.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        check_cancel(cancel)?;
        let parts: Vec<_> = line.split(|&b| b == 0).collect();
        let [name, kind, object, deref_kind, deref_object] = parts.as_slice() else {
            return Err(invalid("invalid Git reference record").into());
        };
        let id = match (*kind, *deref_kind) {
            (b"commit", _) => oid(object)?,
            (b"tag", b"commit") => oid(deref_object)?,
            (b"tag", b"tag") => {
                // Git 2.43's starred fields peel only one layer of an annotated tag.
                let Some(id) = peel_commit(cwd, &oid(object)?, cancel)? else {
                    continue;
                };
                id
            }
            _ => continue, // Tags targeting a tree or blob have no commit history.
        };
        refs.insert(git_string(name)?, id);
    }
    if let Some(head) = peel_commit(cwd, "HEAD", cancel)? {
        refs.insert("HEAD".into(), head);
    }
    Ok(refs)
}

pub(super) fn peel_commit(
    cwd: &Path,
    revision: &str,
    cancel: &AtomicBool,
) -> Result<Option<String>, GitError> {
    revision_id(
        cwd,
        OsStr::new(revision),
        "^{commit}",
        Mode::BackgroundRead(cancel),
        true,
    )
}

/// Resolves an existing object without peeling annotated tags.
pub fn resolve_object(cwd: &Path, revision: &OsStr, mode: Mode<'_>) -> Result<String, GitError> {
    resolve_revision(cwd, revision, "^{object}", mode)
}

/// Resolves a revision to a commit, recursively peeling annotated tags as needed.
pub fn resolve_commit(cwd: &Path, revision: &OsStr, mode: Mode<'_>) -> Result<String, GitError> {
    resolve_revision(cwd, revision, "^{commit}", mode)
}

fn resolve_revision(
    cwd: &Path,
    revision: &OsStr,
    suffix: &str,
    mode: Mode<'_>,
) -> Result<String, GitError> {
    revision_id(cwd, revision, suffix, mode, false)?
        .ok_or_else(|| invalid("missing Git object ID").into())
}

fn revision_id(
    cwd: &Path,
    revision: &OsStr,
    suffix: &str,
    mode: Mode<'_>,
    quiet: bool,
) -> Result<Option<String>, GitError> {
    let mut expression = revision.to_owned();
    expression.push(suffix);
    let mut args = Vec::from(["rev-parse", "--show-object-format", "--verify"].map(OsStr::new));
    if quiet {
        args.push(OsStr::new("--quiet"));
    }
    args.extend([OsStr::new("--end-of-options"), &expression]);
    let output = execute(cwd, &args, mode, |_| {})?;
    if quiet && output.status.code() == Some(1) {
        return Ok(None);
    }
    let bytes = output.checked()?;
    let split = bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .ok_or_else(|| invalid("missing Git object format"))?;
    let format = ObjectFormat::from_output(&bytes[..=split])?;
    Ok(Some(format.parse_oid_line(&bytes[split + 1..])?))
}

pub(crate) struct HeadOperation {
    pub id: String,
    pub timestamp: i64,
    pub subject: String,
}

pub(super) fn head_reflog(
    tree: &Worktree,
    cancel: &AtomicBool,
) -> Result<Vec<HeadOperation>, GitError> {
    let cwd = &tree.root_path;
    let mode = Mode::BackgroundRead(cancel);
    let exists = execute(
        cwd,
        &["reflog", "exists", "HEAD"].map(OsStr::new),
        mode,
        |_| {},
    )?;
    if exists.status.code() == Some(1) {
        return Ok(Vec::new());
    }
    exists.checked()?;
    let limit = format!("--max-count={ACTIVITY_LIMIT}");
    let mut args = log_args("reflog", "--format=tformat:%H%x00%gD%x00%gs");
    args.insert(1, OsStr::new("show"));
    args.extend(["--date=unix", &limit, "HEAD", "--"].map(OsStr::new));
    let bytes = execute(cwd, &args, mode, |_| {})?.checked()?;
    let mut reader = bytes.as_slice();
    let mut fields: [Vec<u8>; 3] = Default::default();
    let mut operations = Vec::new();
    while read_fields(&mut reader, &mut fields)? {
        let [id, selector, subject] = &fields;
        let timestamp = selector
            .strip_prefix(b"HEAD@{")
            .and_then(|s| s.strip_suffix(b"}"))
            .ok_or_else(|| invalid("invalid HEAD reflog selector"))?;
        operations.push(HeadOperation {
            id: oid(id)?,
            timestamp: number(timestamp)?,
            subject: String::from_utf8_lossy(subject).into_owned(),
        });
    }
    Ok(operations)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), GitError> {
    if cancel.load(Ordering::Acquire) {
        Err(GitError::Cancelled)
    } else {
        Ok(())
    }
}

fn input(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text)
}
fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn check_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        Err(input("expected a worktree-relative path"))
    } else {
        Ok(())
    }
}

fn valid_id(id: &[u8]) -> bool {
    matches!(id.len(), 40 | 64) && id.iter().all(u8::is_ascii_hexdigit)
}

fn check_id(id: &str) -> io::Result<()> {
    if valid_id(id.as_bytes()) {
        Ok(())
    } else {
        Err(input("expected a full commit object ID"))
    }
}

pub(super) fn oid(bytes: &[u8]) -> io::Result<String> {
    if !valid_id(bytes) {
        return Err(invalid("invalid Git object ID"));
    }
    Ok(String::from_utf8(bytes.to_owned()).expect("hex object ID"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    pub fn read(cwd: &Path, mode: Mode<'_>) -> Result<Self, GitError> {
        let args = ["rev-parse", "--show-object-format"].map(OsStr::new);
        let bytes = execute(cwd, &args, mode, |_| {})?.checked()?;
        Ok(Self::from_output(&bytes)?)
    }

    fn from_output(bytes: &[u8]) -> io::Result<Self> {
        match bytes {
            b"sha1\n" => Ok(Self::Sha1),
            b"sha256\n" => Ok(Self::Sha256),
            _ => Err(invalid("unsupported Git object format")),
        }
    }

    pub fn parse_oid(self, bytes: &[u8]) -> io::Result<String> {
        let length = match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        };
        if bytes.len() != length {
            return Err(invalid("object ID does not match Git object format"));
        }
        oid(bytes)
    }

    pub(super) fn parse_oid_line(self, bytes: &[u8]) -> io::Result<String> {
        self.parse_oid(
            bytes
                .strip_suffix(b"\n")
                .ok_or_else(|| invalid("unterminated Git object ID"))?,
        )
    }
}

fn number<T: std::str::FromStr>(bytes: &[u8]) -> io::Result<T> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| invalid("invalid Git numeric field"))
}

fn read_fields(reader: &mut dyn BufRead, fields: &mut [Vec<u8>]) -> io::Result<bool> {
    for (index, field) in fields.iter_mut().enumerate() {
        field.clear();
        if reader.read_until(0, field)? == 0 && index == 0 {
            return Ok(false);
        }
        if field.pop() != Some(0) {
            return Err(invalid("unterminated history record"));
        }
    }
    Ok(true)
}

fn read_commits(
    reader: &mut dyn BufRead,
    fields: &mut [Vec<u8>; 6],
    limit: usize,
    cancel: &AtomicBool,
) -> Result<Vec<Commit>, GitError> {
    let mut commits = Vec::new();
    while commits.len() < limit && read_fields(reader, fields)? {
        check_cancel(cancel)?;
        commits.push(decode_commit(fields)?);
    }
    check_cancel(cancel)?;
    Ok(commits)
}

fn decode_commit(fields: &[Vec<u8>; 6]) -> io::Result<Commit> {
    let [id, parents, timestamp, author, email, subject] = fields;
    let parents = parents
        .split(|&b| b == b' ')
        .filter(|s| !s.is_empty())
        .map(oid)
        .collect::<Result<_, _>>()?;
    Ok(Commit {
        id: oid(id)?,
        parents,
        subject: String::from_utf8_lossy(subject).into_owned(),
        author: String::from_utf8_lossy(author).into_owned(),
        author_email: String::from_utf8_lossy(email).into_owned(),
        timestamp: number(timestamp)?,
    })
}

#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub commit: Commit,
    pub email: String,
    pub message: String,
}

pub fn commit_detail(
    tree: &Worktree,
    commit_id: &str,
    cancel: &AtomicBool,
) -> Result<CommitDetail, GitError> {
    check_id(commit_id)?;
    let format = format!("--format=tformat:{COMMIT_FIELDS}%x00%B");
    let mut args = log_args("show", &format);
    args.extend([commit_id, "--"].map(OsStr::new));
    let bytes = execute(&tree.root_path, &args, Mode::BackgroundRead(cancel), |_| {})?.checked()?;
    let mut reader = bytes.as_slice();
    let mut fields: [Vec<u8>; 6] = Default::default();
    let mut extra = [Vec::new()];
    if !read_fields(&mut reader, &mut fields)?
        || !read_fields(&mut reader, &mut extra)?
        || !reader.is_empty()
    {
        return Err(invalid("expected one commit detail record").into());
    }
    let [message] = extra;
    let commit = decode_commit(&fields)?;
    Ok(CommitDetail {
        email: commit.author_email.clone(),
        commit,
        message: String::from_utf8_lossy(&message).into_owned(),
    })
}

#[derive(Clone, Debug)]
pub struct BlameLine {
    pub commit_id: String,
    pub author: String,
    pub author_email: String,
    pub timestamp: i64,
    pub line_number: usize,
    pub original_line: usize,
    pub original_path: PathBuf,
    pub content: Vec<u8>,
}

pub fn blame(
    tree: &Worktree,
    commit_id: &str,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<BlameLine>, GitError> {
    check_id(commit_id)?;
    check_path(path)?;
    read_blame(tree, path, BlameSource::Commit(commit_id), cancel)
}

/// Attribute an editor snapshot against the current worktree's HEAD. The all-zero object ID
/// denotes an uncommitted line. Return no attribution if the snapshot cannot be mapped safely.
pub fn blame_contents(
    tree: &Worktree,
    path: &Path,
    contents: &[u8],
    cancel: &AtomicBool,
) -> Result<Vec<BlameLine>, GitError> {
    check_path(path)?;
    if contents.is_empty() {
        return Ok(Vec::new());
    }
    let attrs = ["check-attr", "-z", "--all", "--"].map(OsStr::new);
    let args = [&attrs[..], &[path.as_os_str()]].concat();
    let output = execute(
        &tree.root_path,
        &args,
        Mode::OfflineBackgroundRead(cancel),
        |_| {},
    )?
    .checked()?;
    // --no-textconv does not disable clean filters. Do not pass editor text to them.
    if output
        .split(|&byte| byte == 0)
        .skip(1)
        .step_by(3)
        .any(|attribute| attribute == b"filter")
    {
        return Ok(Vec::new());
    }
    let lines = read_blame(tree, path, BlameSource::Contents(contents), cancel)?;
    let mut expected = contents.split_inclusive(|&byte| byte == b'\n');
    let aligned = lines.iter().enumerate().all(|(index, line)| {
        line.line_number == index + 1
            && expected.next().is_some_and(|raw| {
                let body = raw.strip_suffix(b"\n").unwrap_or(raw);
                let actual = line.content.as_slice();
                let matches_line = |body: &[u8]| {
                    body == actual
                        || (raw.ends_with(b"\n") && body.strip_suffix(b"\r") == Some(actual))
                };
                matches_line(body)
                    || (index == 0 && body.strip_prefix(b"\xEF\xBB\xBF").is_some_and(matches_line))
            })
    });
    Ok(if aligned && expected.next().is_none() {
        lines
    } else {
        Vec::new()
    })
}

enum BlameSource<'a> {
    Commit(&'a str),
    Contents(&'a [u8]),
}

fn read_blame(
    tree: &Worktree,
    path: &Path,
    source: BlameSource<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<BlameLine>, GitError> {
    let mut args = [
        "blame",
        "--no-textconv",
        "--line-porcelain",
        "--root",
        "--encoding=UTF-8",
    ]
    .map(OsStr::new)
    .to_vec();
    let (stdin, mode) = match source {
        BlameSource::Commit(id) => {
            args.push(id.as_ref());
            (Stdio::null(), Mode::BackgroundRead(cancel))
        }
        BlameSource::Contents(contents) => {
            check_cancel(cancel)?;
            args.extend(["--contents", "-"].map(OsStr::new));
            (input_file(contents)?, Mode::OfflineBackgroundRead(cancel))
        }
    };
    args.extend(["--".as_ref(), path.as_os_str()]);
    let mut result = Vec::new();
    stream_with_mode(&tree.root_path, &args, stdin, mode, |reader| {
        let mut lines = reader.split(b'\n');
        while let Some(header) = lines.next() {
            check_cancel(cancel)?;
            let header = header?;
            let mut parts = header.split(|&b| b == b' ');
            let commit_id = oid(parts.next().unwrap_or_default())?;
            let original_line = number(parts.next().unwrap_or_default())?;
            let line_number = number(parts.next().unwrap_or_default())?;
            let (mut author, mut timestamp, mut original_path) = (None, None, None);
            let mut author_email = String::new();
            loop {
                let line = lines
                    .next()
                    .ok_or_else(|| invalid("incomplete blame metadata"))??;
                if let Some(content) = line.strip_prefix(b"\t") {
                    result.push(BlameLine {
                        commit_id,
                        original_line,
                        line_number,
                        author: author.ok_or_else(|| invalid("missing blame author"))?,
                        author_email,
                        timestamp: timestamp.ok_or_else(|| invalid("missing blame author time"))?,
                        original_path: original_path
                            .ok_or_else(|| invalid("missing blame filename"))?,
                        content: content.to_vec(),
                    });
                    break;
                } else if let Some(name) = line.strip_prefix(b"author ") {
                    author = Some(String::from_utf8_lossy(name).into_owned());
                } else if let Some(email) = line
                    .strip_prefix(b"author-mail <")
                    .and_then(|email| email.strip_suffix(b">"))
                {
                    author_email = String::from_utf8_lossy(email).into_owned();
                } else if let Some(time) = line.strip_prefix(b"author-time ") {
                    timestamp = Some(number(time)?);
                } else if let Some(path) = line.strip_prefix(b"filename ") {
                    original_path = Some(blame_path(path)?);
                }
            }
        }
        Ok(())
    })?;
    Ok(result)
}

// Blame porcelain C-quotes its filename field even with -z.
fn blame_path(raw: &[u8]) -> io::Result<PathBuf> {
    let Some(quoted) = raw.strip_prefix(b"\"") else {
        return Ok(git_string(raw)?.into());
    };
    let mut input = quoted
        .strip_suffix(b"\"")
        .ok_or_else(|| invalid("unterminated blame filename"))?
        .iter()
        .copied();
    let mut bytes = Vec::new();
    while let Some(byte) = input.next() {
        bytes.push(if byte != b'\\' {
            byte
        } else {
            match input.next() {
                Some(b'a') => 7,
                Some(b'b') => 8,
                Some(b't') => 9,
                Some(b'n') => 10,
                Some(b'v') => 11,
                Some(b'f') => 12,
                Some(b'r') => 13,
                Some(c @ (b'"' | b'\\')) => c,
                Some(a @ b'0'..=b'3') => {
                    let digit = |c: Option<u8>| {
                        c.filter(|b| (b'0'..=b'7').contains(b))
                            .map(|b| b - b'0')
                            .ok_or_else(|| invalid("invalid octal filename escape"))
                    };
                    (a - b'0') * 64 + digit(input.next())? * 8 + digit(input.next())?
                }
                _ => return Err(invalid("invalid blame filename escape")),
            }
        });
    }
    Ok(git_string(&bytes)?.into())
}

#[cfg(test)]
mod folder_pages {
    use super::*;
    use crate::git::support::GitFixture;
    #[test]
    fn paging_and_reference_selection_stay_on_captured_tips() {
        let f = GitFixture::new();
        for name in ["second", "third"] {
            f.git(&f.repo, ["commit", "--allow-empty", "-m", name]);
        }
        let cancel = AtomicBool::new(false);
        let tree = Worktree::discover(&f.repo).unwrap();
        let mut q = HistoryQuery::resolve(&tree, HistoryFilter::default(), 1, &cancel).unwrap();
        q.select_references(&["refs/heads/main".into()]);
        let first = q.page(0, 1, &cancel).unwrap();
        assert_eq!(first[0].subject, "third");
        f.git(&f.repo, ["commit", "--allow-empty", "-m", "new head"]);
        let rest = q.page(1, 2, &cancel).unwrap();
        assert_eq!(rest.len(), 2);
        assert_eq!(rest[0].subject, "second");
        q.select_references(&["refs/heads/missing".into()]);
        assert!(q.page(0, 1, &cancel).unwrap().is_empty());
    }

    #[test]
    fn cursor_keeps_author_order_and_resumes_from_the_pinned_offset() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let commit = |message, author, committer| {
            let output = fixture
                .command(repo)
                .args(["commit", "--allow-empty", "-m", message])
                .env("GIT_AUTHOR_DATE", author)
                .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
                .env("GIT_COMMITTER_DATE", committer)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
        };
        fixture.git(repo, ["branch", "side"]);
        commit("main", "@1700000400 +0000", "@1700000100 +0000");
        fixture.git(repo, ["switch", "side"]);
        commit("side base", "@1700000100 +0000", "@1700000200 +0000");
        commit("side tip", "@1700000300 +0000", "@1700000300 +0000");
        fixture.git(repo, ["switch", "main"]);
        fixture.git(repo, ["merge", "--no-ff", "side", "-m", "merge"]);

        let tree = Worktree::discover(repo).unwrap();
        let cancel = AtomicBool::new(false);
        let query =
            Arc::new(HistoryQuery::resolve(&tree, HistoryFilter::default(), 0, &cancel).unwrap());
        let expected = query.page(0, 20, &cancel).unwrap();
        assert_eq!(
            expected
                .iter()
                .map(|c| c.subject.as_str())
                .collect::<Vec<_>>(),
            ["merge", "main", "side tip", "side base", "Initial"],
        );
        assert_eq!(expected[1].author_email, "author@example.invalid");
        assert_eq!(expected[1].timestamp, 1_700_000_400);
        let recent = HistoryQuery::recent_local(&tree, &[], &cancel).unwrap();
        let main = recent
            .iter()
            .find(|commit| commit.subject == "main")
            .unwrap();
        assert_eq!(main.author_email, expected[1].author_email);
        assert_eq!(main.timestamp, 1_700_000_100);

        let read = |pager: &mut HistoryPager, offset, limit| {
            pager
                .read(offset, limit)
                .unwrap()
                .recv_blocking()
                .unwrap()
                .unwrap()
        };
        let mut pager = HistoryPager::start(query.clone(), 1).unwrap();
        assert_eq!(read(&mut pager, 1, 1), &expected[1..2]);
        fixture.git(repo, ["commit", "--allow-empty", "-m", "branch moved"]);
        assert_eq!(read(&mut pager, 2, 1), &expected[2..3]);
        drop(pager);

        let mut resumed = HistoryPager::start(query, 3).unwrap();
        assert_eq!(read(&mut resumed, 3, 10), &expected[3..]);
    }

    #[test]
    fn idle_cursor_releases_its_git_walk() {
        let fixture = GitFixture::new();
        let tree = Worktree::discover(&fixture.repo).unwrap();
        let cancel = AtomicBool::new(false);
        let query = HistoryQuery::resolve(&tree, HistoryFilter::default(), 0, &cancel).unwrap();
        let (requests, input) = mpsc::sync_channel(1);
        let (output, result) = async_channel::bounded(1);
        assert!(requests.try_send(PageRequest { limit: 1, output }).is_ok());
        thread::scope(|scope| {
            let (finished, exit) = mpsc::channel();
            scope.spawn(move || {
                HistoryPager::serve(&query, 0, &cancel, input, Duration::from_millis(50));
                finished.send(()).unwrap();
            });
            let first = result.recv_blocking().unwrap().unwrap();
            assert_eq!(first[0].subject, "Initial");
            let stopped = exit.recv_timeout(Duration::from_secs(3));
            drop(requests);
            assert!(stopped.is_ok());
        });
    }
}
