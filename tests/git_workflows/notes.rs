use crate::support::GitFixture;
use patchfolio::git::{
    GitError,
    history::notes::{NoteEdit, Notes, ReadOnly},
    repository::{RefreshQueue, Worktree, WriteError},
};
use std::{fs, path::Path, sync::atomic::AtomicBool};

fn revision(fixture: &GitFixture, repo: &Path, name: &str) -> String {
    String::from_utf8(fixture.git(repo, ["rev-parse", "--verify", name]))
        .unwrap()
        .trim_end()
        .to_owned()
}

fn read(tree: &Worktree, commit: &str) -> Notes {
    Notes::read(tree, commit, &AtomicBool::default()).unwrap()
}

#[test]
fn notes_create_edit_save_empty_and_delete_only_the_selected_note() {
    let fixture = GitFixture::new();
    let repo = &fixture.repo;
    let tree = Worktree::discover(repo).unwrap();
    let previous = revision(&fixture, repo, "HEAD");
    assert_eq!(read(&tree, &previous).reference(), "refs/notes/commits");
    fixture.git(repo, ["config", "core.notesRef", "refs/notes/review"]);
    fixture.git(repo, ["commit", "--allow-empty", "-m", "Review target"]);
    let head = revision(&fixture, repo, "HEAD");
    fs::write(repo.join("staged.txt"), "staged contents\n").unwrap();
    fixture.git(repo, ["add", "--", "staged.txt"]);
    let index = fixture.git(repo, ["ls-files", "--stage"]);
    let (refresh, _receiver) = RefreshQueue::channel();
    let initial = read(&tree, &head);
    assert_eq!(initial.reference(), "refs/notes/review");
    assert_eq!(initial.text(), None);
    initial
        .apply(NoteEdit::Save(" First note \n\n"), &refresh)
        .unwrap();
    assert_eq!(
        fixture.git(repo, ["notes", "show", &head]),
        b" First note \n\n"
    );
    let first = read(&tree, &head);
    let linked = fixture.add_worktree("other");
    fixture.git(&linked, ["notes", "add", "-m", "Other note", &previous]);
    let other_blob = fixture.git(repo, ["notes", "list", &previous]);
    first
        .apply(NoteEdit::Save("Edited note\n"), &refresh)
        .unwrap();
    assert_eq!(read(&tree, &head).text(), Some("Edited note\n"));
    read(&tree, &head)
        .apply(NoteEdit::Save(""), &refresh)
        .unwrap();
    let empty = read(&tree, &head);
    assert_eq!(empty.text(), Some(""));
    assert!(!fixture.git(repo, ["notes", "list", &head]).is_empty());
    empty.apply(NoteEdit::Delete, &refresh).unwrap();
    assert_eq!(read(&tree, &head).text(), None);
    assert_eq!(fixture.git(repo, ["notes", "list", &previous]), other_blob);
    assert_eq!(revision(&fixture, repo, "HEAD"), head);
    assert_eq!(fixture.git(repo, ["ls-files", "--stage"]), index);
    assert_eq!(
        fixture.git(repo, ["for-each-ref", "--format=%(refname)", "refs/notes"]),
        b"refs/notes/review\n"
    );
}

#[test]
fn notes_reject_external_changes_to_the_selected_blob_or_effective_ref() {
    let fixture = GitFixture::new();
    let repo = &fixture.repo;
    let tree = Worktree::discover(repo).unwrap();
    let head = revision(&fixture, repo, "HEAD");
    fixture.git(repo, ["notes", "add", "-m", "Original", &head]);
    let original = read(&tree, &head);
    let draft = "Work in progress";
    let (refresh, _receiver) = RefreshQueue::channel();
    fixture.git(repo, ["notes", "add", "-f", "-m", "External", &head]);
    let current_tip = revision(&fixture, repo, "refs/notes/commits");
    assert!(matches!(
        original.apply(NoteEdit::Save(draft), &refresh),
        Err(WriteError::Stale)
    ));
    assert!(matches!(
        original.apply(NoteEdit::Delete, &refresh),
        Err(WriteError::Stale)
    ));
    assert_eq!(revision(&fixture, repo, "refs/notes/commits"), current_tip);
    let latest = read(&tree, &head);
    assert_eq!(latest.text(), Some("External\n"));
    fixture.git(repo, ["config", "core.notesRef", "refs/notes/another"]);
    assert!(matches!(
        latest.apply(NoteEdit::Save(draft), &refresh),
        Err(WriteError::Stale)
    ));
    assert_eq!(
        fixture.git(repo, ["for-each-ref", "--format=%(refname)", "refs/notes"]),
        b"refs/notes/commits\n"
    );
}

