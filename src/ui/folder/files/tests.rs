use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use super::{ExpectedFile, FileScope, FilesPage, editor_soft_wrap};
use crate::git::repository::RefreshQueue;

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
