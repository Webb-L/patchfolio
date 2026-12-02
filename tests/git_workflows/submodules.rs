use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use patchfolio::git::{
    Mode,
    repository::{RefreshQueue, Worktree},
    submodules::{self, Submodule, SubmoduleAction, SubmoduleError, SubmoduleOutcome},
};

use crate::support::GitFixture;

const PICKED: &str = "deps/[a]";
const OTHER: &str = "deps/a";
const PICKED_PATHSPEC: &str = ":(top,literal)deps/[a]";

struct Modules {
    parent: GitFixture,
    source: GitFixture,
    tree: Worktree,
    picked: PathBuf,
    other: PathBuf,
    recorded: String,
    newer: String,
}

impl Modules {
    fn new() -> Self {
        let parent = GitFixture::new();
        let source = GitFixture::new();
        fs::write(source.repo.join("file"), "recorded\n").unwrap();
        source.git(&source.repo, ["add", "--", "file"]);
        source.git(&source.repo, ["commit", "-m", "Recorded version"]);
        let recorded = head(&source, &source.repo);
        // The child clone is primed with a permitted local origin. Submodule update itself
        // still uses the application's normal Git transport policy.
        for path in [PICKED, OTHER] {
            parent.git(
                &parent.repo,
                [
                    "-c".as_ref(),
                    "protocol.file.allow=always".as_ref(),
                    "submodule".as_ref(),
                    "add".as_ref(),
                    "--".as_ref(),
                    source.repo.as_os_str(),
                    path.as_ref(),
                ],
            );
        }
        parent.git(&parent.repo, ["commit", "-m", "Two dependencies"]);
        let picked = parent.repo.join(PICKED);
        let other = parent.repo.join(OTHER);
        let tree = Worktree::discover(&parent.repo).unwrap();
        fs::write(source.repo.join("file"), "newer\n").unwrap();
        source.git(&source.repo, ["commit", "-am", "New remote version"]);
        let newer = head(&source, &source.repo);
        Self {
            parent,
            source,
            tree,
            picked,
            other,
            recorded,
            newer,
        }
    }

    fn git(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Vec<u8> {
        self.parent.git(&self.parent.repo, args)
    }

    fn select(&self, path: &str) -> Submodule {
        Submodule::read(&self.tree, Mode::OfflineRead)
            .unwrap()
            .into_iter()
            .find(|entry| entry.path == Path::new(path))
            .unwrap()
    }

    fn apply(&self, action: SubmoduleAction, selected: &[Submodule]) -> Vec<SubmoduleOutcome> {
        submodules::apply(
            &self.tree,
            action,
            selected,
            &RefreshQueue::channel().0,
            &AtomicBool::default(),
            |_| {},
            |_| {},
        )
        .into_iter()
        .map(|result| result.outcome)
        .collect()
    }

    fn fetch_newer(&self, child: &Path) {
        self.parent.git(child, ["fetch", "origin"]);
        self.parent.git(child, ["checkout", "main"]);
        self.parent.git(child, ["reset", "--hard", &self.newer]);
    }
}

fn head(fixture: &GitFixture, repo: &Path) -> String {
    String::from_utf8(fixture.git(repo, ["rev-parse", "HEAD"]))
        .unwrap()
        .trim_end()
        .to_owned()
}

#[test]
fn init_sync_and_update_only_the_literal_selected_module() {
    let m = Modules::new();
    let original_other = fs::read(m.other.join("file")).unwrap();
    let other_url = m.git(["config", "--get", "submodule.deps/a.url"]);
    m.git(["submodule", "deinit", "--", PICKED_PATHSPEC]);
    // Git can leave a bracketed subsection registered after deinit.
    for key in ["submodule.deps/[a].url", "submodule.deps/[a].active"] {
        let status = m
            .parent
            .command(&m.parent.repo)
            .args(["config", "--unset-all", key])
            .status()
            .unwrap();
        assert!(status.success() || status.code() == Some(5));
    }
    let picked = m.select(PICKED);
    assert!(!picked.initialized && picked.head.is_none());
    assert!(matches!(
        m.apply(SubmoduleAction::Init, &[picked])[..],
        [SubmoduleOutcome::Completed]
    ));
    let picked = m.select(PICKED);
    assert!(picked.initialized && picked.head.is_none());
    assert!(!m.picked.join("file").exists());

    let mirror = m.source.root().join("mirror");
    m.source.git(
        m.source.root(),
        [
            "clone".as_ref(),
            m.source.repo.as_os_str(),
            mirror.as_os_str(),
        ],
    );
    m.git([
        "config".as_ref(),
        "-f".as_ref(),
        ".gitmodules".as_ref(),
        "submodule.deps/[a].url".as_ref(),
        mirror.as_os_str(),
    ]);
    let picked = m.select(PICKED);
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[picked])[..],
        [SubmoduleOutcome::Completed]
    ));
    assert_eq!(
        m.git(["config", "--get", "submodule.deps/[a].url"])
            .strip_suffix(b"\n"),
        Some(mirror.as_os_str().as_encoded_bytes())
    );
    m.git(["config", "submodule.deps/[a].update", "!exit 99"]);
    let picked = m.select(PICKED);
    assert_eq!(picked.recorded.as_deref(), Some(m.recorded.as_str()));
    assert!(matches!(
        m.apply(SubmoduleAction::Update, &[picked])[..],
        [SubmoduleOutcome::Completed]
    ));
    let picked = m.select(PICKED);
    assert_eq!(picked.head, picked.recorded);
    assert!(picked.branch.is_none());
    assert_eq!(fs::read(m.other.join("file")).unwrap(), original_other);
    assert_eq!(head(&m.parent, &m.other), m.recorded);
    assert_eq!(
        m.git(["config", "--get", "submodule.deps/a.url"]),
        other_url
    );
}

