use std::{ffi::OsStr, fs, path::Path};

use patchfolio::git::{
    operations::{
        BisectAction, BisectOrigin, BisectPhase, BisectSession, OperationKind, OperationRequest,
    },
    repository::{RefreshQueue, Worktree, WriteError},
};

use crate::support::GitFixture;

fn history() -> GitFixture {
    let f = GitFixture::new();
    let repo = &f.repo;
    fs::write(repo.join(".gitignore"), "/local\n").unwrap();
    f.git(repo, ["add", ".gitignore"]);
    f.git(repo, ["commit", "-m", "Ignore local"]);
    f.git(repo, ["tag", "step-0"]);
    for n in 1..=5 {
        fs::write(repo.join("result"), n.to_string()).unwrap();
        f.git(repo, ["add", "result"]);
        if n == 3 {
            fs::write(repo.join("local"), "candidate").unwrap();
            f.git(repo, ["add", "-f", "local"]);
        }
        if n == 4 {
            f.git(repo, ["rm", "local"]);
        }
        f.git(repo, ["commit", "-m", &format!("Step {n}")]);
        f.git(repo, ["tag", &format!("step-{n}")]);
    }
    f
}

fn id(f: &GitFixture, repo: &Path, revision: &str) -> String {
    String::from_utf8(f.git(repo, ["rev-parse", "--verify", revision]))
        .unwrap()
        .trim_end()
        .to_owned()
}

fn act(
    tree: &Worktree,
    session: &BisectSession,
    action: BisectAction,
    refresh: &RefreshQueue,
) -> Option<BisectSession> {
    tree.prepare_bisect_action(session, action)
        .unwrap()
        .execute(refresh, |_| {})
        .unwrap()
}

#[test]
fn finds_first_bad_and_restores_the_original_branch() {
    let f = history();
    let tree = Worktree::discover(&f.repo).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let mut session = tree
        .prepare_bisect_start(OsStr::new("step-0"), OsStr::new("step-5"))
        .unwrap()
        .execute(&refresh, |_| {})
        .unwrap()
        .unwrap();
    assert_eq!(session.origin, BisectOrigin::Branch("main".into()));
    for _ in 0..5 {
        assert_eq!(Some(session.clone()), tree.bisect_session().unwrap());
        let BisectPhase::Testing(candidate) = &session.phase else {
            break;
        };
        assert_eq!(*candidate, id(&f, &f.repo, "HEAD"));
        let result = fs::read_to_string(f.repo.join("result")).unwrap();
        let action = if result.parse::<u32>().unwrap() < 3 {
            BisectAction::Good
        } else {
            BisectAction::Bad
        };
        session = act(&tree, &session, action, &refresh).unwrap();
    }
    assert_eq!(
        session.phase,
        BisectPhase::FirstBad(id(&f, &f.repo, "step-3"))
    );
    assert!(act(&tree, &session, BisectAction::Reset, &refresh).is_none());
    assert_eq!(
        f.git(&f.repo, ["symbolic-ref", "--short", "HEAD"]),
        b"main\n"
    );
    assert_eq!(id(&f, &f.repo, "HEAD"), id(&f, &f.repo, "step-5"));
}

#[test]
fn resumes_an_external_session_and_reports_native_skip_candidates() {
    let f = history();
    f.git(&f.repo, ["bisect", "start", "step-4", "step-1"]);
    let tree = Worktree::discover(&f.repo).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let mut session = tree.bisect_session().unwrap().unwrap();
    for _ in 0..2 {
        assert!(matches!(&session.phase, BisectPhase::Testing(_)));
        session = act(&tree, &session, BisectAction::Skip, &refresh).unwrap();
    }
    let mut expected: Vec<_> = ["step-2", "step-3", "step-4"]
        .map(|rev| id(&f, &f.repo, rev))
        .into();
    expected.sort();
    assert_eq!(session.phase, BisectPhase::Ambiguous(expected));
    assert_eq!(Some(session.clone()), tree.bisect_session().unwrap());
    assert!(act(&tree, &session, BisectAction::Reset, &refresh).is_none());
}

