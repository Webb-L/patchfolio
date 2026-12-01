mod support;
#[path = "saved_changes/worktrees.rs"]
mod worktrees;

use std::{ffi::OsStr, fs, path::PathBuf};

use patchfolio::git::{
    repository::{RefreshQueue, Worktree, WriteError},
    saved_changes::{SavedAction, SavedChanges},
};

use support::GitFixture;

fn seed(fixture: &GitFixture) -> Worktree {
    for name in ["chosen.txt", "keep.txt"] {
        fs::write(fixture.repo.join(name), b"baseline\n").unwrap();
    }
    fixture.git(&fixture.repo, ["add", "--", "chosen.txt", "keep.txt"]);
    fixture.git(&fixture.repo, ["commit", "-m", "Baseline"]);
    Worktree::discover(&fixture.repo).unwrap()
}

#[test]
fn native_stash_applies_pops_and_drops_the_reviewed_entry() {
    let fixture = GitFixture::new();
    let tree = seed(&fixture);
    let storage = fixture.root().join("saved");
    let refresh = RefreshQueue::channel().0;
    let read = || SavedChanges::read_at(&tree, &storage).unwrap();
    let path = fixture.repo.join("chosen.txt");
    fs::write(&path, b"staged\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--", "chosen.txt"]);
    fs::write(&path, b"unstaged\n").unwrap();

    read()
        .apply(
            SavedAction::SaveStash {
                name: "prepare release".into(),
                paths: Vec::new(),
            },
            &refresh,
        )
        .unwrap();
    let before = read();
    assert_eq!(before.stashes.len(), 1);
    assert!(before.stashes[0].label.ends_with("prepare release"));
    assert_eq!(fs::read(&path).unwrap(), b"baseline\n");

    fs::write(&path, b"incompatible\n").unwrap();
    assert!(before.apply(SavedAction::PopStash(0), &refresh).is_err());
    assert_eq!(read().stashes, before.stashes);
    fixture.git(&fixture.repo, ["restore", "--", "chosen.txt"]);
    before.apply(SavedAction::ApplyStash(0), &refresh).unwrap();
    assert_eq!(read().stashes, before.stashes);
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":chosen.txt"]),
        b"staged\n"
    );
    assert_eq!(fs::read(&path).unwrap(), b"unstaged\n");

    fixture.git(
        &fixture.repo,
        [
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            "chosen.txt",
        ],
    );
    before.apply(SavedAction::PopStash(0), &refresh).unwrap();
    assert!(read().stashes.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"unstaged\n");
    assert!(matches!(
        before.apply(SavedAction::DropStash(0), &refresh),
        Err(WriteError::Stale)
    ));
    read()
        .apply(
            SavedAction::SaveStash {
                name: "discardable".into(),
                paths: Vec::new(),
            },
            &refresh,
        )
        .unwrap();
    read().apply(SavedAction::DropStash(0), &refresh).unwrap();
    assert!(read().stashes.is_empty());
}

#[test]
fn native_stash_cleans_and_restores_untracked_literal_paths() {
    let fixture = GitFixture::new();
    let tree = seed(&fixture);
    let storage = fixture.root().join("saved");
    let refresh = RefreshQueue::channel().0;
    let read = || SavedChanges::read_at(&tree, &storage).unwrap();
    let path = fixture.repo.join("- draft [literal].bin");
    fs::write(&path, b"\0draft\xff").unwrap();

    read()
        .apply(
            SavedAction::SaveStash {
                name: "- draft [literal]".into(),
                paths: Vec::new(),
            },
            &refresh,
        )
        .unwrap();
    assert!(!path.exists());
    read().apply(SavedAction::PopStash(0), &refresh).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"\0draft\xff");
    assert!(read().stashes.is_empty());
}

