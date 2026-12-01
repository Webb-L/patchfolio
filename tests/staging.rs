mod support;
use patchfolio::git::{
    changes::{Changes, Review, Scope, Side},
    diff::{FileDiff, FileStatus},
    repository::{RefreshQueue, Worktree, WriteError},
};
use std::{fs, path::Path, sync::atomic::AtomicBool};
use support::GitFixture;

#[test]
fn staging_in_a_linked_worktree_only_changes_its_own_index() {
    let fixture = GitFixture::new();
    let linked = fixture.add_worktree("linked");
    fs::write(fixture.repo.join("draft.txt"), b"main draft\n").unwrap();
    fs::write(linked.join("draft.txt"), b"linked draft\n").unwrap();
    let tree = Worktree::discover(&linked).unwrap();
    let read = AtomicBool::new(false);
    let changes = Changes::read(&tree, &read).unwrap();
    let files = changes.files(Side::Unstaged);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file().path, Path::new("draft.txt"));
    let (queue, _) = RefreshQueue::channel();
    changes
        .review(Side::Unstaged, 0, &read)
        .unwrap()
        .apply(Scope::File, &queue)
        .unwrap();
    assert_eq!(
        fixture.git(&linked, ["show", ":draft.txt"]),
        b"linked draft\n"
    );
    assert!(
        fixture
            .git(&fixture.repo, ["ls-files", "--", "draft.txt"])
            .is_empty()
    );
    assert_eq!(
        fs::read(fixture.repo.join("draft.txt")).unwrap(),
        b"main draft\n"
    );
}

struct Repo {
    f: GitFixture,
    tree: Worktree,
    queue: RefreshQueue,
}
impl Repo {
    fn new() -> Self {
        let f = GitFixture::new();
        let tree = Worktree::discover(&f.repo).unwrap();
        let (queue, _) = RefreshQueue::channel();
        Self { f, tree, queue }
    }
    fn git(&self, args: &[&str]) -> Vec<u8> {
        self.f.git(&self.f.repo, args)
    }
    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.f.repo.join(path), bytes).unwrap();
    }
    fn changes(&self) -> Changes {
        Changes::read(&self.tree, &AtomicBool::new(false)).unwrap()
    }
    fn review(&self, side: Side, name: impl AsRef<Path>) -> Review {
        let changes = self.changes();
        let i = changes
            .files(side)
            .iter()
            .position(|c| c.file().path == name.as_ref())
            .unwrap();
        changes.review(side, i, &AtomicBool::new(false)).unwrap()
    }
    fn apply(&self, side: Side, path: &str, scope: Scope) {
        self.review(side, path).apply(scope, &self.queue).unwrap()
    }
}
const U: Side = Side::Unstaged;
const S: Side = Side::Staged;
fn line(r: &Review, bytes: &[u8]) -> Scope {
    let FileDiff::Text(hunks) = r.diff() else {
        panic!("text expected")
    };
    hunks
        .iter()
        .enumerate()
        .find_map(|(hunk, h)| {
            h.lines
                .iter()
                .position(|l| l.content == bytes)
                .map(|line| Scope::Lines([(hunk, line)].into()))
        })
        .unwrap()
}

#[test]
fn mixed_index_preserves_every_other_line_and_file_in_both_directions() {
    let r = Repo::new();
    let base = (1..=24).map(|n| format!("line {n}\n")).collect::<String>();
    r.write("file", &base);
    r.git(&["add", "file"]);
    r.git(&["commit", "-m", "base"]);
    let staged = base.replace("line 12\n", "line 12\nstaged\n");
    r.write("file", &staged);
    r.git(&["add", "file"]);
    let first = staged.replace("line 2\n", "line 2\nfirst\nsecond\n");
    let work = first.replace("line 23\n", "line 23\nlast\n");
    r.write("file", &work);
    r.write("other", "untouched");
    let original_work = r.git(&["diff"]);
    let v = r.review(U, "file");
    v.apply(line(&v, b"first"), &r.queue).unwrap();
    assert_eq!(
        r.git(&["show", ":file"]),
        first.replace("second\n", "").as_bytes()
    );
    let v = r.review(S, "file");
    v.apply(line(&v, b"first"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":file"]), staged.as_bytes());
    r.apply(U, "file", Scope::Hunk(1));
    assert_eq!(
        r.git(&["show", ":file"]),
        work.replace("first\nsecond\n", "").as_bytes()
    );
    r.apply(S, "file", Scope::Hunk(1));
    assert_eq!(r.git(&["diff"]), original_work);
    r.apply(U, "file", Scope::File);
    assert!(r.git(&["diff"]).is_empty());
    r.apply(S, "file", Scope::File);
    assert!(r.git(&["diff", "--cached"]).is_empty());
    assert_eq!(fs::read(r.f.repo.join("file")).unwrap(), work.as_bytes());
    assert_eq!(r.git(&["ls-files", "--others", "-z"]), b"other\0");
}

