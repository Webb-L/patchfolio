use super::{EntryKind, FilePreview, FileScope, SearchMode};
use crate::git::repository::{RefreshQueue, Worktree};
use crate::git::support::GitFixture;
use std::fs;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

fn scope(root: &Path, worktrees: Vec<Worktree>) -> (FileScope, RefreshQueue) {
    let (refresh, _) = RefreshQueue::channel();
    (
        FileScope::new(root.into(), worktrees, refresh.clone()).unwrap(),
        refresh,
    )
}

#[test]
fn oversized_text_uses_a_bounded_read_only_preview() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (scope, _) = scope(root, Vec::new());
    let path = Path::new("wide.md");
    fs::write(root.join(path), format!("开头 {}", "界".repeat(10_000))).unwrap();
    let FilePreview::Large(Some(excerpt)) = scope.preview(path).unwrap() else {
        panic!("a long line should not reach the editor");
    };
    assert!(excerpt.starts_with("开头 "));
    assert!(excerpt.chars().count() > 240);
    assert!(excerpt.len() <= 8 * 1024);
    assert!(scope.text(path).unwrap().is_none());

    let path = Path::new("large.log");
    fs::write(root.join(path), "log line with detail\n".repeat(80_000)).unwrap();
    let FilePreview::Large(Some(excerpt)) = scope.preview(path).unwrap() else {
        panic!("a large file should expose a bounded excerpt");
    };
    assert_eq!(excerpt.lines().count(), 64);
    assert!(excerpt.lines().all(|line| line == "log line with detail"));
}

#[test]
fn rejected_oversized_edit_preserves_disk_contents() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (scope, _) = scope(root, Vec::new());
    let path = Path::new("sample.txt");
    fs::write(root.join(path), b"original\r\n").unwrap();
    let original = scope.text(path).unwrap().unwrap();
    let error = scope
        .save(path, &original, &"a".repeat(20_000))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert_eq!(fs::read(root.join(path)).unwrap(), b"original\r\n");
}

#[test]
fn file_management_keeps_colliding_targets_and_protected_subtrees() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (scope, _) = scope(root, Vec::new());
    scope.create(Path::new("folder"), true).unwrap();
    scope.create(Path::new("folder/source"), false).unwrap();
    fs::write(root.join("folder/source"), "source").unwrap();
    fs::write(root.join("collision"), "target").unwrap();
    assert_eq!(
        scope
            .rename(Path::new("folder/source"), Path::new("collision"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists,
    );
    assert_eq!(fs::read(root.join("collision")).unwrap(), b"target");
    scope
        .copy(Path::new("folder"), Path::new("copied"))
        .unwrap();
    assert_eq!(fs::read(root.join("copied/source")).unwrap(), b"source");
    assert!(!fs::read_dir(root).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".patchfolio-")
    }));
    scope
        .rename(Path::new("copied/source"), Path::new("moved"))
        .unwrap();
    assert_eq!(fs::read(root.join("moved")).unwrap(), b"source");
    assert!(
        scope
            .copy(Path::new("folder"), Path::new("folder/recursive"))
            .is_err()
    );
    assert!(scope.create(Path::new("../escape"), false).is_err());
    fs::write(root.join("folder/.git"), "gitdir: elsewhere").unwrap();
    assert!(
        scope
            .rename(Path::new("folder"), Path::new("moved-folder"))
            .is_err()
    );
    assert!(
        scope
            .copy(Path::new("folder"), Path::new("other-folder"))
            .is_err()
    );
    assert!(scope.text(Path::new("folder/.git")).is_err());
    fs::create_dir_all(root.join("bare/.git/objects")).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    assert!(FileScope::new(root.join("bare/.git/objects"), Vec::new(), refresh).is_err());
    let error = scope
        .trash_with(Path::new("moved"), |_| {
            Err(io::Error::other("recycle unavailable"))
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "recycle unavailable");
    assert_eq!(fs::read(root.join("moved")).unwrap(), b"source");
}

