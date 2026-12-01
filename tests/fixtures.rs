mod support;

use std::fs;
use support::GitFixture;

#[test]
fn worktrees_share_the_repository_and_stage_independently() {
    let fixture = GitFixture::new();
    let linked = fixture.add_worktree("linked 工作树");
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let private = ["rev-parse", "--absolute-git-dir"];
    assert_eq!(
        fixture.git(&fixture.repo, common),
        fixture.git(&linked, common)
    );
    assert_ne!(
        fixture.git(&fixture.repo, private),
        fixture.git(&linked, private)
    );

    for (tree, contents) in [(&fixture.repo, "main index"), (&linked, "linked index")] {
        fs::write(tree.join("-变更 文件"), contents).unwrap();
        fixture.git(tree, ["add", "--", "-变更 文件"]);
    }
    assert_eq!(
        fixture.git(&fixture.repo, ["show", ":-变更 文件"]),
        b"main index"
    );
    assert_eq!(
        fixture.git(&linked, ["show", ":-变更 文件"]),
        b"linked index"
    );
}

#[test]
fn concurrent_fixtures_read_only_their_own_git_configuration() {
    let first = GitFixture::new();
    let second = GitFixture::new();
    let home = first.root().join("home");
    fs::write(home.join(".gitconfig"), "[fixture]\n home = first\n").unwrap();
    fs::create_dir(home.join(".config/git")).unwrap();
    fs::write(home.join(".config/git/config"), "[fixture]\n xdg = first\n").unwrap();

    for key in ["fixture.home", "fixture.xdg"] {
        assert_eq!(first.git(&first.repo, ["config", "--get", key]), b"first\n");
        let missing = second
            .command(&second.repo)
            .args(["config", "--get", key])
            .output()
            .unwrap();
        assert_eq!(missing.status.code(), Some(1));
    }
    assert_eq!(
        first.git(&first.repo, ["config", "--local", "user.name"]),
        b"Patchfolio\n"
    );
    assert_eq!(
        first.git(&first.repo, ["log", "-1", "--format=%ae"]),
        b"fixture@example.invalid\n"
    );
}

#[test]
fn dropping_the_fixture_removes_both_worktrees_and_their_configuration() {
    let fixture = GitFixture::new();
    let root = fixture.root().to_owned();
    let linked = fixture.add_worktree("linked");
    assert!(fixture.repo.join(".git").is_dir());
    assert!(linked.join(".git").is_file());
    drop(fixture);
    assert!(!root.try_exists().unwrap());
}

#[test]
fn git_discovery_stops_before_the_parent_of_the_fixture() {
    let fixture = GitFixture::new();
    let output = fixture
        .command(fixture.root())
        .args(["rev-parse", "--git-dir"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[cfg(unix)]
#[test]
fn native_path_arguments_round_trip_through_git() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = GitFixture::new();
    let name = OsStr::from_bytes(b"-a b\t\n\xfe");
    // check-attr also accepts paths that the host filesystem cannot create.
    let args = [
        "check-attr".as_ref(),
        "-z".as_ref(),
        "fixture".as_ref(),
        "--".as_ref(),
        name,
    ];
    assert_eq!(
        fixture.git(&fixture.repo, args),
        b"-a b\t\n\xfe\0fixture\0unspecified\0"
    );
}