#[test]
fn untracked_paths_keep_their_full_index_names_for_whole_and_partial_staging() {
    let r = Repo::new();
    fs::create_dir(r.f.repo.join("one")).unwrap();
    fs::create_dir(r.f.repo.join("two")).unwrap();
    r.write("same", b"root");
    r.write("one/same", b"first\nlast");
    r.write("two/same", b"\0binary\xff");
    r.write("one/-", b"nested dash");
    r.write("-", b"root dash");

    let selected = r.review(U, "one/same");
    selected.apply(line(&selected, b"last"), &r.queue).unwrap();
    assert_eq!(r.git(&["ls-files", "-z"]), b"one/same\0");
    assert_eq!(r.git(&["show", ":one/same"]), b"last");
    r.apply(S, "one/same", Scope::File);
    r.apply(U, "one/same", Scope::File);
    assert_eq!(r.git(&["ls-files", "-z"]), b"one/same\0");
    assert_eq!(r.git(&["show", ":one/same"]), b"first\nlast");

    for (path, expected) in [
        ("two/same", b"\0binary\xff".as_slice()),
        ("same", b"root"),
        ("one/-", b"nested dash"),
        ("-", b"root dash"),
    ] {
        r.apply(U, path, Scope::File);
        assert_eq!(r.git(&["show", &format!(":{path}")]), expected);
    }
    assert_eq!(
        r.git(&["ls-files", "-z"]),
        b"-\0one/-\0one/same\0same\0two/same\0"
    );
    assert_eq!(r.git(&["show", ":one/same"]), b"first\nlast");
}

#[test]
fn unborn_new_and_deleted_files_and_final_newline_round_trip() {
    let r = Repo::new();
    r.git(&["checkout", "--orphan", "new"]);
    assert!(r.changes().head().is_none());
    let name = "-";
    r.write(name, b"first\nlast");
    let v = r.review(U, name);
    v.apply(line(&v, b"last"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":-"]), b"last");
    let v = r.review(U, name);
    v.apply(line(&v, b"first"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":-"]), b"first\nlast");
    let v = r.review(S, name);
    v.apply(line(&v, b"last"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":-"]), b"first\n");
    r.apply(S, name, Scope::File);
    assert!(r.git(&["ls-files"]).is_empty());
    r.apply(U, name, Scope::File);
    r.changes().commit("initial", false, &r.queue).unwrap();
    fs::remove_file(r.f.repo.join(name)).unwrap();
    let v = r.review(U, name);
    v.apply(line(&v, b"first"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":-"]), b"last");
    r.apply(U, name, Scope::Hunk(0));
    assert!(r.git(&["ls-files"]).is_empty());
    let v = r.review(S, name);
    v.apply(line(&v, b"last"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":-"]), b"last");
    r.apply(S, name, Scope::File);
    assert_eq!(r.git(&["show", ":-"]), b"first\nlast");
    assert!(!r.f.repo.join(name).exists());
}