#[test]
fn cancels_in_a_linked_worktree_and_restores_its_detached_origin() {
    let f = history();
    let linked = f.add_worktree("bisect");
    let linked_tree = Worktree::discover(&linked).unwrap();
    let main_tree = Worktree::discover(&f.repo).unwrap();
    let origin = id(&f, &linked, "HEAD");
    let (refresh, _) = RefreshQueue::channel();
    let session = linked_tree
        .prepare_bisect_start(OsStr::new("step-0"), OsStr::new("step-5"))
        .unwrap()
        .execute(&refresh, |_| {})
        .unwrap()
        .unwrap();
    assert_eq!(session.origin, BisectOrigin::Detached(origin.clone()));
    assert!(matches!(session.phase, BisectPhase::Testing(_)));
    assert!(main_tree.bisect_session().unwrap().is_none());
    assert!(act(&linked_tree, &session, BisectAction::Reset, &refresh).is_none());
    assert_eq!(id(&f, &linked, "HEAD"), origin);
    assert_eq!(
        f.git(&f.repo, ["symbolic-ref", "--short", "HEAD"]),
        b"main\n"
    );
    assert!(
        !f.command(&linked)
            .args(["symbolic-ref", "-q", "HEAD"])
            .status()
            .unwrap()
            .success()
    );
    let batch = refresh.drain();
    assert_eq!(
        batch.worktrees.into_iter().collect::<Vec<_>>(),
        [linked_tree]
    );
    assert!(batch.repositories.is_empty());
}

#[test]
fn no_checkout_and_custom_terms_are_read_only() {
    for options in [
        &["--no-checkout"][..],
        &["--term-good=old", "--term-bad=new"][..],
    ] {
        let f = history();
        let tree = Worktree::discover(&f.repo).unwrap();
        let args = ["bisect", "start"]
            .into_iter()
            .chain(options.iter().copied())
            .chain(["step-5", "step-0"]);
        f.git(&f.repo, args);
        let session = tree.bisect_session().unwrap().unwrap();
        assert!(matches!(session.phase, BisectPhase::Testing(_)));
        assert!(!session.writable());
        assert!(
            tree.prepare_bisect_action(&session, BisectAction::Good)
                .is_err()
        );
        assert!(
            tree.prepare_bisect_action(&session, BisectAction::Reset)
                .is_err()
        );
        assert_eq!(Some(session), tree.bisect_session().unwrap());
    }
}

#[test]
fn refuses_to_restore_a_branch_taken_by_another_worktree_after_confirmation() {
    let f = history();
    let linked = f.add_worktree("linked");
    let tree = Worktree::discover(&f.repo).unwrap();
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let session = tree.bisect_session().unwrap().unwrap();
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Reset)
        .unwrap();
    f.git(&linked, ["checkout", "--ignore-other-worktrees", "main"]);
    let (refresh, _) = RefreshQueue::channel();
    let error = plan.execute(&refresh, |_| {}).err().unwrap();
    assert!(error.to_string().contains("another worktree"), "{error}");
    assert_eq!(Some(session), tree.bisect_session().unwrap());
    assert_eq!(
        f.git(&linked, ["symbolic-ref", "--short", "HEAD"]),
        b"main\n"
    );
}

#[test]
fn protects_ignored_candidate_files_created_after_confirmation() {
    let f = history();
    let tree = Worktree::discover(&f.repo).unwrap();
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let session = tree.bisect_session().unwrap().unwrap();
    assert_eq!(
        session.phase,
        BisectPhase::Testing(id(&f, &f.repo, "step-2"))
    );
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Good)
        .unwrap();
    let path = f.repo.join("local");
    fs::write(&path, "keep these bytes").unwrap();
    let (refresh, _) = RefreshQueue::channel();
    assert!(plan.execute(&refresh, |_| {}).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "keep these bytes");
    assert_eq!(Some(session), tree.bisect_session().unwrap());
}