#[test]
fn changed_address_rewrite_path_or_gitlink_reject_the_confirmed_selection() {
    let m = Modules::new();
    let action = SubmoduleAction::Update;
    let stale = |selected| {
        assert!(matches!(
            m.apply(action, &[selected])[..],
            [SubmoduleOutcome::Failed(SubmoduleError::Stale)]
        ));
        assert_eq!(head(&m.parent, &m.picked), m.recorded);
        assert_eq!(head(&m.parent, &m.other), m.recorded);
    };

    let picked = m.select(PICKED);
    m.git([
        "config",
        "-f",
        ".gitmodules",
        "submodule.deps/[a].url",
        "elsewhere",
    ]);
    stale(picked);

    let picked = m.select(PICKED);
    m.git([
        "config",
        "-f",
        ".gitmodules",
        "--add",
        "submodule.deps/[a].url",
        "another-target",
    ]);
    stale(picked);

    let picked = m.select(PICKED);
    m.git([
        "config".as_ref(),
        "url.https://guest:password@example.invalid/private?token=secret.insteadOf".as_ref(),
        m.source.repo.as_os_str(),
    ]);
    stale(picked);
    let picked = m.select(PICKED);
    m.parent.git(
        &m.picked,
        [
            "config".as_ref(),
            "url.https://guest:password@example.invalid/private?token=secret.insteadOf".as_ref(),
            m.source.repo.as_os_str(),
        ],
    );
    stale(picked);
    let shown = m.select(PICKED).address(action).unwrap();
    assert!(shown.contains("example.invalid"));
    for secret in ["guest", "password", "private", "secret", "token"] {
        assert!(!shown.contains(secret), "{shown}");
    }

    let picked = m.select(PICKED);
    m.git([
        "update-index",
        "--cacheinfo",
        &format!("160000,{},{}", m.newer, PICKED),
    ]);
    stale(picked);

    let picked = m.select(PICKED);
    m.git([
        "config",
        "-f",
        ".gitmodules",
        "submodule.deps/[a].path",
        "deps/moved",
    ]);
    stale(picked);
}

