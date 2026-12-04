mod support;

use patchfolio::git::{
    GitError,
    history::{self, HistoryFilter, HistoryQuery, PathPreview},
    repository::Worktree,
};
use patchfolio::storage::{
    AppSettings, Appearance, Language, ProjectWindow, SessionEntry, SessionFilter, SessionLayout,
    SessionProject, SessionSettings,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use support::GitFixture;

#[test]
fn restores_workspace_preferences_and_filters_without_dropping_missing_paths() {
    let fixture = GitFixture::new();
    let linked = fixture.add_worktree("linked with spaces").into_os_string();
    let root = fixture.repo.clone().into_os_string();
    let project = fixture.root().as_os_str().to_owned();
    let settings_path = fixture.root().join("config").join("settings.json");
    fs::create_dir(settings_path.parent().unwrap()).unwrap();
    fs::write(
        &settings_path,
        r#"{"languagePreference":"zh-CN","appearance":"dark"}"#,
    )
    .unwrap();
    let old = AppSettings::load(&settings_path).unwrap();
    assert_eq!(old.language_preference, Language::Chinese);
    assert_eq!(old.appearance, Appearance::Dark);
    assert_eq!(old.project_window, ProjectWindow::Ask);
    assert_eq!(old.session, SessionSettings::default());

    let settings = AppSettings {
        project_window: ProjectWindow::New,
        session: SessionSettings {
            projects: vec![
                SessionProject {
                    path: project.clone(),
                    recursive: true,
                    entry: SessionEntry::History,
                    pinned_worktrees: vec![root.clone(), linked.clone()],
                    active_worktree: Some(linked.clone()),
                    filters: vec![
                        SessionFilter {
                            worktree: Some(linked.clone()),
                            filter: HistoryFilter {
                                author: "Guest".into(),
                                refs: vec!["refs/heads/main".into()],
                                since: "2024-02-01".into(),
                                until: "2025-02-01".into(),
                                path: Some(PathBuf::from("src/账号.rs")),
                                keyword: "ready [1]".into(),
                            },
                        },
                        SessionFilter {
                            worktree: None,
                            filter: HistoryFilter {
                                keyword: "overview".into(),
                                ..HistoryFilter::default()
                            },
                        },
                    ],
                },
                SessionProject {
                    path: root,
                    entry: SessionEntry::Changes,
                    ..SessionProject::default()
                },
            ],
            active_project: Some(project),
            layout: SessionLayout {
                graph_at_bottom: true,
                changes: Some(260.),
                stacked_changes: Some(180.),
                references: Some(241.),
                graph: Some(333.),
            },
        },
        ..old
    };
    settings.save(&settings_path).unwrap();
    fs::remove_dir_all(Path::new(&linked)).unwrap();
    assert_eq!(AppSettings::load(&settings_path).unwrap(), settings);
    assert!(
        AppSettings::default()
            .save(&settings_path.join("blocked"))
            .is_err()
    );
    assert_eq!(AppSettings::load(&settings_path).unwrap(), settings);
}

#[cfg(unix)]
#[test]
fn session_round_trips_native_paths_and_reference_names() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    let directory = tempfile::tempdir().unwrap();
    let settings_path = directory.path().join("settings.json");
    let raw = OsString::from_vec(b"native-\xff".to_vec());
    let settings = AppSettings {
        session: SessionSettings {
            projects: vec![SessionProject {
                path: raw.clone(),
                filters: vec![SessionFilter {
                    filter: HistoryFilter {
                        refs: vec![raw.clone()],
                        path: Some(PathBuf::from(&raw)),
                        ..HistoryFilter::default()
                    },
                    ..SessionFilter::default()
                }],
                ..SessionProject::default()
            }],
            ..SessionSettings::default()
        },
        ..AppSettings::default()
    };
    settings.save(&settings_path).unwrap();
    assert_eq!(AppSettings::load(&settings_path).unwrap(), settings);
}

#[test]
fn finds_history_and_previews_the_exact_committed_search_result() {
    let fixture = GitFixture::new();
    let text_path = "-示例 needle.rs";
    fs::write(fixture.repo.join(text_path), "fn ready() {}\n").unwrap();
    fs::write(fixture.repo.join("needle.payload"), "unknown suffix\n").unwrap();
    fs::write(fixture.repo.join("needle.bin"), [0, 1, 2]).unwrap();
    fs::write(fixture.repo.join("large.bin"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
    fixture.git(&fixture.repo, ["add", "--all"]);
    fixture.git(&fixture.repo, ["commit", "-m", "Prepare [needle] release"]);
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::default();
    let query = HistoryQuery::resolve(
        &tree,
        HistoryFilter {
            keyword: "[Needle]".into(),
            ..HistoryFilter::default()
        },
        1,
        &cancel,
    )
    .unwrap();
    let mut commits = Vec::new();
    query
        .stream(8, &cancel, |page| commits.extend(page.commits))
        .unwrap();
    assert_eq!(commits.len(), 1);

    let paths = history::search_paths(&tree, "  NEEDLE ", 10, &cancel).unwrap();
    assert_eq!(paths.len(), 3);
    assert!(paths.iter().all(|hit| hit.commit_id == commits[0].id));
    assert_eq!(
        history::search_paths(&tree, "needle", 1, &cancel)
            .unwrap()
            .len(),
        1
    );
    assert!(
        history::search_paths(&tree, "missing", 10, &cancel)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        history::search_paths(&tree, "needle", 10, &AtomicBool::new(true)),
        Err(GitError::Cancelled)
    ));
    let large = history::search_paths(&tree, "large.bin", 1, &cancel).unwrap();
    assert_eq!(
        history::preview_path(&tree, &large[0], &cancel).unwrap(),
        PathPreview::TooLarge
    );

    fs::write(fixture.repo.join(text_path), "fn changed() {}\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--", text_path]);
    fixture.git(&fixture.repo, ["commit", "-m", "Update the example"]);
    for hit in paths {
        let expected = match hit.path.to_str().unwrap() {
            "needle.payload" => PathPreview::Text("unknown suffix\n".into()),
            "needle.bin" => PathPreview::Binary,
            other => {
                assert_eq!(other, text_path);
                PathPreview::Text("fn ready() {}\n".into())
            }
        };
        assert_eq!(
            history::preview_path(&tree, &hit, &cancel).unwrap(),
            expected
        );
    }

    fixture.git(&fixture.repo, ["switch", "--orphan", "empty"]);
    assert!(
        history::search_paths(&tree, "needle", 10, &cancel)
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn path_search_preserves_git_paths_with_native_bytes_and_delimiters() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    let fixture = GitFixture::new();
    let path = PathBuf::from(OsString::from_vec(b"-native\t\n\xff".to_vec()));
    fs::write(fixture.repo.join(&path), b"preview\n").unwrap();
    fixture.git(&fixture.repo, ["add", "--all"]);
    fixture.git(&fixture.repo, ["commit", "-m", "Native path"]);
    let tree = Worktree::discover(&fixture.repo).unwrap();
    let cancel = AtomicBool::default();
    let paths = history::search_paths(&tree, "native", 2, &cancel).unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].path, path);
    assert_eq!(
        history::preview_path(&tree, &paths[0], &cancel).unwrap(),
        PathPreview::Text("preview\n".into())
    );
}