#[test]
fn protects_modified_tracked_and_ignored_files_during_restore() {
    let f = history();
    f.git(&f.repo, ["checkout", "-b", "origin", "step-3"]);
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let tree = Worktree::discover(&f.repo).unwrap();
    let session = tree.bisect_session().unwrap().unwrap();
    assert_eq!(
        tree.operation().unwrap().unwrap().kind,
        OperationKind::Bisect
    );
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Reset)
        .unwrap();
    let path = f.repo.join("local");
    fs::write(&path, "ignored").unwrap();
    let (refresh, _) = RefreshQueue::channel();
    assert!(plan.execute(&refresh, |_| {}).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "ignored");
    fs::remove_file(path).unwrap();
    let result = f.repo.join("result");
    fs::write(&result, "modified").unwrap();
    assert!(plan.execute(&refresh, |_| {}).is_err());
    assert_eq!(fs::read_to_string(result).unwrap(), "modified");
    assert_eq!(Some(session), tree.bisect_session().unwrap());
}

#[test]
fn an_external_mark_or_endpoint_move_invalidates_a_prepared_write() {
    let f = history();
    let tree = Worktree::discover(&f.repo).unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let plan = tree
        .prepare_bisect_start(OsStr::new("step-0"), OsStr::new("step-5"))
        .unwrap();
    f.git(&f.repo, ["tag", "-f", "step-5", "step-4"]);
    assert!(matches!(
        plan.execute(&refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    assert!(tree.bisect_session().unwrap().is_none());
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let session = tree.bisect_session().unwrap().unwrap();
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Skip)
        .unwrap();
    f.git(&f.repo, ["bisect", "good"]);
    assert!(matches!(
        plan.execute(&refresh, |_| {}),
        Err(WriteError::Stale)
    ));
    assert_ne!(Some(session), tree.bisect_session().unwrap());
}

#[test]
fn refuses_a_branch_that_shadows_the_next_candidate_id() {
    let f = history();
    let tree = Worktree::discover(&f.repo).unwrap();
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let session = tree.bisect_session().unwrap().unwrap();
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Bad)
        .unwrap();
    let candidate = id(&f, &f.repo, "step-1");
    f.git(
        &f.repo,
        ["update-ref", &format!("refs/heads/{candidate}"), "step-3"],
    );
    let path = f.repo.join("local");
    fs::write(&path, "unchanged").unwrap();
    let (refresh, _) = RefreshQueue::channel();
    let error = plan.execute(&refresh, |_| {}).err().unwrap();
    assert!(error.to_string().contains("commit ID"), "{error}");
    assert_eq!(fs::read_to_string(path).unwrap(), "unchanged");
    assert_eq!(Some(session), tree.bisect_session().unwrap());
}

#[test]
fn a_missing_starting_branch_preserves_the_session_and_blocks_another_sequencer() {
    let f = history();
    let tree = Worktree::discover(&f.repo).unwrap();
    f.git(&f.repo, ["bisect", "start", "step-5", "step-0"]);
    let session = tree.bisect_session().unwrap().unwrap();
    assert!(
        tree.prepare_operation(OperationRequest::Merge("step-5".into()))
            .is_err()
    );
    let plan = tree
        .prepare_bisect_action(&session, BisectAction::Reset)
        .unwrap();
    f.git(&f.repo, ["update-ref", "-d", "refs/heads/main"]);
    let (refresh, _) = RefreshQueue::channel();
    let error = plan.execute(&refresh, |_| {}).err().unwrap();
    assert!(
        error.to_string().contains("starting branch is unavailable"),
        "{error}"
    );
    assert_eq!(Some(session), tree.bisect_session().unwrap());
}