#[test]
fn concurrent_creation_cannot_overwrite_the_same_path() {
    let directory = tempfile::tempdir().unwrap();
    let (scope, _) = scope(directory.path(), Vec::new());
    let (first, second) = std::thread::scope(|thread| {
        let first = thread.spawn(|| scope.create(Path::new("same.txt"), false));
        let second = thread.spawn(|| scope.create(Path::new("same.txt"), false));
        (first.join().unwrap(), second.join().unwrap())
    });
    let error = match (first, second) {
        (Ok(()), Err(error)) | (Err(error), Ok(())) => error,
        result => panic!("expected exactly one successful creation: {result:?}"),
    };
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn saving_detects_same_size_write_and_preserves_bom_and_line_endings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let path = Path::new("doc.txt");
    fs::write(root.join(path), b"\xef\xbb\xbfline 1\r\nline 2\nline 3\r\n").unwrap();
    let (scope, _) = scope(root, Vec::new());
    let doc = scope.text(path).unwrap().unwrap();
    assert_eq!(doc.text, "line 1\nline 2\nline 3\n");
    let doc = scope.save(path, &doc, "line a\nline 2\nline 3").unwrap();
    let saved = b"\xef\xbb\xbfline a\r\nline 2\nline 3";
    assert_eq!(fs::read(root.join(path)).unwrap(), saved);
    assert!(doc.same_snapshot(&scope.text(path).unwrap().unwrap()));

    let file = fs::OpenOptions::new()
        .write(true)
        .open(root.join(path))
        .unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    let external = b"\xef\xbb\xbfline b\r\nline 2\nline 3";
    fs::write(root.join(path), external).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    drop(file);
    assert!(scope.save(path, &doc, "draft").is_err());
    assert_eq!(fs::read(root.join(path)).unwrap(), external);

    fs::write(root.join("binary"), [0, 255]).unwrap();
    assert!(scope.text(Path::new("binary")).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn links_and_replaced_roots_refuse_file_operations() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("root");
    let outside = directory.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("data"), "outside").unwrap();
    symlink(&outside, root.join("link")).unwrap();
    symlink(outside.join("data"), root.join("file-link")).unwrap();
    fs::write(root.join("draft"), "old").unwrap();
    let (scope, _) = scope(&root, Vec::new());
    let draft = scope.text(Path::new("draft")).unwrap().unwrap();
    assert!(
        scope
            .entries(Path::new(""), None)
            .unwrap()
            .iter()
            .any(|entry| entry.path == Path::new("link") && entry.kind == EntryKind::Link)
    );
    assert!(scope.entries(Path::new("link"), None).is_err());
    let mut directories = Vec::new();
    scope
        .list_tree(
            &AtomicBool::new(false),
            |_| true,
            |path, _| directories.push(path),
        )
        .unwrap();
    assert_eq!(directories, [PathBuf::new()]);
    assert!(scope.text(Path::new("file-link")).is_err());
    assert!(scope.create(Path::new("link/escape"), false).is_err());

    let previous = directory.path().join("previous-root");
    fs::rename(&root, &previous).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("draft"), "new").unwrap();
    assert!(scope.save(Path::new("draft"), &draft, "updated").is_err());
    assert_eq!(fs::read(root.join("draft")).unwrap(), b"new");
    assert_eq!(fs::read(previous.join("draft")).unwrap(), b"old");
    assert_eq!(fs::read(outside.join("data")).unwrap(), b"outside");
}

#[cfg(windows)]
#[test]
fn junction_cannot_be_used_as_a_parent_or_open_target() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("root");
    let outside = directory.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("data"), "outside").unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(root.join("junction"))
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "test could not create junction");
    let (scope, _) = scope(&root, Vec::new());
    assert_eq!(
        scope.entry(Path::new("junction")).unwrap().kind,
        EntryKind::Link
    );
    let entries = scope.entries(Path::new(""), None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, EntryKind::Link);
    assert!(scope.preview(Path::new("junction/data")).is_err());
    assert!(scope.resolve(Path::new("junction")).is_err());
    assert!(scope.create(Path::new("junction/escape"), false).is_err());
    assert_eq!(fs::read(outside.join("data")).unwrap(), b"outside");
}

