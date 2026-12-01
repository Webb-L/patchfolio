use super::{
    GitError, Mode,
    changes::{ChangeList, Side},
    diff::FileStatus,
    execute,
    history::{Commit, HeadOperation, HistoryQuery, head_reflog, oid, peel_commit},
    operations::operation_in_progress,
    refs::{branch_key, current_branch},
    repository::{Worktree, git_string},
};
use std::{
    ffi::{OsStr, OsString},
    io,
    sync::atomic::AtomicBool,
};

pub(crate) struct ChangeCounts {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicts: usize,
    pub operation: Result<bool, GitError>,
}

impl ChangeCounts {
    pub fn read(tree: &Worktree, list: &ChangeList) -> Self {
        let staged = list.files(Side::Staged);
        let conflicts = staged
            .iter()
            .filter(|f| f.file().status == FileStatus::Unmerged)
            .count();
        let (mut unstaged, mut untracked) = (0, 0);
        for file in list.files(Side::Unstaged) {
            if file.is_untracked() {
                untracked += 1;
            } else if file.file().status != FileStatus::Unmerged {
                unstaged += 1;
            }
        }
        Self {
            staged: staged.len() - conflicts,
            unstaged,
            untracked,
            conflicts,
            operation: operation_in_progress(tree),
        }
    }
}

pub(crate) enum SyncStatus {
    NoUpstream,
    Missing(Option<OsString>),
    Compared {
        upstream: OsString,
        ahead: u64,
        behind: u64,
    },
}

pub(crate) struct WorktreeActivity {
    pub sync: Result<SyncStatus, GitError>,
    pub operations: Result<Vec<HeadOperation>, GitError>,
    pub detached: Option<String>,
}

impl WorktreeActivity {
    pub fn read(tree: &Worktree, cancel: &AtomicBool) -> Self {
        let mut detached = None;
        let sync = match current_branch(tree, Mode::BackgroundRead(cancel)) {
            Ok(Some(branch)) => compare_upstream(tree, &branch, cancel),
            Ok(None) => peel_commit(&tree.root_path, "HEAD", cancel).map(|head| {
                detached = head;
                SyncStatus::NoUpstream
            }),
            Err(error) => Err(error),
        };
        Self {
            sync,
            operations: head_reflog(tree, cancel),
            detached,
        }
    }
}

pub(crate) fn recent_commits(
    tree: &Worktree,
    detached: &[String],
    cancel: &AtomicBool,
) -> Result<Vec<Commit>, GitError> {
    HistoryQuery::recent_local(tree, detached, cancel)
}