#[test]
fn update_reports_conflict_dirty_and_unreferenced_commit_without_touching_them() {
    use std::io::Write;
    use std::process::Stdio;

    let m = Modules::new();
    let mut git = m
        .parent
        .command(&m.parent.repo)
        .args(["update-index", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        git.stdin.take().unwrap(),
        "0 {}\t{PICKED}\n160000 {} 2\t{PICKED}",
        "0".repeat(40),
        m.recorded
    )
    .unwrap();
    assert!(git.wait().unwrap().success());
    assert!(matches!(
        m.apply(SubmoduleAction::Update, &[m.select(PICKED)])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Conflict)]
    ));
    let index = m.git(["ls-files", "--stage"]);
    assert_eq!(head(&m.parent, &m.picked), m.recorded);

    m.fetch_newer(&m.other);
    fs::write(m.other.join("file"), "local\n").unwrap();
    assert!(matches!(
        m.apply(SubmoduleAction::Update, &[m.select(OTHER)])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Dirty)]
    ));
    assert_eq!(fs::read(m.other.join("file")).unwrap(), b"local\n");
    assert_eq!(head(&m.parent, &m.other), m.newer);
    m.parent.git(&m.other, ["reset", "--hard", &m.newer]);
    m.parent.git(&m.other, ["checkout", "--detach"]);
    m.parent.git(
        &m.other,
        [
            "-c",
            "user.email=local@example.invalid",
            "-c",
            "user.name=Local",
            "commit",
            "--allow-empty",
            "-m",
            "Unreferenced",
        ],
    );
    let orphan = head(&m.parent, &m.other);
    assert!(matches!(
        m.apply(SubmoduleAction::Update, &[m.select(OTHER)])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Unreferenced)]
    ));
    assert_eq!(head(&m.parent, &m.other), orphan);
    assert_eq!(m.git(["ls-files", "--stage"]), index);
}

#[test]
fn stops_between_modules_and_reports_the_finished_checkout() {
    let m = Modules::new();
    for child in [&m.picked, &m.other] {
        m.fetch_newer(child);
    }
    let stop = AtomicBool::default();
    let results = submodules::apply(
        &m.tree,
        SubmoduleAction::Update,
        &[m.select(PICKED), m.select(OTHER)],
        &RefreshQueue::channel().0,
        &stop,
        |_| {},
        |_| stop.store(true, Ordering::Release),
    );
    assert!(matches!(results[0].outcome, SubmoduleOutcome::Completed));
    assert!(matches!(results[1].outcome, SubmoduleOutcome::Stopped));
    assert_eq!(
        results[0].actual.as_ref().unwrap().head.as_deref(),
        Some(m.recorded.as_str())
    );
    assert_eq!(head(&m.parent, &m.picked), m.recorded);
    assert_eq!(head(&m.parent, &m.other), m.newer);
}

#[test]
fn fetches_only_the_recorded_commit_and_reports_a_second_dirty_module() {
    let m = Modules::new();
    m.git([
        "update-index",
        "--cacheinfo",
        &format!("160000,{},{}", m.newer, PICKED),
    ]);
    m.parent
        .git(&m.picked, ["config", "protocol.file.allow", "always"]);
    let exclude = Worktree::discover(&m.other).unwrap().git_dir.join("info");
    fs::create_dir_all(&exclude).unwrap();
    fs::write(exclude.join("exclude"), "secret\n").unwrap();
    fs::write(m.other.join("secret"), "local bytes").unwrap();
    let results = submodules::apply(
        &m.tree,
        SubmoduleAction::Update,
        &[m.select(PICKED), m.select(OTHER)],
        &RefreshQueue::channel().0,
        &AtomicBool::default(),
        |_| {},
        |_| {},
    );
    assert!(
        matches!(results[0].outcome, SubmoduleOutcome::Completed),
        "{:?}",
        results[0].outcome
    );
    assert!(matches!(
        results[1].outcome,
        SubmoduleOutcome::Failed(SubmoduleError::Dirty)
    ));
    assert_eq!(
        results[0].actual.as_ref().unwrap().head.as_deref(),
        Some(m.newer.as_str())
    );
    assert_eq!(
        results[1].actual.as_ref().unwrap().head.as_deref(),
        Some(m.recorded.as_str())
    );
    assert_eq!(head(&m.parent, &m.picked), m.newer);
    assert_eq!(head(&m.parent, &m.other), m.recorded);
    assert_eq!(fs::read(m.other.join("secret")).unwrap(), b"local bytes");
}