#[test]
fn search_and_replace_are_scoped_cancelable_and_do_not_touch_the_git_index() {
    let fixture = GitFixture::new();
    let first = fixture.repo.join("sample.txt");
    fs::write(&first, "é needle\nsecond needle\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--", "sample.txt"]);
    let before_index = fs::read(fixture.repo.join(".git/index")).unwrap();
    let linked = fixture.add_worktree("linked");
    fs::write(linked.join("sample.txt"), "needle linked\n").unwrap();
    fs::create_dir(fixture.root().join("plain")).unwrap();
    fs::write(fixture.root().join("plain/sample.txt"), "needle plain\n").unwrap();
    fs::write(fixture.repo.join(".ignore"), "out.log\n").unwrap();
    fs::write(fixture.repo.join("out.log"), "needle ignored\n").unwrap();
    let first_tree = Worktree::discover(&fixture.repo).unwrap();
    let trees = vec![first_tree.clone(), Worktree::discover(&linked).unwrap()];
    let (project, refresh) = scope(fixture.root(), trees.clone());
    let cancel = AtomicBool::new(false);
    let mut hits = Vec::new();
    project
        .search("needle", SearchMode::Content, false, &cancel, |hit| {
            hits.push(hit);
            true
        })
        .unwrap();
    assert_eq!(hits.len(), 4);
    let hit = hits
        .iter()
        .find(|hit| hit.path == Path::new("repo/sample.txt") && hit.line == Some(1))
        .unwrap();
    assert_eq!((hit.column, hit.snippet.as_str()), (Some(3), "é needle"));
    assert!(hit.is_current(&project).unwrap());

    let (only_linked, _) = scope(&linked, trees);
    assert!(!hit.is_current(&only_linked).unwrap());
    let names = AtomicBool::new(false);
    let mut paths = Vec::new();
    project
        .search("sample.txt", SearchMode::Names, true, &names, |item| {
            paths.push(item.path);
            names.store(true, Ordering::Release);
            true
        })
        .unwrap();
    assert_eq!(paths.len(), 1);
    let linked_hit = hits
        .iter()
        .find(|hit| hit.path == Path::new("linked/sample.txt"))
        .unwrap();
    let good = project.preview_replace(hit, "needle", "changed").unwrap();
    let stale = project
        .preview_replace(linked_hit, "needle", "changed")
        .unwrap();
    assert!(
        only_linked
            .preview_replace(hit, "needle", "changed")
            .is_err()
    );
    assert!(good.diff.iter().any(|line| line == "+é changed"));
    fs::write(linked.join("sample.txt"), "needle latest\n").unwrap();
    assert!(
        project
            .preview_replace(linked_hit, "needle", "changed")
            .is_err()
    );
    assert!(project.apply_replacement(&stale).is_err());
    project.apply_replacement(&good).unwrap();
    assert_eq!(
        fs::read(fixture.repo.join(".git/index")).unwrap(),
        before_index
    );
    assert_eq!(
        fs::read(first).unwrap(),
        "é changed\nsecond changed\n".as_bytes()
    );
    assert_eq!(
        fs::read(linked.join("sample.txt")).unwrap(),
        b"needle latest\n"
    );
    assert_eq!(
        fs::read(fixture.root().join("plain/sample.txt")).unwrap(),
        b"needle plain\n"
    );
    assert_eq!(
        refresh.drain().worktrees.into_iter().collect::<Vec<_>>(),
        vec![first_tree]
    );
}

#[test]
fn content_search_finds_read_only_text_across_chunk_boundaries() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (scope, _) = scope(root, Vec::new());
    let path = root.join("big.log");
    let pad = "é".repeat((64 * 1024 - 8) / 2);
    let text = format!(
        "\u{feff}{pad}tail\r\nneedle界 and context\n{}",
        "more\r\n".repeat(210_000)
    );
    fs::write(&path, &text).unwrap();
    fs::write(root.join("binary.log"), format!("tail\r\nneedle界\0{text}")).unwrap();

    let cancel = AtomicBool::new(false);
    let mut hits = Vec::new();
    scope
        .search(
            "tail\nneedle界",
            SearchMode::Content,
            false,
            &cancel,
            |hit| {
                hits.push(hit);
                true
            },
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.path, Path::new("big.log"));
    assert_eq!(
        (hit.line, hit.column),
        (Some(1), Some(pad.chars().count() + 1))
    );
    assert!(hit.snippet.ends_with("tail"));
    assert!(hit.is_read_only());
    assert!(hit.is_current(&scope).unwrap());
    assert!(scope.preview_replace(hit, "tail", "changed").is_err());

    // Restore the mtime after an equal-length edit to exercise the bounded position check.
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start((3 + pad.len()) as u64)).unwrap();
    file.write_all(b"salt").unwrap();
    file.set_modified(before).unwrap();
    assert!(!hit.is_current(&scope).unwrap());
}

