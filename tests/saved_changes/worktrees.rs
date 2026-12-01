use super::support::GitFixture;
use patchfolio::git::{
    refs::{RefAction, RefState},
    repository::{RefreshQueue, Worktree, WorktreeAction, WorktreeState, WriteError},
};
use std::{ffi::OsStr, fs};

#[test]
fn manages_shared_tags_and_rejects_deleting_a_moved_tag() {
    let fixture = GitFixture::new();
    fixture.git(&fixture.repo, ["config", "tag.gpgSign", "false"]);
    let main = Worktree::discover(&fixture.repo).unwrap();
    let linked = Worktree::discover(&fixture.add_worktree("linked [tag]")).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let tag = OsStr::new("release/first");
    let create = RefAction::CreateTag {
        name: tag.to_owned(),
        start: "refs/heads/main".into(),
    };
    let head = fixture.git(&fixture.repo, ["rev-parse", "HEAD"]);
    RefState::read(&linked)
        .unwrap()
        .apply(&create, &refresh, |_| {})
        .unwrap();
    assert_eq!(
        fixture.git(
            &fixture.repo,
            ["rev-parse", "refs/tags/release/first^{commit}"]
        ),
        head
    );
    assert!(refresh.drain().repositories.contains(&main.common_git_dir));
    let selected = RefState::read(&main).unwrap();
    assert_eq!(selected.tags().collect::<Vec<_>>(), [tag]);

    fixture.git(&fixture.repo, ["commit", "--allow-empty", "-m", "Next"]);
    // Keep the caller on the same HEAD to isolate the changed shared tag.
    let selected = RefState::read(&linked).unwrap();
    fixture.git(&fixture.repo, ["tag", "-f", "release/first", "HEAD"]);
    let delete = RefAction::DeleteTag(tag.to_owned());
    assert!(matches!(
        selected.apply(&delete, &refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    assert_eq!(
        fixture.git(&fixture.repo, ["rev-parse", "refs/tags/release/first"]),
        fixture.git(&fixture.repo, ["rev-parse", "HEAD"]),
    );
    RefState::read(&linked)
        .unwrap()
        .apply(&delete, &refresh, |_| {})
        .unwrap();
    assert_eq!(RefState::read(&main).unwrap().tags().count(), 0);
}

#[test]
fn worktree_removal_checks_identity_lock_and_local_files() {
    let fixture = GitFixture::new();
    fs::write(fixture.repo.join(".gitignore"), "*.local\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--", ".gitignore"]);
    fixture.git(&fixture.repo, ["commit", "-m", "Ignore local drafts"]);
    let main = Worktree::discover(&fixture.repo).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let directory = fixture.root().join("linked [work]");
    let create = WorktreeAction::Create {
        path: directory.clone(),
        branch: Some("review/topic".into()),
    };
    WorktreeState::read(&main)
        .unwrap()
        .apply(&create, &refresh, |_| {})
        .unwrap();
    let linked = Worktree::discover(&directory).unwrap();
    assert_eq!(linked.common_git_dir, main.common_git_dir);
    let state = WorktreeState::read(&main).unwrap();
    let [primary, managed] = state.entries.as_slice() else {
        panic!("expected a main and linked worktree");
    };
    assert!(primary.main);
    assert_eq!(managed.entry.path, linked.root_path);
    assert_eq!(
        managed.entry.branch.as_deref(),
        Some(OsStr::new("refs/heads/review/topic"))
    );
    assert_eq!(managed.dirty, Some(false));

    let remove = WorktreeAction::Remove(linked.root_path.clone());
    assert!(
        WorktreeState::read(&linked)
            .unwrap()
            .apply(&remove, &refresh, |_| {})
            .is_err()
    );
    assert!(
        state
            .apply(
                &WorktreeAction::Remove(main.root_path.clone()),
                &refresh,
                |_| {}
            )
            .is_err()
    );
    state
        .apply(
            &WorktreeAction::Lock(linked.root_path.clone()),
            &refresh,
            |_| {},
        )
        .unwrap();
    assert!(matches!(
        state.apply(&remove, &refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    let locked = WorktreeState::read(&main).unwrap();
    assert!(locked.entries[1].entry.locked);
    assert!(locked.apply(&remove, &refresh, |_| {}).is_err());
    let offline = fixture.root().join("disconnected disk");
    fs::rename(&directory, &offline).unwrap();
    let unavailable = WorktreeState::read(&main).unwrap();
    assert_eq!(unavailable.entries[1].dirty, None);
    unavailable
        .apply(
            &WorktreeAction::Unlock(unavailable.entries[1].entry.path.clone()),
            &refresh,
            |_| {},
        )
        .unwrap();
    fs::rename(offline, &directory).unwrap();

    let clean = WorktreeState::read(&main).unwrap();
    for name in ["untracked.txt", "draft.local"] {
        let draft = linked.root_path.join(name);
        fs::write(&draft, b"keep this").unwrap();
        assert_eq!(
            WorktreeState::read(&main).unwrap().entries[1].dirty,
            Some(true)
        );
        assert!(clean.apply(&remove, &refresh, |_| {}).is_err());
        assert_eq!(fs::read(&draft).unwrap(), b"keep this");
        fs::remove_file(draft).unwrap();
    }

    clean.apply(&remove, &refresh, |_| {}).unwrap();
    assert!(!directory.exists());
    assert_eq!(WorktreeState::read(&main).unwrap().entries.len(), 1);
    let events = refresh.drain();
    assert!(events.worktrees.contains(&linked));
    assert!(events.repositories.contains(&main.common_git_dir));
}

#[test]
fn worktree_creation_rejects_a_stale_head_and_an_occupied_destination() {
    let fixture = GitFixture::new();
    let main = Worktree::discover(&fixture.repo).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let old = WorktreeState::read(&main).unwrap();
    fixture.git(&fixture.repo, ["commit", "--allow-empty", "-m", "New HEAD"]);
    let destination = fixture.root().join("destination");
    let action = WorktreeAction::Create {
        path: destination.clone(),
        branch: None,
    };
    assert!(matches!(
        old.apply(&action, &refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    assert!(!destination.exists());

    fs::create_dir(&destination).unwrap();
    let original = destination.join("existing.txt");
    fs::write(&original, "original").unwrap();
    let current = WorktreeState::read(&main).unwrap();
    assert!(current.apply(&action, &refresh, |_| {}).is_err());
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
    assert!(
        current
            .apply(
                &WorktreeAction::Create {
                    path: main.common_git_dir.join("unsafe-place"),
                    branch: None,
                },
                &refresh,
                |_| {}
            )
            .is_err()
    );
    assert!(!main.common_git_dir.join("unsafe-place").exists());
    fs::remove_file(original).unwrap();
    current.apply(&action, &refresh, |_| {}).unwrap();
    let linked = Worktree::discover(&destination).unwrap();
    let added = WorktreeState::read(&linked).unwrap();
    assert_eq!(added.entries[1].entry.branch, None);
    assert_eq!(added.entries[1].entry.head, added.entries[0].entry.head);
}
