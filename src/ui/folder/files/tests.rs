use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

use super::{ChangeStatus, ExpectedFile, FileScope, FilesPage, Node, editor_soft_wrap, git_status};
use crate::git::{
    changes::ChangeList,
    diff::FileStatus,
    repository::{RefreshQueue, Worktree},
    support::GitFixture,
};

#[test]
fn file_action_keeps_the_snapshot_from_the_save_before_navigation() {
    let root = tempfile::tempdir().unwrap();
    let relative = Path::new("draft.txt");
    let absolute = root.path().join(relative);
    fs::write(&absolute, "original").unwrap();
    let (refresh, _events) = RefreshQueue::channel();
    let scope = FileScope::new(root.path().to_owned(), Vec::new(), refresh).unwrap();
    let old_entry = ExpectedFile::Entry(scope.entry(relative).unwrap());
    let original = scope.text(relative).unwrap().unwrap();
    let saved = scope.save(relative, &original, "saved draft").unwrap();

    assert!(!old_entry.matches(&scope, relative).unwrap());
    let expected = ExpectedFile::Saved(saved);
    assert!(expected.matches(&scope, relative).unwrap());
    fs::write(absolute, "external edit").unwrap();
    assert!(!expected.matches(&scope, relative).unwrap());
}

#[test]
fn editor_wrap_is_bounded_for_ascii_and_font_fallback() {
    assert!(editor_soft_wrap("多语言短文档\n"));
    assert!(editor_soft_wrap(&"a".repeat(8 * 1024)));
    assert!(!editor_soft_wrap(&"a".repeat(8 * 1024 + 1)));
    assert!(!editor_soft_wrap(&"中文\n".repeat(600)));
}

#[test]
fn changed_only_keeps_ancestors_and_uses_the_worktree_status() {
    let fixture = GitFixture::new();
    let repo = &fixture.repo;
    fs::create_dir(repo.join("src")).unwrap();
    fs::write(repo.join("src/edited"), "original\n").unwrap();
    fs::write(repo.join("src/clean"), "original\n").unwrap();
    fixture.git(repo, ["add", "src"]);
    fixture.git(repo, ["commit", "-m", "Track files"]);
    fs::write(repo.join("src/edited"), "edited\n").unwrap();
    fs::write(repo.join("src/added"), "added\n").unwrap();
    fixture.git(repo, ["add", "src/added"]);
    fs::write(repo.join("src/untracked"), "new\n").unwrap();
    fs::create_dir_all(repo.join("src/empty/nested")).unwrap();

    let tree = Worktree::discover(repo).unwrap();
    let changes = ChangeList::read(&tree, &Default::default()).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let scope = FileScope::new(fixture.root().to_owned(), vec![tree], refresh).unwrap();
    let mut page = FilesPage::default();
    page.git_changes
        .insert("repo".into(), Arc::new(Node::from_changes(&changes)));
    scope
        .list_tree(
            &Default::default(),
            |path| git_status(&page.git_changes, path).is_some(),
            |path, entries| {
                page.dirs.insert(path, entries);
            },
        )
        .unwrap();
    assert_eq!(
        page.dirs.keys().map(PathBuf::as_path).collect::<Vec<_>>(),
        ["", "repo", "repo/src"].map(Path::new),
    );
    assert_eq!(
        git_status(&page.git_changes, Path::new("repo/src/edited")),
        Some(ChangeStatus::Tracked(FileStatus::Modified)),
    );
    assert_eq!(
        git_status(&page.git_changes, Path::new("repo/src/added")),
        Some(ChangeStatus::Tracked(FileStatus::Added)),
    );
    assert_eq!(
        git_status(&page.git_changes, Path::new("repo/src/untracked")),
        Some(ChangeStatus::Untracked),
    );

    page.changed_only = true;
    page.rebuild_tree();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].1.entry.path, Path::new("repo"));
    page.expanded = ["repo", "repo/src"].map(PathBuf::from).into();
    page.rebuild_tree();
    assert_eq!(
        page.rows
            .iter()
            .map(|(_, row)| row.entry.path.as_path())
            .collect::<Vec<_>>(),
        [
            "repo",
            "repo/src",
            "repo/src/added",
            "repo/src/edited",
            "repo/src/untracked"
        ]
        .map(Path::new),
    );
    page.cursor = 3;
    page.changed_only = false;
    page.rebuild_tree();
    assert_eq!(
        page.rows[page.cursor].1.entry.path,
        Path::new("repo/src/edited")
    );
    assert!(
        page.rows
            .iter()
            .any(|(_, row)| row.entry.path == Path::new("repo/src/clean"))
    );
}