#[test]
fn relative_addresses_follow_the_parent_branch_remote_and_its_rewrite() {
    let m = Modules::new();
    m.git(["config", "branch.main.remote", "project"]);
    m.git([
        "config",
        "remote.project.url",
        "https://project.example/owner/parent.git",
    ]);
    m.git([
        "config",
        "-f",
        ".gitmodules",
        "submodule.deps/[a].url",
        "../module.git",
    ]);
    m.git([
        "config",
        "url.https://mirror.example/.insteadOf",
        "https://project.example/owner/",
    ]);
    let picked = m.select(PICKED);
    let shown = picked.address(SubmoduleAction::Sync).unwrap();
    let (parent, child) = shown.split_once(" · ").unwrap();
    assert!(parent.starts_with("https://mirror.example/… ["), "{shown}");
    assert!(child.starts_with("https://project.example/… ["), "{shown}");
    assert!(!shown.contains("module.git"), "{shown}");
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[picked])[..],
        [SubmoduleOutcome::Completed]
    ));
    let synced = b"https://project.example/owner/module.git\n";
    assert_eq!(m.git(["config", "--get", "submodule.deps/[a].url"]), synced);
    assert_eq!(
        m.parent
            .git(&m.picked, ["config", "--get", "remote.origin.url"]),
        synced
    );

    let picked = m.select(PICKED);
    m.git(["config", "branch.main.remote", "elsewhere"]);
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[picked])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Stale)]
    ));
    assert_eq!(m.git(["config", "--get", "submodule.deps/[a].url"]), synced);

    m.git([
        "config",
        "-f",
        ".gitmodules",
        "--unset",
        "submodule.deps/[a].url",
    ]);
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[m.select(PICKED)])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::MissingAddress)]
    ));
    assert_eq!(m.git(["config", "--get", "submodule.deps/[a].url"]), synced);
}

#[test]
fn sync_changes_the_displayed_target_without_disclosing_the_url_path() {
    let m = Modules::new();
    let old = "https://first:password@example.invalid/old-path.git?token=old";
    let new = "https://other:credential@example.invalid/new-path.git?token=new#fragment";
    m.parent
        .git(&m.picked, ["config", "remote.origin.url", old]);
    let before = m.select(PICKED).address(SubmoduleAction::Update).unwrap();
    m.git(["config", "-f", ".gitmodules", "submodule.deps/[a].url", new]);
    let target = m.select(PICKED);
    let preview = target.address(SubmoduleAction::Sync).unwrap();
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[target])[..],
        [SubmoduleOutcome::Completed]
    ));
    let after = m.select(PICKED).address(SubmoduleAction::Update).unwrap();
    assert_ne!(before, after);
    assert_eq!(preview, after);
    for shown in [&before, &after] {
        assert!(shown.starts_with("https://example.invalid/… ["), "{shown}");
        for private in [
            "password",
            "credential",
            "old-path",
            "new-path",
            "token",
            "fragment",
        ] {
            assert!(!shown.contains(private), "{shown}");
        }
    }
    m.parent.git(
        &m.picked,
        [
            "config",
            "remote.origin.url",
            "https://example.invalid/new-path.git",
        ],
    );
    assert_eq!(
        m.select(PICKED).address(SubmoduleAction::Update).as_deref(),
        Some(after.as_str())
    );
}

#[test]
fn a_gitfile_cannot_redirect_a_submodule_action_to_another_repository() {
    let m = Modules::new();
    let external_git = m
        .source
        .git(&m.source.repo, ["rev-parse", "--absolute-git-dir"]);
    let external_git = std::str::from_utf8(&external_git)
        .unwrap()
        .strip_suffix('\n')
        .unwrap();
    let config = Path::new(external_git).join("config");
    let unchanged = fs::read(&config).unwrap();
    m.git(["config", "submodule.deps/[a].gitdir", external_git]);
    assert!(matches!(
        m.apply(SubmoduleAction::Update, &[m.select(PICKED)])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::UnsafePath)]
    ));
    m.git(["config", "--unset", "submodule.deps/[a].gitdir"]);
    let old = m.select(PICKED);
    fs::write(m.picked.join(".git"), format!("gitdir: {external_git}\n")).unwrap();
    assert_eq!(
        Worktree::discover(&m.picked).unwrap().git_dir,
        Worktree::discover(&m.source.repo).unwrap().git_dir
    );
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[old])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Stale)]
    ));
    for action in [
        SubmoduleAction::Init,
        SubmoduleAction::Sync,
        SubmoduleAction::Update,
    ] {
        assert!(matches!(
            m.apply(action, &[m.select(PICKED)])[..],
            [SubmoduleOutcome::Failed(SubmoduleError::UnsafePath)]
        ));
    }
    assert_eq!(fs::read(config).unwrap(), unchanged);
    assert_eq!(head(&m.source, &m.source.repo), m.newer);
}