#[test]
fn stale_or_locked_selection_preserves_index_and_serializes_writers() {
    let r = Repo::new();
    r.write("file", "one");
    let v = r.review(U, "file");
    r.write("file", "two");
    assert!(matches!(
        v.apply(Scope::File, &r.queue),
        Err(WriteError::Stale)
    ));
    r.write("other", "other");
    let v = r.review(U, "file");
    r.git(&["add", "other"]);
    let pending = r.changes();
    let lock = r.tree.git_dir.join("index.lock");
    fs::write(&lock, b"someone else").unwrap();
    assert!(matches!(
        v.apply(Scope::File, &r.queue),
        Err(WriteError::Git(_))
    ));
    assert_eq!(fs::read(&lock).unwrap(), b"someone else");
    fs::remove_file(lock).unwrap();
    std::thread::scope(|s| {
        let jobs = (0..2)
            .map(|_| s.spawn(|| v.apply(Scope::File, &r.queue)))
            .collect::<Vec<_>>();
        let results = jobs
            .into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(WriteError::Stale)))
                .count(),
            1
        );
    });
    assert!(matches!(
        pending.commit("wrong index", false, &r.queue),
        Err(WriteError::Stale)
    ));
    let v = r.review(S, "file");
    r.write("file", "three");
    r.git(&["add", "file"]);
    assert!(matches!(
        v.apply(Scope::File, &r.queue),
        Err(WriteError::Stale)
    ));
    let pending = r.changes();
    let file = r.review(S, "file");
    r.git(&["switch", "-c", "same-commit"]);
    assert!(matches!(
        pending.commit("wrong branch", true, &r.queue),
        Err(WriteError::Stale)
    ));
    assert!(matches!(
        file.apply(Scope::File, &r.queue),
        Err(WriteError::Stale)
    ));
    assert_eq!(r.git(&["show", ":file"]), b"three");
}

#[cfg(unix)]
#[test]
fn binary_rename_and_literal_non_utf8_paths_remain_file_scoped() {
    use std::{
        ffi::{OsStr, OsString},
        os::unix::ffi::OsStringExt,
    };
    let r = Repo::new();
    let name = if cfg!(target_os = "macos") {
        OsString::from(":(glob)*\n树")
    } else {
        OsString::from_vec(b":(glob)*\n\xff".to_vec())
    };
    fs::write(r.f.repo.join(&name), b"\0x\xff").unwrap();
    let v = r.review(U, &name);
    assert_eq!(v.diff(), &FileDiff::Binary);
    assert!(!v.partial());
    assert!(v.apply(Scope::Hunk(0), &r.queue).is_err());
    v.apply(Scope::File, &r.queue).unwrap();
    r.git(&["commit", "-m", "binary"]);
    r.f.git(
        &r.f.repo,
        [
            OsStr::new("--literal-pathspecs"),
            "mv".as_ref(),
            "--".as_ref(),
            &name,
            "new name".as_ref(),
        ],
    );
    let v = r.review(S, "new name");
    assert_eq!(v.file().status, FileStatus::Renamed);
    assert_eq!(v.file().old_path.as_deref(), Some(Path::new(&name)));
    assert!(!v.partial());
    v.apply(Scope::File, &r.queue).unwrap();
    assert!(r.git(&["diff", "--cached"]).is_empty());
    assert_eq!(fs::read(r.f.repo.join("new name")).unwrap(), b"\0x\xff");
}

#[cfg(unix)]
#[test]
fn hooks_see_index_lock_and_amend_commits_only_reviewed_index() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new();
    r.write("tracked", "staged");
    r.write(".hidden", "dot");
    r.git(&["add", "--", "tracked", ".hidden"]);
    r.write("tracked", "working");
    r.write(".hidden", "workdot");
    let old = r.git(&["rev-parse", "HEAD"]);
    let staged = r.git(&["diff", "--cached"]);
    let viewed = r.changes();
    fs::create_dir_all(r.tree.git_dir.join("hooks")).unwrap();
    r.git(&["config", "core.hooksPath", ".git/hooks"]);
    let hook = r.tree.git_dir.join("hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\necho rejected >&2\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(viewed.commit("held draft", false, &r.queue).is_err());
    assert_eq!(r.git(&["diff", "--cached"]), staged);
    assert_eq!(r.git(&["rev-parse", "HEAD"]), old);
    fs::write(&hook,"#!/bin/sh\ntest -f .git/index.lock || exit 1\nunset GIT_INDEX_FILE\nif git add -- tracked; then exit 1; fi\nexit 0\n").unwrap();
    viewed.commit("held draft", false, &r.queue).unwrap();
    assert_eq!(r.git(&["show", "HEAD:tracked"]), b"staged");
    assert_eq!(r.git(&["show", "HEAD:.hidden"]), b"dot");
    assert!(matches!(
        viewed.commit("stale", true, &r.queue),
        Err(WriteError::Stale)
    ));
    let previous = r.git(&["rev-parse", "HEAD"]);
    r.changes()
        .commit("amended\n\nbody", true, &r.queue)
        .unwrap();
    assert_ne!(r.git(&["rev-parse", "HEAD"]), previous);
    assert_eq!(r.git(&["rev-parse", "HEAD^"]), old);
    assert_eq!(r.git(&["log", "-1", "--format=%B"]), b"amended\n\nbody\n\n");
    assert_eq!(r.git(&["show", "HEAD:tracked"]), b"staged");
    assert_eq!(fs::read(r.f.repo.join("tracked")).unwrap(), b"working");
}

