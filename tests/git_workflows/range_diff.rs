use crate::support::GitFixture;
use patchfolio::git::{
    GitError,
    history::{
        commit_detail,
        range_diff::{PairStatus, RangeDiff},
    },
    repository::Worktree,
};
use std::{ffi::OsStr, fs, path::Path, sync::atomic::AtomicBool};

fn revision(fixture: &GitFixture, repo: &Path, name: &str) -> String {
    String::from_utf8(fixture.git(repo, ["rev-parse", "--verify", name]))
        .unwrap()
        .trim_end()
        .to_owned()
}

fn commit(fixture: &GitFixture, repo: &Path, path: &str, text: &str, subject: &str) -> String {
    fs::write(repo.join(path), text).unwrap();
    fixture.git(repo, ["add", "--", path]);
    fixture.git(repo, ["commit", "-m", subject]);
    revision(fixture, repo, "HEAD")
}

fn compare_series(fixture: &GitFixture, repo: &Path, width: usize) {
    let cancel = AtomicBool::default();
    let tree = Worktree::discover(repo).unwrap();
    let base = revision(fixture, repo, "HEAD");
    fixture.git(repo, ["tag", "-a", "base", "-m", "Base"]);
    fixture.git(repo, ["config", "core.abbrev", "5"]);
    fixture.git(repo, ["switch", "-c", "old"]);
    let shared = commit(fixture, repo, "shared", "shared\n", "Keep change");
    let old_change = commit(
        fixture,
        repo,
        "settings",
        "alpha\nbeta\ngamma\nold\ndelta\n",
        "Tune settings",
    );
    let old_tip = commit(fixture, repo, "only-old", "old series\n", "Obsolete change");
    fixture.git(repo, ["switch", "-c", "new", "base"]);
    let new_base = commit(fixture, repo, "baseline", "new base\n", "Advance new base");
    fixture.git(repo, ["tag", "new-base"]);
    fixture.git(repo, ["cherry-pick", &shared]);
    let new_shared = revision(fixture, repo, "HEAD");
    let new_change = commit(
        fixture,
        repo,
        "settings",
        "alpha\nbeta\ngamma\nnew\ndelta\n",
        "Tune settings",
    );
    let new_only = commit(fixture, repo, "only-new", "new series\n", "New change");
    fixture.git(repo, ["switch", "-c", "side", "new-base"]);
    let side = commit(fixture, repo, "side", "side\n", "Side change");
    fixture.git(repo, ["switch", "new"]);
    fixture.git(repo, ["merge", "--no-ff", "side", "-m", "Merge side"]);
    let new_tip = revision(fixture, repo, "HEAD");

    let names = ["base", "old", "new-base", "new"];
    let result = RangeDiff::compare(&tree, names.map(OsStr::new), &cancel).unwrap();
    assert_eq!(
        result.endpoints(),
        &[base.clone(), old_tip.clone(), new_base, new_tip]
    );
    assert_eq!(result.omitted_merges(), [0, 1]);
    let pairs = result.pairs();
    let entries: Vec<_> = pairs
        .iter()
        .map(|pair| {
            (
                pair.status,
                pair.old.as_ref().map(|commit| commit.id.as_str()),
                pair.new.as_ref().map(|commit| commit.id.as_str()),
            )
        })
        .collect();
    for expected in [
        (
            PairStatus::Unchanged,
            Some(shared.as_str()),
            Some(new_shared.as_str()),
        ),
        (
            PairStatus::Modified,
            Some(old_change.as_str()),
            Some(new_change.as_str()),
        ),
        (PairStatus::OldOnly, Some(old_tip.as_str()), None),
        (PairStatus::NewOnly, None, Some(new_only.as_str())),
        (PairStatus::NewOnly, None, Some(side.as_str())),
    ] {
        assert!(entries.contains(&expected), "{entries:?}");
    }
    assert_eq!(entries.len(), 5);
    for (n, pair) in pairs.iter().enumerate() {
        for commit in pair.old.iter().chain(&pair.new) {
            assert_eq!(commit.id.len(), width);
            assert_eq!(
                commit_detail(&tree, &commit.id, &cancel).unwrap().commit.id,
                commit.id
            );
        }
        if pair.status != PairStatus::Modified {
            assert!(result.patch(n, &cancel).is_err());
        }
    }
    let modified = pairs
        .iter()
        .position(|pair| pair.status == PairStatus::Modified)
        .unwrap();
    let pair = &pairs[modified];
    assert_eq!(pair.old.as_ref().unwrap().ordinal, 2);
    let new_order = fixture.git(
        repo,
        [
            "rev-list",
            "--no-merges",
            "--date-order",
            "--reverse",
            "new-base..new",
        ],
    );
    assert_eq!(
        std::str::from_utf8(&new_order)
            .unwrap()
            .lines()
            .nth(pair.new.as_ref().unwrap().ordinal - 1),
        Some(new_change.as_str())
    );
    assert_eq!(pair.subject, "Tune settings");
    let patch = result.patch(modified, &cancel).unwrap();
    assert!(
        patch.contains("-+old") && patch.contains("++new"),
        "{patch}"
    );
    assert!(!patch.contains("only-old") && !patch.contains("only-new"));

    fixture.git(repo, ["branch", "-f", "old", "base"]);
    assert_eq!(result.patch(modified, &cancel).unwrap(), patch);
    let fixed = result.endpoints().each_ref().map(OsStr::new);
    let reopened = RangeDiff::compare(&tree, fixed, &cancel).unwrap();
    assert_eq!(reopened.endpoints(), result.endpoints());
    assert_eq!(reopened.pairs(), pairs);
    assert!(RangeDiff::compare(&tree, names.map(OsStr::new), &cancel).is_err());
    for bad in ["missing-ref", "--help", "HEAD:settings", "base..new"] {
        assert!(
            RangeDiff::compare(
                &tree,
                ["base", bad, "new-base", "new"].map(OsStr::new),
                &cancel
            )
            .is_err()
        );
    }
    assert!(matches!(
        result.patch(modified, &AtomicBool::new(true)),
        Err(GitError::Cancelled)
    ));
}

#[test]
fn range_diff_freezes_sha1_series_and_reads_patch_on_demand() {
    let fixture = GitFixture::new();
    compare_series(&fixture, &fixture.repo, 40);
}

#[test]
fn range_diff_freezes_sha256_series_and_reads_patch_on_demand() {
    let fixture = GitFixture::new();
    let repo = fixture.root().join("sha256");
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
    fixture.git(&repo, ["config", "user.name", "Patchfolio"]);
    fixture.git(&repo, ["config", "user.email", "fixture@example.invalid"]);
    fixture.git(&repo, ["commit", "--allow-empty", "-m", "Initial"]);
    compare_series(&fixture, &repo, 64);
}