#[test]
fn content_search_finds_long_lines_and_many_lines_and_stops_after_a_hit() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (scope, _) = scope(root, Vec::new());
    let wide = format!("{}界needle after needle", "x".repeat(64 * 1024 - 1));
    fs::write(root.join("a-wide.txt"), wide).unwrap();
    fs::write(
        root.join("b-many.txt"),
        format!("{}é needle\r\n", "a\r\n".repeat(9_000)),
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let mut hits = Vec::new();
    scope
        .search("needle", SearchMode::Content, true, &cancel, |hit| {
            hits.push(hit);
            true
        })
        .unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().all(|hit| hit.is_read_only()));
    assert_eq!(
        (hits[0].line, hits[0].column),
        (Some(1), Some(64 * 1024 + 1))
    );
    assert!(hits[0].snippet.contains("界needle after"));
    assert_eq!(
        (hits[1].line, hits[1].column),
        (Some(1), Some(64 * 1024 + 14))
    );
    assert_eq!((hits[2].line, hits[2].column), (Some(9_001), Some(3)));
    assert_eq!(hits[2].snippet, "é needle");

    let mut observed = 0;
    scope
        .search("needle", SearchMode::Content, true, &cancel, |_| {
            observed += 1;
            cancel.store(true, Ordering::Release);
            true
        })
        .unwrap();
    assert_eq!(observed, 1);
}

#[test]
fn directory_listing_distinguishes_hidden_names_and_saved_ignore_rules() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    fs::write(
        root.join(".gitignore"),
        "build/\n!build/keep.txt\n*.tmp\nouter-only.txt\nnested/\n/root-only.log\n",
    )
    .unwrap();
    fs::write(
        root.join(".ignore"),
        ".hidden-ignored\nnotes.log\n!keep.tmp\nnested/ignore-everywhere\n",
    )
    .unwrap();
    fs::write(root.join(".dockerignore"), "docker-only.txt\n").unwrap();
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "local-exclude.log\n").unwrap();
    fs::create_dir(root.join("build")).unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    fixture.git(&root.join("nested"), ["init", "--template=", "-b", "main"]);
    fs::write(root.join("nested/.gitignore"), "/nested-only.log\n").unwrap();
    fs::create_dir(root.join("nested/sub")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    for name in [
        "plain.txt",
        ".hidden",
        ".hidden-ignored",
        "ignored.tmp",
        "keep.tmp",
        "notes.log",
        "root-only.log",
        "other/root-only.log",
        "docker-only.txt",
        "local-exclude.log",
        "build/keep.txt",
        "nested/outer-only.txt",
        "nested/nested-only.log",
        "nested/sub/nested-only.log",
        "nested/ignore-everywhere",
    ] {
        fs::write(root.join(name), "").unwrap();
    }
    let (scope, _) = scope(root, vec![Worktree::discover(root).unwrap()]);
    let statuses = |directory: &str| {
        scope
            .listed_entries(Path::new(directory), None)
            .unwrap()
            .into_iter()
            .map(|item| (item.entry.path, (item.hidden, item.ignored)))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let mut visited = Vec::new();
    scope
        .list_tree(
            &AtomicBool::new(false),
            |_| true,
            |path, entries| {
                let actual = entries
                    .into_iter()
                    .map(|item| (item.entry.path, (item.hidden, item.ignored)))
                    .collect::<std::collections::BTreeMap<_, _>>();
                assert_eq!(actual, statuses(path.to_str().unwrap()));
                visited.push(path);
            },
        )
        .unwrap();
    assert_eq!(
        visited,
        ["", "build", "nested", "nested/sub", "other"].map(PathBuf::from)
    );

    let cancel = AtomicBool::new(false);
    let mut visited_after_start = 0;
    scope
        .list_tree(
            &cancel,
            |_| true,
            |_, _| {
                visited_after_start += 1;
                cancel.store(true, Ordering::Release);
            },
        )
        .unwrap();
    assert_eq!(visited_after_start, 1);

    let top = statuses("");
    for (name, hidden, ignored) in [
        ("plain.txt", false, false),
        ("build", false, true),
        ("nested", false, true),
        (".hidden", true, false),
        (".hidden-ignored", true, true),
        ("ignored.tmp", false, true),
        ("keep.tmp", false, false),
        ("notes.log", false, true),
        ("root-only.log", false, true),
        ("docker-only.txt", false, false),
        ("local-exclude.log", false, true),
    ] {
        assert_eq!(top[Path::new(name)], (hidden, ignored), "{name}");
    }
    assert_eq!(
        statuses("build")[Path::new("build/keep.txt")],
        (false, true)
    );
    let nested = statuses("nested");
    assert_eq!(nested[Path::new("nested/outer-only.txt")], (false, false));
    assert_eq!(nested[Path::new("nested/nested-only.log")], (false, true));
    assert_eq!(nested[Path::new("nested/ignore-everywhere")], (false, true));
    assert_eq!(
        statuses("nested/sub")[Path::new("nested/sub/nested-only.log")],
        (false, false)
    );
    assert_eq!(
        statuses("other")[Path::new("other/root-only.log")],
        (false, false)
    );
    assert!(
        scope
            .listed_entries(Path::new(""), Some(&AtomicBool::new(true)))
            .unwrap()
            .is_empty()
    );

    #[cfg(any(windows, target_os = "macos"))]
    {
        let path = Path::new("plain.txt");
        let entry = scope.entry(path).unwrap();
        #[cfg(windows)]
        let (command, flag) = ("attrib", "+H");
        #[cfg(target_os = "macos")]
        let (command, flag) = ("chflags", "hidden");
        assert!(
            std::process::Command::new(command)
                .arg(flag)
                .arg(root.join(path))
                .status()
                .unwrap()
                .success()
        );
        assert!(entry.is_current(&scope).unwrap());
        assert_eq!(statuses("")[path], (true, false));
    }
}

#[test]
fn directory_listing_protects_a_git_directory_with_a_custom_name() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    fixture.git(
        root,
        [
            "init",
            "--template=",
            "--separate-git-dir",
            "metadata",
            "nested",
        ],
    );
    fs::write(root.join("metadata-neighbor"), "visible").unwrap();
    let tree = Worktree::discover(&root.join("nested")).unwrap();
    let (scope, _) = scope(root, vec![tree]);
    let entries = scope.listed_entries(Path::new(""), None).unwrap();
    assert!(
        !entries
            .iter()
            .any(|row| row.entry.path == Path::new("metadata"))
    );
    assert!(
        entries
            .iter()
            .any(|row| row.entry.path == Path::new("metadata-neighbor"))
    );
    assert!(scope.entries(Path::new("metadata/objects"), None).is_err());
}

