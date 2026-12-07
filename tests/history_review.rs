mod support;

use patchfolio::git::GitError;
use patchfolio::git::diff::{Comparison, Endpoint, FileDiff, FileStatus};
use patchfolio::git::history::{self, Commit, HistoryFilter, HistoryQuery};
use patchfolio::git::repository::Worktree;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use support::GitFixture;

fn resolve(tree: &Worktree, filter: HistoryFilter, generation: u64) -> HistoryQuery {
    HistoryQuery::resolve(tree, filter, generation, &AtomicBool::new(false)).unwrap()
}

fn commits(query: &HistoryQuery, generation: u64) -> Vec<Commit> {
    let mut rows = Vec::new();
    query
        .stream(2, &AtomicBool::new(false), |page| {
            assert_eq!(page.generation, generation);
            assert!((1..=2).contains(&page.commits.len()));
            rows.extend(page.commits);
        })
        .unwrap();
    rows
}

fn revision(fixture: &GitFixture, name: &str) -> String {
    String::from_utf8(fixture.git(&fixture.repo, ["rev-parse", name]))
        .unwrap()
        .trim_end()
        .into()
}

fn commit(fixture: &GitFixture, subject: &str, day: u32, author: &str) -> String {
    let date = format!("2024-02-{day:02}T12:00:00Z");
    let output = fixture
        .command(&fixture.repo)
        .args(["commit", "--allow-empty", "-m", subject])
        .env("GIT_AUTHOR_NAME", author)
        .env("GIT_AUTHOR_EMAIL", format!("author-{day}@example.invalid"))
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    revision(fixture, "HEAD")
}

#[test]
fn fork_merge_filters_snapshot_and_detail() {
    let f = GitFixture::new();
    let common = revision(&f, "HEAD");
    f.git(&f.repo, ["switch", "-c", "side"]);
    fs::write(f.repo.join("topic"), b"side").unwrap();
    f.git(&f.repo, ["add", "--", "topic"]);
    let side = commit(&f, "side [needle]\n\nBody with detail.", 3, "Guest [A]");
    f.git(&f.repo, ["tag", "-a", "side-tag", "-m", "tag"]);
    f.git(&f.repo, ["switch", "main"]);
    let main = commit(&f, "main only", 5, "Main Author");
    f.git(&f.repo, ["merge", "--no-ff", "-m", "join", "side"]);
    f.git(
        &f.repo,
        ["tag", "-a", "nested-tag", "-m", "nested", "side-tag"],
    );
    f.git(&f.repo, ["tag", "blob-tag", "HEAD:topic"]);
    let merge = revision(&f, "HEAD");
    let linked = f.add_worktree("linked tree");
    fs::create_dir(linked.join("nested")).unwrap();
    let tree = Worktree::discover(&linked.join("nested")).unwrap();
    let query = resolve(&tree, HistoryFilter::default(), 1);
    let all = commits(&query, 1);
    assert_eq!(all.len(), 4);
    assert_eq!(all[0].id, merge);
    assert_eq!(all[0].parents, [main.clone(), side.clone()]);
    assert_eq!(
        all.iter()
            .find(|commit| commit.id == side)
            .unwrap()
            .author_email,
        "author-3@example.invalid"
    );
    assert!(
        query
            .references()
            .iter()
            .any(|r| r.name == "refs/tags/side-tag" && r.commit_id == side)
    );
    assert!(
        query
            .references()
            .iter()
            .any(|r| r.name == "refs/tags/nested-tag" && r.commit_id == side)
    );
    assert!(
        !query
            .references()
            .iter()
            .any(|r| r.name == "refs/tags/blob-tag")
    );
    let detail = history::commit_detail(&tree, &side, &AtomicBool::new(false)).unwrap();
    assert_eq!(detail.commit.parents, std::slice::from_ref(&common));
    assert_eq!(detail.commit.author, "Guest [A]");
    assert_eq!(detail.email, "author-3@example.invalid");
    assert_eq!(detail.commit.author_email, detail.email);
    assert!(detail.message.contains("\n\nBody with detail."));
    for filter in [
        HistoryFilter {
            author: "guest [a]".into(),
            ..Default::default()
        },
        HistoryFilter {
            keyword: "[needle]".into(),
            ..Default::default()
        },
        HistoryFilter {
            since: "2024-02-03T00:00:00Z".into(),
            until: "2024-02-04T00:00:00Z".into(),
            ..Default::default()
        },
        HistoryFilter {
            path: Some("topic".into()),
            ..Default::default()
        },
    ] {
        let result = commits(&resolve(&tree, filter, 8), 8);
        assert_eq!(result.iter().map(|c| &c.id).collect::<Vec<_>>(), [&side]);
    }
    let old = resolve(
        &tree,
        HistoryFilter {
            refs: vec!["refs/heads/side".into()],
            ..Default::default()
        },
        9,
    );
    assert_eq!(old.root_commit_ids(), std::slice::from_ref(&side));
    f.git(&f.repo, ["branch", "-f", "side", &merge]);
    assert_eq!(
        commits(&old, 9)
            .into_iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        [side, common]
    );
    let new = resolve(
        &tree,
        HistoryFilter {
            refs: vec!["refs/heads/side".into()],
            ..Default::default()
        },
        10,
    );
    assert_eq!(new.root_commit_ids(), [merge]);
}