#[test]
fn notes_reject_replaced_repositories_or_object_directories_at_the_same_path() {
    for replace_objects in [false, true] {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let tree = Worktree::discover(repo).unwrap();
        let head = revision(&fixture, repo, "HEAD");
        let edit = read(&tree, &head);
        let copy = fixture.root().join("copy");
        let original = fixture.root().join("original");
        fixture.git(
            fixture.root(),
            [
                "clone".as_ref(),
                "--no-hardlinks".as_ref(),
                repo.as_os_str(),
                copy.as_os_str(),
            ],
        );
        fixture.git(&copy, ["config", "user.name", "Replacement"]);
        fixture.git(
            &copy,
            ["config", "user.email", "replacement@example.invalid"],
        );
        if replace_objects {
            fs::rename(repo.join(".git/objects"), &original).unwrap();
            fs::rename(copy.join(".git/objects"), repo.join(".git/objects")).unwrap();
        } else {
            fs::rename(repo, &original).unwrap();
            fs::rename(copy, repo).unwrap();
        }
        assert_eq!(Worktree::discover(repo).unwrap(), tree);
        assert_eq!(revision(&fixture, repo, "HEAD"), head);
        assert_eq!(read(&tree, &head).text(), None);
        let (refresh, _receiver) = RefreshQueue::channel();
        assert!(matches!(
            edit.apply(
                NoteEdit::Save("Draft from the original repository"),
                &refresh
            ),
            Err(WriteError::Stale)
        ));
        assert_eq!(read(&tree, &head).text(), None);
    }
}

#[test]
fn notes_keep_symbolic_and_non_commit_refs_read_only() {
    let fixture = GitFixture::new();
    let repo = &fixture.repo;
    let tree = Worktree::discover(repo).unwrap();
    let head = revision(&fixture, repo, "HEAD");
    let (refresh, _receiver) = RefreshQueue::channel();
    fixture.git(
        repo,
        ["notes", "--ref=actual", "add", "-m", "Shared", &head],
    );
    fixture.git(
        repo,
        ["symbolic-ref", "refs/notes/commits", "refs/notes/actual"],
    );
    let symbolic = read(&tree, &head);
    assert_eq!(symbolic.read_only(), Some(ReadOnly::SymbolicReference));
    assert_eq!(symbolic.text(), Some("Shared\n"));
    assert!(
        symbolic
            .apply(NoteEdit::Save("Overwrite"), &refresh)
            .is_err()
    );
    assert_eq!(
        fixture.git(repo, ["symbolic-ref", "refs/notes/commits"]),
        b"refs/notes/actual\n"
    );
    let note_tree = revision(&fixture, repo, "refs/notes/actual^{tree}");
    fixture.git(
        repo,
        ["update-ref", "--no-deref", "refs/notes/tree", &note_tree],
    );
    fixture.git(repo, ["config", "core.notesRef", "refs/notes/tree"]);
    let read_only = read(&tree, &head);
    assert_eq!(read_only.read_only(), Some(ReadOnly::NonCommitReference));
    assert_eq!(read_only.text(), Some("Shared\n"));
    assert!(read_only.apply(NoteEdit::Delete, &refresh).is_err());
    assert_eq!(revision(&fixture, repo, "refs/notes/tree"), note_tree);
    fixture.git(repo, ["config", "core.notesRef", "refs/heads/main"]);
    assert_eq!(
        read(&tree, &head).read_only(),
        Some(ReadOnly::InvalidReference)
    );
}

#[test]
fn notes_read_sha256_and_distinguish_empty_notes_from_binary_notes() {
    let fixture = GitFixture::new();
    let repo = fixture.root().join("sha256-notes");
    fs::create_dir(&repo).unwrap();
    fixture.git(
        &repo,
        [
            "init",
            "--object-format=sha256",
            "--template=",
            "-b",
            "main",
        ],
    );
    fixture.git(&repo, ["config", "user.name", "Notes Author"]);
    fixture.git(&repo, ["config", "user.email", "notes@example.invalid"]);
    fixture.git(&repo, ["commit", "--allow-empty", "-m", "Initial"]);
    let tree = Worktree::discover(&repo).unwrap();
    let head = revision(&fixture, &repo, "HEAD");
    assert_eq!(head.len(), 64);
    assert!(matches!(
        Notes::read(&tree, &head, &AtomicBool::new(true)),
        Err(GitError::Cancelled)
    ));
    assert!(Notes::read(&tree, "HEAD", &AtomicBool::default()).is_err());
    let (refresh, _receiver) = RefreshQueue::channel();
    read(&tree, &head)
        .apply(NoteEdit::Save(""), &refresh)
        .unwrap();
    assert_eq!(read(&tree, &head).text(), Some(""));
    assert_eq!(
        fixture.git(
            &repo,
            ["log", "-1", "--format=%an <%ae>", "refs/notes/commits"],
        ),
        b"Notes Author <notes@example.invalid>\n"
    );
    fs::write(repo.join("note.bin"), b"note\0\xff").unwrap();
    fixture.git(
        &repo,
        [
            "notes",
            "add",
            "-f",
            "--no-stripspace",
            "-F",
            "note.bin",
            &head,
        ],
    );
    let binary = read(&tree, &head);
    assert_eq!(binary.read_only(), Some(ReadOnly::NonText));
    assert!(binary.apply(NoteEdit::Save("overwrite"), &refresh).is_err());
    assert_eq!(fixture.git(&repo, ["notes", "show", &head]), b"note\0\xff");
}