#[test]
fn disjoint_lines_across_a_rename_preserve_the_name_and_eof() {
    let r = Repo::new();
    let base = (1..=30)
        .map(|i| format!("row {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    r.write("before", &base);
    r.git(&["add", "before"]);
    r.git(&["commit", "-m", "before"]);
    r.git(&["mv", "before", "after"]);
    let changed = base
        .replace("row 2\n", "row 2\nfirst add\n")
        .replace("row 28\n", "row 28\nlast add\n");
    r.write("after", &changed);
    let review = r.review(U, "after");
    let Scope::Lines(mut lines) = line(&review, b"first add") else {
        unreachable!()
    };
    let Scope::Lines(other) = line(&review, b"last add") else {
        unreachable!()
    };
    lines.extend(other);
    review.apply(Scope::Lines(lines), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":after"]), changed.as_bytes());
    let review = r.review(S, "after");
    assert_eq!(review.file().status, FileStatus::Renamed);
    assert!(review.partial());
    review.apply(line(&review, b"first add"), &r.queue).unwrap();
    assert_eq!(
        r.git(&["show", ":after"]),
        changed.replace("first add\n", "").as_bytes()
    );
    assert_eq!(r.git(&["ls-files", "-z"]), b"after\0");
    assert_eq!(
        fs::read(r.f.repo.join("after")).unwrap(),
        changed.as_bytes()
    );
}

#[cfg(unix)]
#[test]
fn symlinks_are_file_only_and_text_attributes_are_applied_to_untracked_content() {
    use std::os::unix::fs::symlink;
    let r = Repo::new();
    r.write(".gitattributes", "*.txt text eol=lf\n");
    r.write("ends120000.txt", b"first\r\nsecond\r\n");
    symlink("destination", r.f.repo.join("link")).unwrap();
    let link = r.review(U, "link");
    assert!(!link.partial());
    link.apply(Scope::File, &r.queue).unwrap();
    assert!(
        r.git(&["ls-files", "--stage", "link"])
            .starts_with(b"120000 ")
    );
    assert_eq!(r.git(&["show", ":link"]), b"destination");
    let text = r.review(U, "ends120000.txt");
    assert!(text.partial());
    text.apply(line(&text, b"second"), &r.queue).unwrap();
    assert_eq!(r.git(&["show", ":ends120000.txt"]), b"second\n");
    assert_eq!(
        fs::read(r.f.repo.join("ends120000.txt")).unwrap(),
        b"first\r\nsecond\r\n"
    );
}

#[test]
fn interrupted_merge_is_preserved_even_after_conflicts_are_staged() {
    let r = Repo::new();
    r.write("conflict", "base");
    r.git(&["add", "conflict"]);
    r.git(&["commit", "-m", "base"]);
    r.git(&["switch", "-c", "topic"]);
    r.write("conflict", "topic");
    r.git(&["commit", "-am", "topic"]);
    r.git(&["switch", "main"]);
    r.write("conflict", "main");
    r.git(&["commit", "-am", "main"]);
    let original = r.git(&["rev-parse", "HEAD"]);
    let before = r.changes();
    assert!(
        !r.f.command(&r.f.repo)
            .args(["merge", "topic"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(r.changes().commit_blocked());
    let conflict = r.review(U, "conflict");
    assert_eq!(conflict.diff(), &FileDiff::Conflict);
    assert!(!conflict.can_apply());
    r.write("conflict", "resolved");
    r.git(&["add", "conflict"]);
    let merge = r.git(&["rev-parse", "MERGE_HEAD"]);
    assert!(matches!(
        before.commit("obsolete", true, &r.queue),
        Err(WriteError::Stale)
    ));
    let resolved = r.changes();
    assert!(resolved.commit_blocked());
    assert!(resolved.commit("keep draft", false, &r.queue).is_err());
    assert_eq!(r.git(&["rev-parse", "HEAD"]), original);
    assert_eq!(r.git(&["rev-parse", "MERGE_HEAD"]), merge);
    assert_eq!(r.git(&["show", ":conflict"]), b"resolved");
}