#[test]
fn history_selection_keeps_file_and_ordered_diff_endpoints_when_the_branch_moves() {
    let f = GitFixture::new();
    #[cfg(target_os = "linux")]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(OsStr::from_bytes(b"-[ab] review\t\n\xff"))
    };
    #[cfg(not(target_os = "linux"))]
    let path = Path::new("-[ab] 审阅");
    for (day, text) in [(1, "before"), (2, "middle"), (3, "after")] {
        fs::write(f.repo.join(path), format!("{text}\n")).unwrap();
        f.git(
            &f.repo,
            [OsStr::new("add"), OsStr::new("--"), path.as_os_str()],
        );
        commit(&f, text, day, "Reviewer");
    }
    f.git(&f.repo, ["branch", "review"]);
    let tree = Worktree::discover(&f.repo).unwrap();
    let filter = HistoryFilter {
        refs: vec!["refs/heads/review".into()],
        path: Some(path.to_owned()),
        ..Default::default()
    };
    let rows = commits(&resolve(&tree, filter.clone(), 17), 17);
    let [newest, parent, oldest] = rows.as_slice() else {
        panic!("expected three file revisions")
    };
    let cancel = AtomicBool::new(false);
    let endpoint = |row: &Commit| Endpoint::Revision(row.id.as_str().into());
    let single = Comparison::for_commit(&tree, newest.id.as_ref(), &cancel).unwrap();
    let pair = Comparison::between(&tree, endpoint(oldest), endpoint(newest), &cancel).unwrap();

    f.git(&f.repo, ["branch", "-f", "review", &oldest.id]);
    let refreshed = commits(&resolve(&tree, filter, 18), 18);
    assert_eq!(refreshed.as_slice(), std::slice::from_ref(oldest));
    let mut swapped = pair.clone();
    swapped.swap();
    for (comparison, base, target) in [
        (&single, parent, newest),
        (&pair, oldest, newest),
        (&swapped, newest, oldest),
    ] {
        assert_eq!(comparison.endpoints(), (&endpoint(base), &endpoint(target)));
        let files = comparison.files(&cancel).unwrap();
        let [file] = files.as_slice() else {
            panic!("expected the selected file")
        };
        assert_eq!(file.path, path);
        assert_eq!(file.status, FileStatus::Modified);
        let FileDiff::Text(hunks) = comparison.file_diff(file, &cancel).unwrap() else {
            panic!("expected text")
        };
        let [hunk] = hunks.as_slice() else {
            panic!("expected one hunk")
        };
        let [removed, added] = hunk.lines.as_slice() else {
            panic!("expected a replacement")
        };
        assert_eq!((removed.old_number, removed.new_number), (Some(1), None));
        assert_eq!((added.old_number, added.new_number), (None, Some(1)));
        assert_eq!(removed.content, base.subject.as_bytes());
        assert_eq!(added.content, target.subject.as_bytes());
    }
}