fn compare_upstream(
    tree: &Worktree,
    branch: &OsStr,
    cancel: &AtomicBool,
) -> Result<SyncStatus, GitError> {
    let cwd = &tree.root_path;
    let mode = Mode::BackgroundRead(cancel);
    let args = [
        OsStr::new("for-each-ref"),
        OsStr::new("--format=%(refname)%00%(objectname)%00%(upstream)"),
        OsStr::new("--"),
        branch,
    ];
    let refs = execute(cwd, &args, mode, |_| {})?.checked()?;
    let pair = refs.split(|&b| b == b'\n').find_map(|line| {
        let mut fields = line.splitn(3, |&b| b == 0);
        if fields.next()? != branch.as_encoded_bytes() {
            return None;
        }
        Some((fields.next()?, fields.next()?))
    });
    let Some((head, upstream)) = pair.filter(|(_, upstream)| !upstream.is_empty()) else {
        let key = branch_key(branch, ".merge");
        let config = execute(
            cwd,
            &["config".as_ref(), "--get".as_ref(), &key],
            mode,
            |_| {},
        )?;
        return if config.status.code() == Some(1) || config.checked()?.trim_ascii().is_empty() {
            Ok(SyncStatus::NoUpstream)
        } else {
            Ok(SyncStatus::Missing(None))
        };
    };
    let upstream = git_string(upstream)?;
    let exists = execute(
        cwd,
        &["show-ref".as_ref(), "--exists".as_ref(), &upstream],
        mode,
        |_| {},
    )?;
    if exists.status.code() == Some(2) {
        return Ok(SyncStatus::Missing(Some(upstream)));
    }
    exists.checked()?;
    let mut range = OsString::from(oid(head)?);
    range.push("...");
    range.push(&upstream);
    let counts = execute(
        cwd,
        &[
            "rev-list".as_ref(),
            "--left-right".as_ref(),
            "--count".as_ref(),
            &range,
            "--".as_ref(),
        ],
        mode,
        |_| {},
    )?
    .checked()?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Git sync count");
    let (ahead, behind) = std::str::from_utf8(&counts)
        .ok()
        .and_then(|output| output.trim_end().split_once('\t'))
        .ok_or_else(invalid)?;
    Ok(SyncStatus::Compared {
        upstream,
        ahead: ahead.parse().map_err(|_| invalid())?,
        behind: behind.parse().map_err(|_| invalid())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{history::commit_detail, support::GitFixture};
    use std::fs;

    #[test]
    fn compares_only_local_refs_and_distinguishes_upstream_states() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let tree = Worktree::discover(root).unwrap();
        let stop = AtomicBool::default();
        let sync = || WorktreeActivity::read(&tree, &stop).sync.unwrap();
        assert!(matches!(sync(), SyncStatus::NoUpstream));
        fixture.git(root, ["remote", "add", "origin", "missing-remote.git"]);
        fixture.git(root, ["config", "branch.main.remote", "origin"]);
        fixture.git(root, ["config", "branch.main.merge", "refs/heads/main"]);
        assert!(matches!(sync(), SyncStatus::Missing(Some(_))));
        let upstream = "refs/remotes/origin/main";
        fixture.git(root, ["update-ref", upstream, "HEAD"]);
        let counts = || match sync() {
            SyncStatus::Compared { ahead, behind, .. } => (ahead, behind),
            _ => panic!("expected a valid local comparison"),
        };
        assert_eq!(counts(), (0, 0));
        fixture.git(root, ["commit", "--allow-empty", "-m", "local change"]);
        assert_eq!(counts(), (1, 0));
        let remote = fixture.git(
            root,
            [
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "advance upstream",
            ],
        );
        let remote = std::str::from_utf8(&remote).unwrap().trim();
        fixture.git(root, ["update-ref", upstream, remote]);
        assert_eq!(counts(), (0, 1));
        fixture.git(root, ["commit", "--allow-empty", "-m", "diverge"]);
        assert_eq!(counts(), (1, 1));
        fixture.git(root, ["update-ref", "-d", upstream]);
        assert!(matches!(sync(), SyncStatus::Missing(Some(_))));
    }

    #[test]
    fn local_commits_include_side_branches_and_open_detached_heads_once() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let linked = fixture.add_worktree("linked");
        fixture.git(root, ["switch", "-c", "side"]);
        fixture.git(root, ["commit", "--allow-empty", "-m", "side branch"]);
        fixture.git(root, ["switch", "main"]);
        fixture.git(root, ["branch", "same-commit", "side"]);
        fixture.git(&linked, ["commit", "--allow-empty", "-m", "detached only"]);
        let detached = fixture.git(&linked, ["rev-parse", "HEAD"]);
        let detached = std::str::from_utf8(&detached).unwrap().trim();
        fixture.git(&linked, ["switch", "--detach", "HEAD^"]);
        fixture.git(&linked, ["switch", "--detach", detached]);
        let remote_only = fixture.git(
            root,
            [
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "remote only",
            ],
        );
        let remote_only = std::str::from_utf8(&remote_only).unwrap().trim();
        fixture.git(
            root,
            ["update-ref", "refs/remotes/origin/main", remote_only],
        );
        fixture.git(root, ["tag", "remote-tag", remote_only]);

        let stop = AtomicBool::default();
        let linked = Worktree::discover(&linked).unwrap();
        let activity = WorktreeActivity::read(&linked, &stop);
        let detached = activity.detached.unwrap();
        let operations = activity.operations.unwrap();
        assert!(operations[0].subject.starts_with("checkout:"));
        assert_eq!(operations[0].id, detached);
        assert!(operations[0].timestamp > 0);

        let tree = Worktree::discover(root).unwrap();
        let commits = recent_commits(&tree, &[detached.clone(), detached.clone()], &stop).unwrap();
        assert_eq!(commits.len(), 3);
        assert!(commits.iter().any(|c| c.subject == "side branch"));
        assert!(commits.iter().any(|c| c.id == detached));
        assert_eq!(
            commit_detail(&tree, &detached, &stop)
                .unwrap()
                .commit
                .subject,
            "detached only"
        );
        assert!(!commits.iter().any(|c| c.id == remote_only));
    }

    #[test]
    fn counts_both_sides_of_an_edit_and_recognizes_a_pending_operation() {
        let fixture = GitFixture::new();
        let root = &fixture.repo;
        let tree = Worktree::discover(root).unwrap();
        fs::write(root.join("file"), "first\n").unwrap();
        fixture.git(root, ["add", "file"]);
        fs::write(root.join("file"), "second\n").unwrap();
        fs::write(root.join("untracked"), "new\n").unwrap();
        let head = fixture.git(root, ["rev-parse", "HEAD"]);
        fs::write(tree.git_dir.join("MERGE_HEAD"), head).unwrap();
        let list = ChangeList::read(&tree, &AtomicBool::default()).unwrap();
        let counts = ChangeCounts::read(&tree, &list);
        assert_eq!(
            (
                counts.staged,
                counts.unstaged,
                counts.untracked,
                counts.conflicts
            ),
            (1, 1, 1, 0)
        );
        assert!(counts.operation.unwrap());
    }
}