#[test]
fn accepts_embedded_admin_dirs_and_the_linked_parents_own_modules() {
    let m = Modules::new();
    let admin = Worktree::discover(&m.other).unwrap().git_dir;
    let embedded = m.other.join(".git");
    fs::remove_file(&embedded).unwrap();
    fs::rename(&admin, &embedded).unwrap();
    let config = embedded.join("config");
    m.git([
        "config".as_ref(),
        "--file".as_ref(),
        config.as_os_str(),
        "--unset".as_ref(),
        "core.worktree".as_ref(),
    ]);
    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[m.select(OTHER)])[..],
        [SubmoduleOutcome::Completed]
    ));

    let root = m.parent.add_worktree("linked-parent");
    m.parent.git(
        &root,
        [
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--",
            PICKED_PATHSPEC,
        ],
    );
    let tree = Worktree::discover(&root).unwrap();
    let child = Worktree::discover(&root.join(PICKED)).unwrap();
    assert_eq!(
        child.git_dir,
        tree.git_dir
            .join("modules")
            .join(PICKED)
            .canonicalize()
            .unwrap()
    );
    let row = Submodule::read(&tree, Mode::OfflineRead)
        .unwrap()
        .into_iter()
        .find(|row| row.path == Path::new(PICKED))
        .unwrap();
    let results = submodules::apply(
        &tree,
        SubmoduleAction::Sync,
        &[row],
        &RefreshQueue::channel().0,
        &AtomicBool::default(),
        |_| {},
        |_| {},
    );
    assert!(matches!(results[0].outcome, SubmoduleOutcome::Completed));
}

#[test]
fn detects_a_replaced_child_even_when_its_paths_head_and_config_match() {
    let m = Modules::new();
    let old = m.select(PICKED);
    let child = Worktree::discover(&m.picked).unwrap();
    let replacement = m.parent.root().join("replacement");
    m.parent.git(
        m.parent.root(),
        [
            "clone".as_ref(),
            "--no-checkout".as_ref(),
            m.source.repo.as_os_str(),
            replacement.as_os_str(),
        ],
    );
    m.parent
        .git(&replacement, ["update-ref", "refs/heads/main", &m.recorded]);
    fs::copy(
        child.git_dir.join("config"),
        replacement.join(".git/config"),
    )
    .unwrap();
    fs::rename(&child.git_dir, m.parent.root().join("original-child")).unwrap();
    fs::rename(replacement.join(".git"), &child.git_dir).unwrap();
    assert_eq!(Worktree::discover(&m.picked).unwrap(), child);

    assert!(matches!(
        m.apply(SubmoduleAction::Sync, &[old])[..],
        [SubmoduleOutcome::Failed(SubmoduleError::Stale)]
    ));
    assert_eq!(head(&m.parent, &m.picked), m.recorded);
}

#[test]
fn fresh_clone_uses_its_own_url_rewrites() {
    let m = Modules::new();
    let cached = Worktree::discover(&m.other).unwrap().git_dir;
    m.git(["submodule", "deinit", "--", OTHER]);
    fs::rename(cached, m.parent.root().join("original-child")).unwrap();
    m.git([
        "config".as_ref(),
        "url.https://parent-only.invalid/.insteadOf".as_ref(),
        m.source.repo.as_os_str(),
    ]);
    let target = m.select(OTHER);
    assert!(target.head.is_none());
    let shown = target.address(SubmoduleAction::Init).unwrap();
    assert!(
        shown.starts_with("https://parent-only.invalid/… ["),
        "{shown}"
    );
    assert_eq!(
        target.address(SubmoduleAction::Update).as_deref(),
        m.source.repo.to_str()
    );
}