#[test]
fn renamed_file_history_and_line_blame_keep_native_identity() {
    let f = GitFixture::new();
    #[cfg(target_os = "linux")]
    let old = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(b"-old \xff\t\n"))
    };
    #[cfg(not(target_os = "linux"))]
    let old = PathBuf::from("-old 文件");
    let new = Path::new("-new [literal] 文件.txt");
    fs::write(f.repo.join(&old), b"unchanged line\nsecond line\n").unwrap();
    f.git(
        &f.repo,
        [OsStr::new("add"), OsStr::new("--"), old.as_os_str()],
    );
    let initial = commit(&f, "original", 1, "First");
    f.git(
        &f.repo,
        [
            OsStr::new("mv"),
            OsStr::new("--"),
            old.as_os_str(),
            new.as_os_str(),
        ],
    );
    let rename = commit(&f, "rename", 2, "Renamer");
    fs::write(f.repo.join(new), b"unchanged line\nmodified\n").unwrap();
    f.git(
        &f.repo,
        [OsStr::new("add"), OsStr::new("--"), new.as_os_str()],
    );
    let edit = commit(&f, "edit", 3, "Editor");
    let tree = Worktree::discover(&f.repo).unwrap();
    let file = HistoryQuery::for_file(&tree, &edit, new, 41).unwrap();
    assert_eq!(
        commits(&file, 41)
            .into_iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        [edit.clone(), rename, initial.clone()]
    );
    let lines = history::blame(&tree, &edit, new, &AtomicBool::new(false)).unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        (&lines[0].commit_id, &lines[0].original_path),
        (&initial, &old)
    );
    assert_eq!(
        (
            lines[0].author.as_str(),
            lines[0].timestamp,
            lines[0].line_number
        ),
        ("First", 1_706_788_800, 1)
    );
    assert_eq!(lines[1].commit_id, edit);
    assert_eq!(lines[1].author, "Editor");
    assert_eq!(lines[0].author_email, "author-1@example.invalid");
    assert_eq!(lines[1].author_email, "author-3@example.invalid");
    assert_eq!(lines[1].content, b"modified");
}

#[test]
fn worktree_blame_attributes_the_editor_snapshot_not_the_saved_file() {
    let f = GitFixture::new();
    f.git(&f.repo, ["config", "core.autocrlf", "true"]);
    let path = Path::new("-editor [literal] 文件.txt");
    fs::write(f.repo.join(path), b"\xef\xbb\xbfunchanged\r\nold\r\n").unwrap();
    f.git(&f.repo, ["add", "--", path.to_str().unwrap()]);
    let id = commit(&f, "baseline", 1, "Original Author");
    let tree = Worktree::discover(&f.repo).unwrap();
    fs::write(f.repo.join(path), b"disk contents").unwrap();
    let cancel = AtomicBool::new(false);
    let contents = b"\xef\xbb\xbfunchanged\r\nreplacement\r\ninserted";
    let lines = history::blame_contents(&tree, path, contents, &cancel).unwrap();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].commit_id, id);
    assert_eq!(lines[0].author, "Original Author");
    assert_eq!(lines[0].author_email, "author-1@example.invalid");
    assert_eq!(lines[0].timestamp, 1_706_788_800);
    for (index, line) in lines[1..].iter().enumerate() {
        assert_eq!(line.line_number, index + 2);
        assert!(line.commit_id.bytes().all(|byte| byte == b'0'));
    }
    assert_eq!(lines[2].content, b"inserted");
    let with_literal_cr = history::blame_contents(&tree, path, b"literal\r", &cancel).unwrap();
    assert_eq!(with_literal_cr[0].content, b"literal\r");
    assert_eq!(fs::read(f.repo.join(path)).unwrap(), b"disk contents");

    let new_file = "new.txt";
    fs::write(f.repo.join(new_file), b"staged\n").unwrap();
    f.git(&f.repo, ["add", "--", new_file]);
    assert!(
        history::blame_contents(&tree, Path::new(new_file), b"staged\n", &cancel).unwrap()[0]
            .commit_id
            .bytes()
            .all(|byte| byte == b'0')
    );

    fs::write(f.repo.join(".gitattributes"), b"*.txt filter=guard\n").unwrap();
    f.git(&f.repo, ["config", "filter.guard.clean", "exit 97"]);
    f.git(&f.repo, ["config", "filter.guard.required", "true"]);
    assert!(
        history::blame_contents(&tree, path, contents, &cancel)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn replacement_reaps_the_old_query_while_its_first_page_is_in_flight() {
    let f = GitFixture::new();
    let tree = Worktree::discover(&f.repo).unwrap();
    commit(&f, "second", 2, "Dev");
    let query = resolve(&tree, HistoryFilter::default(), 7);
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (sent, received) = std::sync::mpsc::channel();
        let (resume, blocked) = std::sync::mpsc::channel();
        let flag = &cancel;
        let old = scope.spawn(move || {
            query.stream(1, flag, move |page| {
                sent.send(page).unwrap();
                blocked.recv().unwrap();
            })
        });
        let delayed = received.recv().unwrap();
        let next = resolve(
            &tree,
            HistoryFilter {
                keyword: "second".into(),
                ..Default::default()
            },
            8,
        );
        cancel.store(true, Ordering::Release);
        resume.send(()).unwrap();
        drop(resume);
        let rows = commits(&next, 8);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject, "second");
        assert_eq!(delayed.generation, 7);
        assert!(matches!(old.join().unwrap(), Err(GitError::Cancelled)));
        assert!(received.try_recv().is_err());
    });
    assert!(matches!(
        HistoryQuery::resolve(&tree, HistoryFilter::default(), 8, &cancel),
        Err(GitError::Cancelled)
    ));
}

