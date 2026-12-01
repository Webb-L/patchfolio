mod support;

use patchfolio::git::diff::{Comparison, Endpoint, FileDiff, FileStatus};
use patchfolio::git::repository::Worktree;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use support::GitFixture;

static READ: AtomicBool = AtomicBool::new(false);

#[test]
fn references_are_pinned_and_binary_renames_reverse_both_paths() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    let old = "-old 名";
    let new = "new 名";
    fs::write(root.join(old), b"\0bin\xff").unwrap();
    fixture.git(root, ["add", "--", old]);
    fixture.git(root, ["commit", "-m", "binary"]);
    fixture.git(root, ["tag", "-a", "before", "-m", "before"]);
    fixture.git(root, ["mv", "--", old, new]);
    fixture.git(root, ["commit", "-m", "rename"]);

    let tree = Worktree::discover(root).unwrap();
    let mut diff = Comparison::between(
        &tree,
        Endpoint::Revision("refs/tags/before".into()),
        Endpoint::Revision("refs/heads/main".into()),
        &READ,
    )
    .unwrap();
    fixture.git(root, ["tag", "-f", "before", "HEAD"]);
    for (source, target) in [(old, new), (new, old)] {
        let changes = diff.files(&READ).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].status, FileStatus::Renamed);
        assert_eq!(changes[0].old_path.as_deref(), Some(Path::new(source)));
        assert_eq!(changes[0].path, Path::new(target));
        assert_eq!(
            diff.file_diff(&changes[0], &READ).unwrap(),
            FileDiff::Binary
        );
        diff.swap();
    }
}

#[test]
fn index_and_worktree_remain_separate_and_both_row_layouts_reverse() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    let path = root.join("text");
    fs::write(&path, b"one\nstaged\nend").unwrap();
    fixture.git(root, ["add", "text"]);
    fs::write(&path, b"one\nworking a\nworking b\nend").unwrap();
    let tree = Worktree::discover(root).unwrap();
    let mut diff = Comparison::between(&tree, Endpoint::Index, Endpoint::Worktree, &READ).unwrap();
    for reversed in [false, true] {
        let changes = diff.files(&READ).unwrap();
        assert_eq!(changes.len(), 1);
        let FileDiff::Text(hunks) = diff.file_diff(&changes[0], &READ).unwrap() else {
            panic!()
        };
        let rows = hunks[0].side_by_side();
        assert_eq!(rows.len(), 4);
        let (left, right) = rows[1];
        let (left, right) = (left.unwrap(), right.unwrap());
        assert_eq!(left.old_number, Some(2));
        assert_eq!(right.new_number, Some(2));
        assert_eq!(
            left.content,
            if reversed {
                &b"working a"[..]
            } else {
                &b"staged"[..]
            }
        );
        assert_eq!(rows[2].0.is_some(), reversed);
        assert_eq!(rows[2].1.is_some(), !reversed);
        assert!(hunks[0].lines.last().unwrap().no_newline);
        diff.swap();
    }
    let staged = Comparison::between(
        &tree,
        Endpoint::Revision("HEAD".into()),
        Endpoint::Index,
        &READ,
    )
    .unwrap();
    assert_eq!(staged.files(&READ).unwrap()[0].status, FileStatus::Added);
}

#[test]
fn root_commit_is_compared_with_the_empty_tree() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    fs::write(root.join("initial"), b"first\n").unwrap();
    fixture.git(root, ["add", "initial"]);
    fixture.git(root, ["commit", "--amend", "-m", "root"]);
    let tree = Worktree::discover(root).unwrap();
    let mut diff = Comparison::for_commit(&tree, "HEAD".as_ref(), &READ).unwrap();
    assert_eq!(diff.files(&READ).unwrap()[0].status, FileStatus::Added);
    diff.swap();
    assert_eq!(diff.files(&READ).unwrap()[0].status, FileStatus::Deleted);
}

#[test]
fn single_merge_commit_reviews_the_first_parent_and_leaves_other_parent_selectable() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    fixture.git(root, ["switch", "-c", "side"]);
    fs::write(root.join("from-side"), b"added on side\n").unwrap();
    fixture.git(root, ["add", "from-side"]);
    fixture.git(root, ["commit", "-m", "side"]);
    fixture.git(root, ["switch", "main"]);
    fs::write(root.join("from-main"), b"added on main\n").unwrap();
    fixture.git(root, ["add", "from-main"]);
    fixture.git(root, ["commit", "-m", "main"]);
    fixture.git(root, ["merge", "--no-edit", "side"]);
    let tree = Worktree::discover(root).unwrap();
    let first = Comparison::for_commit(&tree, "HEAD".as_ref(), &READ).unwrap();
    let second = Comparison::between(
        &tree,
        Endpoint::Revision("HEAD^2".into()),
        Endpoint::Revision("HEAD".into()),
        &READ,
    )
    .unwrap();
    assert_eq!(first.files(&READ).unwrap()[0].path, Path::new("from-side"));
    assert_eq!(second.files(&READ).unwrap()[0].path, Path::new("from-main"));
}

#[test]
fn conflicted_index_is_one_entry_and_does_not_leak_into_the_linked_worktree() {
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    let linked = fixture.add_worktree("other tree");
    fs::write(root.join("conflict"), b"main\n").unwrap();
    fixture.git(root, ["add", "conflict"]);
    fixture.git(root, ["commit", "-m", "main"]);
    fs::write(linked.join("conflict"), b"other\n").unwrap();
    fixture.git(&linked, ["add", "conflict"]);
    fixture.git(&linked, ["commit", "-m", "side"]);
    let id = fixture.git(&linked, ["rev-parse", "HEAD"]);
    let output = fixture
        .command(root)
        .args([
            "merge",
            "--no-edit",
            std::str::from_utf8(&id).unwrap().trim(),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    for (dir, count) in [(root, 1), (&linked, 0)] {
        let tree = Worktree::discover(dir).unwrap();
        let diff = Comparison::between(&tree, Endpoint::Index, Endpoint::Worktree, &READ).unwrap();
        let files = diff.files(&READ).unwrap();
        assert_eq!(files.len(), count);
        if let Some(file) = files.first() {
            assert_eq!(file.status, FileStatus::Unmerged);
            assert_eq!(diff.file_diff(file, &READ).unwrap(), FileDiff::Conflict);
        }
    }
}

#[cfg(unix)]
#[test]
fn type_change_and_non_utf8_path_keep_native_identity() {
    use std::ffi::OsStr;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let fixture = GitFixture::new();
    let root = &fixture.repo;
    let name = if cfg!(target_os = "macos") {
        OsStr::new("-*\t\n树")
    } else {
        OsStr::from_bytes(b"-*\t\n\xff")
    };
    let path = root.join(name);
    symlink("link-target", &path).unwrap();
    fixture.git(root, ["add".as_ref(), "--".as_ref(), name]);
    fixture.git(root, ["commit", "-m", "symlink"]);
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"regular file\n").unwrap();
    let tree = Worktree::discover(root).unwrap();
    let diff = Comparison::between(
        &tree,
        Endpoint::Revision("HEAD".into()),
        Endpoint::Worktree,
        &READ,
    )
    .unwrap();
    let files = diff.files(&READ).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].status, FileStatus::TypeChanged);
    assert_eq!(files[0].path.as_os_str(), name);
    let FileDiff::Text(hunks) = diff.file_diff(&files[0], &READ).unwrap() else {
        panic!()
    };
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].lines[0].content, b"link-target");
    assert_eq!(hunks[1].lines[0].content, b"regular file");
    assert!(diff.files(&AtomicBool::new(true)).is_err());
}