#[test]
fn ignore_inspection_respects_drafts_parent_pruning_and_docker_rules() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    fs::create_dir(root.join("ignored")).unwrap();
    fs::write(root.join("ignored/keep.txt"), "needle").unwrap();
    fs::write(root.join(".gitignore"), "ignored/\n!ignored/keep.txt\n").unwrap();
    let tree = Worktree::discover(root).unwrap();
    let (scope, _) = scope(root, vec![tree]);
    let checked = scope
        .test_ignore(
            Path::new(".gitignore"),
            "ignored/\n!ignored/keep.txt\n!\n",
            Path::new("ignored/keep.txt"),
            false,
        )
        .unwrap();
    let git_match = checked.matched.unwrap();
    assert!(git_match.ignored);
    assert_eq!(git_match.line, 1);
    assert_eq!(checked.tracked, Some(false));
    assert_eq!(checked.diagnostics[0].line, 3);
    let docker = scope
        .test_ignore(
            Path::new(".dockerignore"),
            "ignored/\n!ignored/keep.txt\n[\n",
            Path::new("ignored/keep.txt"),
            false,
        )
        .unwrap();
    let docker_match = docker.matched.unwrap();
    assert!(!docker_match.ignored);
    assert_eq!(docker_match.line, 2);
    assert_eq!(docker.diagnostics[0].line, 3);

    let mut paths = Vec::<PathBuf>::new();
    let cancel = AtomicBool::new(false);
    scope
        .search("keep", SearchMode::Names, false, &cancel, |item| {
            paths.push(item.path);
            true
        })
        .unwrap();
    assert!(paths.is_empty());
    fs::write(root.join(".ignore"), "!ignored/\n").unwrap();
    scope
        .search("keep", SearchMode::Names, false, &cancel, |item| {
            paths.push(item.path);
            true
        })
        .unwrap();
    assert_eq!(paths, [PathBuf::from("ignored/keep.txt")]);
}