#[test]
fn unborn_and_unmatched_history_finish_without_pages() {
    let f = GitFixture::new();
    let tree = Worktree::discover(&f.repo).unwrap();
    f.git(
        &f.repo,
        ["init", "--object-format=sha256", "-b", "fresh", "unborn"],
    );
    let empty = Worktree::discover(&f.repo.join("unborn")).unwrap();
    let empty_query = resolve(&empty, HistoryFilter::default(), 8);
    assert!(empty_query.root_commit_ids().is_empty());
    assert!(commits(&empty_query, 8).is_empty());
    f.git(
        &empty.root_path,
        [
            "-c",
            "user.name=New",
            "-c",
            "user.email=new@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "first",
        ],
    );
    let born = resolve(&empty, HistoryFilter::default(), 9);
    assert_eq!(born.root_commit_ids()[0].len(), 64);
    assert_eq!(commits(&born, 9)[0].id, born.root_commit_ids()[0]);
    assert!(commits(&empty_query, 8).is_empty());
    let no_matches = resolve(
        &tree,
        HistoryFilter {
            keyword: "absent".into(),
            ..Default::default()
        },
        9,
    );
    assert!(commits(&no_matches, 9).is_empty());
}

#[test]
fn hundred_thousand_commits_match_one_walk_while_the_branch_moves() {
    let f = GitFixture::new();
    let mut import = f
        .command(&f.repo)
        .args(["-c", "gc.auto=0", "fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = BufWriter::new(import.stdin.take().unwrap());
        for i in 0..100_000 {
            writeln!(input, "commit refs/heads/scale\ncommitter Scale <scale@example.invalid> {} +0000\ndata {}\n{i}", 1_700_000_000 + i, i.to_string().len()).unwrap();
        }
        input.flush().unwrap();
    }
    let imported = import.wait_with_output().unwrap();
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let tree = Worktree::discover(&f.repo).unwrap();
    let scale = HistoryFilter {
        refs: vec!["refs/heads/scale".into()],
        ..Default::default()
    };
    let query = resolve(&tree, scale.clone(), 100);
    let filtered = resolve(
        &tree,
        HistoryFilter {
            keyword: "999".into(),
            ..scale
        },
        101,
    );
    let expected = f.git(
        &f.repo,
        ["rev-list", "--topo-order", &query.root_commit_ids()[0]],
    );
    let mut actual = Vec::with_capacity(expected.len());
    let start = Instant::now();
    let mut count = 0;
    query
        .stream(128, &AtomicBool::new(false), |page| {
            assert_eq!(page.generation, 100);
            if count == 0 {
                assert_eq!(page.commits.len(), 128);
                eprintln!("first page in {:?}", start.elapsed());
                f.git(&f.repo, ["branch", "-f", "scale", "main"]);
            }
            for commit in page.commits {
                actual.extend_from_slice(commit.id.as_bytes());
                actual.push(b'\n');
                count += 1;
            }
        })
        .unwrap();
    eprintln!("all pages in {:?}", start.elapsed());
    assert_eq!(count, 100_000);
    assert!(
        actual == expected,
        "paged IDs differ from the pinned Git revision walk"
    );
    let expected = String::from_utf8(f.git(
        &f.repo,
        [
            "rev-list",
            "--topo-order",
            "--fixed-strings",
            "--grep=999",
            &query.root_commit_ids()[0],
        ],
    ))
    .unwrap();
    assert!(expected.lines().count() > 128);
    let filtered_rows = commits(&filtered, 101);
    assert!(
        filtered_rows
            .iter()
            .map(|c| c.id.as_str())
            .eq(expected.lines())
    );
}