#[test]
fn shelf_round_trip_recovers_binary_untracked_and_mixed_staged_changes_after_prune() {
    let fixture = GitFixture::new();
    let tree = seed(&fixture);
    let storage = fixture.root().join("data/saved");
    let refresh = RefreshQueue::channel().0;
    let read = || SavedChanges::read_at(&tree, &storage).unwrap();
    let chosen = fixture.repo.join("chosen.txt");
    let keep = fixture.repo.join("keep.txt");
    let special = "-准备 untracked.bin";
    let untracked = fixture.repo.join(special);
    let selected = vec![PathBuf::from("chosen.txt"), PathBuf::from(special)];

    fs::write(&chosen, b"staged selection\n").unwrap();
    fs::write(&keep, b"staged unrelated\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--", "chosen.txt", "keep.txt"]);
    fs::write(&chosen, b"working selection\n").unwrap();
    fs::write(&keep, b"working unrelated\n").unwrap();
    fs::write(&untracked, b"\x00\xffdata").unwrap();

    read()
        .apply(
            SavedAction::SaveShelf {
                name: "Release preparation".into(),
                paths: selected.clone(),
            },
            &refresh,
        )
        .unwrap();
    let saved = read();
    assert!(saved.stashes.is_empty());
    assert_eq!(saved.shelves.len(), 1);
    assert_eq!(saved.shelves[0].name, "Release preparation");
    assert_eq!(
        saved.shelves[0].paths,
        [PathBuf::from(special), PathBuf::from("chosen.txt")]
    );
    assert_eq!(fs::read(&chosen).unwrap(), b"baseline\n");
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":chosen.txt"]),
        b"baseline\n"
    );
    assert!(!untracked.exists());
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":keep.txt"]),
        b"staged unrelated\n"
    );
    assert_eq!(fs::read(&keep).unwrap(), b"working unrelated\n");

    let restore = || SavedAction::RestoreShelf(saved.shelves[0].id.clone());
    fs::write(&chosen, b"do not replace this\n").unwrap();
    assert!(saved.apply(restore(), &refresh).is_err());
    assert_eq!(read().shelves, saved.shelves);
    assert_eq!(fs::read(&chosen).unwrap(), b"do not replace this\n");
    assert!(!untracked.exists());
    fixture.git(&fixture.repo, ["restore", "--", "chosen.txt"]);
    fixture.git(&fixture.repo, ["prune", "--expire=now"]);

    let lock = tree.git_dir.join("index.lock");
    fs::write(&lock, b"external index writer").unwrap();
    assert!(read().apply(restore(), &refresh).is_err());
    assert_eq!(fs::read(&lock).unwrap(), b"external index writer");
    assert_eq!(fs::read(&chosen).unwrap(), b"baseline\n");
    assert_eq!(read().shelves, saved.shelves);
    fs::remove_file(lock).unwrap();

    read().apply(restore(), &refresh).unwrap();
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":chosen.txt"]),
        b"staged selection\n"
    );
    assert_eq!(fs::read(&chosen).unwrap(), b"working selection\n");
    assert_eq!(fs::read(&untracked).unwrap(), b"\x00\xffdata");
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":keep.txt"]),
        b"staged unrelated\n"
    );
    assert_eq!(fs::read(&keep).unwrap(), b"working unrelated\n");
    assert_eq!(read().shelves, saved.shelves);
}

#[test]
fn shelf_save_refuses_to_clean_when_application_storage_fails() {
    let fixture = GitFixture::new();
    let tree = seed(&fixture);
    let storage = fixture.root().join("saved");
    let read = SavedChanges::read_at(&tree, &storage).unwrap();
    fs::write(&storage, b"storage path cannot be a directory").unwrap();
    let file = fixture.repo.join("chosen.txt");
    fs::write(&file, b"keep every byte\n").unwrap();
    assert!(
        read.apply(
            SavedAction::SaveShelf {
                name: "Unavailable".into(),
                paths: vec!["chosen.txt".into()]
            },
            &RefreshQueue::channel().0
        )
        .is_err()
    );
    assert_eq!(fs::read(file).unwrap(), b"keep every byte\n");
    assert!(fixture.git(&fixture.repo, ["stash", "list"]).is_empty());
}

#[test]
fn patch_round_trip_and_change_lists_use_literal_paths() {
    let fixture = GitFixture::new();
    let tree = seed(&fixture);
    let linked = fixture.add_worktree("linked");
    let other = Worktree::discover(&linked).unwrap();
    let storage = fixture.root().join("saved");
    let refresh = RefreshQueue::channel().0;
    let read = || SavedChanges::read_at(&tree, &storage).unwrap();
    let patch = fixture.root().join("with spaces.patch");
    let name = "-准备 [work].bin";
    let file = fixture.repo.join(name);
    fs::write(&file, b"\x00\x01roundtrip\xff").unwrap();
    let paths = vec![name.into()];
    let before = read();
    before
        .apply(
            SavedAction::SaveList {
                name: "Release".into(),
                paths: paths.clone(),
            },
            &refresh,
        )
        .unwrap();
    assert!(matches!(
        before.apply(SavedAction::RemoveList("Release".into()), &refresh),
        Err(WriteError::Stale)
    ));
    let current = read();
    assert_eq!(current.lists[0].name, "Release");
    assert_eq!(current.lists[0].paths, paths);
    assert!(
        SavedChanges::read_at(&other, &storage)
            .unwrap()
            .lists
            .is_empty()
    );

    current
        .apply(
            SavedAction::ExportPatch {
                path: patch.clone(),
                paths,
            },
            &refresh,
        )
        .unwrap();
    assert!(
        fs::read_to_string(&patch)
            .unwrap()
            .contains("GIT binary patch")
    );
    assert!(
        current
            .apply(
                SavedAction::ExportPatch {
                    path: patch.clone(),
                    paths: Vec::new()
                },
                &refresh
            )
            .is_err()
    );
    fs::remove_file(&file).unwrap();
    current
        .apply(SavedAction::ImportPatch(patch.clone()), &refresh)
        .unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"\x00\x01roundtrip\xff");
    fs::write(&file, b"existing\n").unwrap();
    assert!(
        current
            .apply(SavedAction::ImportPatch(patch), &refresh)
            .is_err()
    );
    assert_eq!(fs::read(&file).unwrap(), b"existing\n");
    assert_eq!(
        fixture.git(
            &fixture.repo,
            [OsStr::new("status"), "-z".as_ref(), "--short".as_ref()]
        ),
        [b"?? ".as_slice(), name.as_bytes(), b"\0"].concat(),
    );
    current
        .apply(SavedAction::RemoveList("Release".into()), &refresh)
        .unwrap();
    assert!(read().lists.is_empty());
}