#[test]
fn directory_refresh_keeps_failed_and_superseded_listings() {
    let root = tempfile::tempdir().unwrap();
    let current = PathBuf::from("current");
    let missing = PathBuf::from("missing");
    let superseded = PathBuf::from("superseded");
    for dir in [&current, &missing, &superseded] {
        fs::create_dir(root.path().join(dir)).unwrap();
        fs::write(root.path().join(dir).join("old.txt"), "").unwrap();
    }
    let (refresh, _events) = RefreshQueue::channel();
    let scope = FileScope::new(root.path().to_owned(), Vec::new(), refresh).unwrap();
    let mut page = FilesPage::default();
    for path in [
        PathBuf::new(),
        current.clone(),
        missing.clone(),
        superseded.clone(),
    ] {
        page.dirs
            .insert(path.clone(), scope.listed_entries(&path, None).unwrap());
    }
    page.expanded = [current.clone(), missing.clone(), superseded.clone()].into();
    page.rebuild_tree();
    page.cursor = 3;
    page.loading = [
        (current.clone(), 3),
        (missing.clone(), 3),
        (superseded.clone(), 4),
    ]
    .into();

    assert!(!page.finish_directory_reads(1, 3, vec![(current.clone(), Ok(Vec::new()))]));
    fs::rename(
        root.path().join(&current).join("old.txt"),
        root.path().join(&current).join("new.txt"),
    )
    .unwrap();
    fs::remove_dir_all(root.path().join(&missing)).unwrap();
    assert!(page.finish_directory_reads(
        0,
        3,
        vec![
            (current.clone(), scope.listed_entries(&current, None)),
            (missing.clone(), scope.listed_entries(&missing, None)),
            (superseded.clone(), Ok(Vec::new())),
        ],
    ));
    assert_eq!(page.loading, [(superseded, 4)].into());
    assert!(page.notice.is_some());
    assert_eq!(page.cursor, 3);
    assert_eq!(
        page.rows
            .iter()
            .map(|(_, row)| row.entry.path.as_path())
            .collect::<Vec<_>>(),
        [
            "current",
            "current/new.txt",
            "missing",
            "missing/old.txt",
            "superseded",
            "superseded/old.txt"
        ]
        .map(Path::new),
    );

    let old_scope = page.directory_cancel.clone();
    page.reset_tree();
    assert!(old_scope.load(Ordering::Acquire));
    assert!(
        scope
            .listed_entries(&current, Some(&old_scope))
            .unwrap()
            .is_empty()
    );
    assert!(!page.directory_cancel.load(Ordering::Acquire));
}

#[test]
fn image_preview_reuses_unchanged_pixels_and_rechecks_replacements() {
    use super::DocumentContent;

    let root = tempfile::tempdir().unwrap();
    let (queue, _) = RefreshQueue::channel();
    let scope = FileScope::new(root.path().to_owned(), Vec::new(), queue).unwrap();
    let path = Path::new("preview.bmp");
    let file = root.path().join(path);
    let write = |red| {
        ::image::RgbImage::from_pixel(8, 4, ::image::Rgb([red, 0, 0]))
            .save(&file)
            .unwrap();
    };
    let read = || DocumentContent::read(&scope, path, &Default::default());
    write(10);
    let original = read().unwrap();
    assert!(matches!(&*original, DocumentContent::Image(_, (8, 4))));
    assert!(original.same_snapshot(&read().unwrap()));
    write(20);
    let replaced = read().unwrap();
    assert!(!original.same_snapshot(&replaced));
    assert!(
        matches!(&*replaced, DocumentContent::Image(image, _) if image.as_bytes(0).unwrap()[2] == 20)
    );
    fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
    assert!(matches!(
        &*read().unwrap(),
        DocumentContent::External("files_image_invalid")
    ));
    fs::remove_file(file).unwrap();
    assert!(read().is_err());
}

#[test]
fn image_navigation_follows_siblings_skipping_other_files_and_directories() {
    let root = tempfile::tempdir().unwrap();
    let (queue, _) = RefreshQueue::channel();
    let scope = FileScope::new(root.path().to_owned(), Vec::new(), queue).unwrap();
    for file in ["a.JPG", "b.txt", "d.svg", "e.webp"] {
        fs::write(root.path().join(file), "").unwrap();
    }
    fs::create_dir(root.path().join("c.png")).unwrap();
    let mut page = FilesPage::default();
    page.dirs.insert(
        PathBuf::new(),
        scope.listed_entries(Path::new(""), None).unwrap(),
    );
    page.document = Some(super::Document {
        path: "d.svg".into(),
        generation: page.generation,
        content: Arc::new(super::DocumentContent::Large(None, None)),
    });
    page.rebuild_tree();
    assert_eq!(
        page.image_neighbors,
        [Some("a.JPG".into()), Some("e.webp".into())]
    );
    page.refresh_image_neighbors(Some(Path::new("e.webp")));
    assert_eq!(page.image_neighbors, [Some("d.svg".into()), None]);
    page.changed_only = true;
    page.rebuild_tree();
    assert_eq!(page.image_neighbors, [None, None]);
}
