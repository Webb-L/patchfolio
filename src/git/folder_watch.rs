//! One watcher covers overlapping checkouts and shared Git directories within a folder workspace.
use super::{RefreshQueue, Worktree, watch_config};
#[cfg(any(test, not(target_os = "linux")))]
use notify::RecommendedWatcher;
use notify::{Event, RecursiveMode, Watcher};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock, mpsc},
    thread,
};

#[cfg(target_os = "linux")]
#[path = "watch_scope.rs"]
mod watch_scope;
#[cfg(target_os = "linux")]
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
#[cfg(target_os = "linux")]
use watch_scope::WatchScope;

type Members = (Vec<Worktree>, Option<Worktree>);

enum Request {
    Members(Members),
    #[cfg(target_os = "linux")]
    Replan,
}

/// The optional worktree requests a registration acknowledgement even if coverage is unchanged.
pub(crate) struct Membership(Arc<mpsc::Sender<Request>>);

impl Membership {
    pub(crate) fn send(&self, members: Members) -> std::io::Result<()> {
        self.0.send(Request::Members(members)).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "worktree watcher stopped")
        })
    }
}

pub(crate) type Coverage = async_channel::Receiver<(Worktree, Option<String>)>;

pub(crate) fn start(queue: RefreshQueue) -> std::io::Result<(Membership, Coverage)> {
    let (send, requests) = mpsc::channel();
    let send = Arc::new(send);
    let (updates, receive) = async_channel::unbounded();
    #[cfg(target_os = "linux")]
    let replan_sender = Arc::downgrade(&send);
    thread::Builder::new()
        .name("patchfolio-folder-watch".into())
        .spawn(move || {
            let owners = Arc::new(RwLock::new(Vec::<Worktree>::new()));
            let live = owners.clone();
            #[cfg(target_os = "linux")]
            let scope = Arc::new(RwLock::new(WatchScope::default()));
            #[cfg(target_os = "linux")]
            let queued = Arc::new(AtomicBool::new(false));
            #[cfg(target_os = "linux")]
            let request_replan = {
                let queued = queued.clone();
                move || {
                    if let Some(sender) = replan_sender.upgrade()
                        && !queued.swap(true, Ordering::Relaxed)
                    {
                        let _ = sender.send(Request::Replan);
                    }
                }
            };
            let handler = {
                #[cfg(target_os = "linux")]
                let request_replan = request_replan.clone();
                #[cfg(target_os = "linux")]
                let scope = scope.clone();
                move |event: notify::Result<Event>| {
                    let live = live.read().unwrap_or_else(|e| e.into_inner());
                    #[cfg(target_os = "linux")]
                    if affects_scope(&event, &live) {
                        request_replan();
                    }
                    for owner in live.iter() {
                        queue.route(owner, &event);
                    }
                    #[cfg(target_os = "linux")]
                    if let Ok(event) = &event {
                        refresh_gitlink_metadata(
                            &scope.read().unwrap_or_else(|e| e.into_inner()),
                            &live,
                            event,
                            &queue,
                        );
                    }
                }
            };
            #[cfg(target_os = "linux")]
            let make_watcher = || {
                let scope = scope.clone();
                notify::INotifyWatcher::new_with_prune(handler.clone(), watch_config(), move |p| {
                    scope
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .should_prune(p)
                })
            };
            #[cfg(target_os = "linux")]
            let mut watcher = make_watcher();
            #[cfg(not(target_os = "linux"))]
            let mut watcher = RecommendedWatcher::new(handler, watch_config());
            let mut registered = BTreeSet::<PathBuf>::new();
            let mut previous = HashMap::new();
            let mut desired = Vec::new();
            while let Ok(request) = requests.recv() {
                #[cfg(target_os = "linux")]
                // Coalesce repository discovery and the events from one checkout or rename.
                thread::sleep(Duration::from_millis(75));
                let mut arrivals = BTreeSet::new();
                #[cfg(target_os = "linux")]
                let mut replan = false;
                for request in std::iter::once(request).chain(requests.try_iter()) {
                    match request {
                        Request::Members((members, arrival)) => {
                            desired = members;
                            arrivals.extend(arrival);
                        }
                        #[cfg(target_os = "linux")]
                        Request::Replan => {
                            queued.store(false, Ordering::Relaxed);
                            replan = true;
                        }
                    }
                }
                #[cfg(target_os = "linux")]
                let mut replaced_roots = BTreeSet::new();
                {
                    let mut owners = owners.write().unwrap_or_else(|e| e.into_inner());
                    #[cfg(target_os = "linux")]
                    {
                        replan |= *owners != desired;
                    }
                    owners.clone_from(&desired);
                }
                #[cfg(target_os = "linux")]
                if replan {
                    let planned = WatchScope::build(&desired);
                    let mut current = scope.write().unwrap_or_else(|e| e.into_inner());
                    if *current != planned {
                        replaced_roots.extend(
                            registered
                                .iter()
                                .filter(|root| current.changes_under(&planned, root))
                                .cloned(),
                        );
                        *current = planned;
                        drop(current);
                        if let Ok(w) = &mut watcher
                            && replaced_roots.iter().any(|root| w.unwatch(root).is_err())
                        {
                            // A root disappeared during a rename. Recreate the watcher to clear it.
                            replaced_roots.clone_from(&registered);
                            drop(watcher);
                            watcher = make_watcher();
                            registered.clear();
                        } else {
                            registered.retain(|path| !replaced_roots.contains(path));
                        }
                    }
                }
                let mut roots: Vec<_> = desired
                    .iter()
                    .flat_map(|t| [&t.root_path, &t.git_dir, &t.common_git_dir])
                    .collect();
                roots.sort_by(|a, b| {
                    a.components()
                        .count()
                        .cmp(&b.components().count())
                        .then_with(|| a.cmp(b))
                });
                roots.dedup();
                let mut needed = BTreeSet::<PathBuf>::new();
                for path in roots {
                    if !path.ancestors().any(|parent| needed.contains(parent)) {
                        needed.insert(path.clone());
                    }
                }
                // Remove obsolete recursive roots before installing their children.
                if let Ok(w) = &mut watcher {
                    for old in registered.difference(&needed) {
                        let _ = w.unwatch(old);
                    }
                }
                registered.retain(|path| needed.contains(path));
                let mut errors = HashMap::new();
                let mut current = HashMap::new();
                #[cfg(target_os = "linux")]
                let mut installed = false;
                for member in &desired {
                    let coverage: BTreeSet<_> =
                        [&member.root_path, &member.git_dir, &member.common_git_dir]
                            .into_iter()
                            .filter_map(|path| {
                                path.ancestors()
                                    .find(|p| needed.contains(*p))
                                    .map(|p| p.to_owned())
                            })
                            .collect();
                    // A worktree can start reading as soon as its own roots are covered.
                    for root in &coverage {
                        if registered.contains(root) || errors.contains_key(root) {
                            continue;
                        }
                        let result = match &mut watcher {
                            Ok(w) => w
                                .watch(root, RecursiveMode::Recursive)
                                .map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        };
                        match result {
                            Ok(()) => {
                                registered.insert(root.clone());
                                #[cfg(target_os = "linux")]
                                {
                                    installed = true;
                                }
                            }
                            Err(e) => {
                                errors.insert(root.clone(), e);
                            }
                        }
                    }
                    let problem = coverage.iter().find_map(|p| errors.get(p).cloned());
                    let state = (coverage, problem.clone());
                    let changed = arrivals.contains(member) || previous.get(member) != Some(&state);
                    #[cfg(target_os = "linux")]
                    let changed = changed || !state.0.is_disjoint(&replaced_roots);
                    // A member can leave and return between two registration passes.
                    if changed && updates.send_blocking((member.clone(), problem)).is_err() {
                        return;
                    }
                    current.insert(member.clone(), state);
                }
                previous = current;
                #[cfg(target_os = "linux")]
                if installed {
                    // Catch rule/index writes that happened before the new roots were covered.
                    request_replan();
                }
            }
        })?;
    Ok((Membership(send), receive))
}

#[cfg(target_os = "linux")]
fn affects_scope(event: &notify::Result<Event>, owners: &[Worktree]) -> bool {
    use notify::event::{CreateKind, EventKind, ModifyKind, RemoveKind};

    let Ok(event) = event else { return false };
    if event.need_rescan() {
        return true;
    }
    event.paths.iter().any(|path| {
        if owners.iter().any(|tree| git_scope_input(tree, path)) {
            return true;
        }
        if owners
            .iter()
            .any(|tree| path.starts_with(&tree.git_dir) || path.starts_with(&tree.common_git_dir))
        {
            return false;
        }
        path.file_name().is_some_and(|name| name == ".gitignore")
            || matches!(
                event.kind,
                EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
            )
            || matches!(event.kind, EventKind::Modify(ModifyKind::Name(_))) && path.is_dir()
    })
}

#[cfg(target_os = "linux")]
fn git_scope_input(tree: &Worktree, path: &Path) -> bool {
    if path == tree.root_path
        || (path.parent() == Some(tree.root_path.as_path())
            && path.file_name().is_some_and(|name| name == ".git"))
    {
        return true;
    }
    [&tree.git_dir, &tree.common_git_dir].iter().any(|git_dir| {
        path.strip_prefix(git_dir).is_ok_and(|relative| {
            [
                "",
                "index",
                "config",
                "config.worktree",
                "info",
                "info/exclude",
                "commondir",
                "gitdir",
            ]
            .iter()
            .any(|name| relative == Path::new(name))
        })
    })
}

#[cfg(target_os = "linux")]
fn refresh_gitlink_metadata(
    scope: &WatchScope,
    owners: &[Worktree],
    event: &Event,
    queue: &RefreshQueue,
) {
    for (parent, child) in scope.gitlinks() {
        if event.paths.iter().any(|path| {
            (path.starts_with(&child.git_dir) || path.starts_with(&child.common_git_dir)) && {
                let (local, shared) = super::affected(child, path, event.kind);
                local || shared || git_scope_input(child, path)
            }
        }) {
            // The child's admin directory can be outside every containing worktree.
            queue.refresh_worktree(child);
            for owner in owners
                .iter()
                .filter(|owner| parent.root_path.starts_with(&owner.root_path))
            {
                queue.refresh_worktree(owner);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;
    use std::time::{Duration, Instant};

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_watcher_reports_close_after_write_without_reporting_opens() {
        use notify::event::{AccessKind, AccessMode, EventKind};

        let fixture = GitFixture::new();
        let path = fixture.repo.join("watched");
        std::fs::write(&path, "before").unwrap();
        let (send, recv) = mpsc::channel();
        let mut watcher = RecommendedWatcher::new(
            move |event| {
                let _ = send.send(event);
            },
            watch_config(),
        )
        .unwrap();
        watcher
            .watch(&fixture.repo, RecursiveMode::Recursive)
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
        std::fs::write(&path, "after").unwrap();

        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            let event = recv
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("missing write notification")
                .unwrap();
            assert!(!matches!(
                event.kind,
                EventKind::Access(AccessKind::Open(_))
            ));
            if event.kind == EventKind::Access(AccessKind::Close(AccessMode::Write))
                && event.paths.contains(&path)
            {
                break;
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ignored_directories_rejoin_the_watch_after_rule_or_index_changes() {
        use std::fs;

        let fixture = GitFixture::new();
        fs::write(fixture.repo.join(".gitignore"), "generated/\nforced/\n").unwrap();
        for name in ["generated", "forced"] {
            let dir = fixture.repo.join(name).join("deep");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("sample"), "before").unwrap();
        }
        let member = Worktree::discover(&fixture.repo).unwrap();
        let (queue, wakes) = RefreshQueue::channel();
        let (send, coverage) = start(queue.clone()).unwrap();
        let ready = || {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok((owner, error)) = coverage.try_recv() {
                    assert_eq!(owner, member);
                    assert_eq!(error, None);
                    break;
                }
                assert!(Instant::now() < deadline, "missing watch registration");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let edit = |path: &str| {
            queue.drain();
            fs::write(fixture.repo.join(path), "external edit").unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            while !queue.drain().worktrees.contains(&member) {
                wakes
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("missing external change under a restored watch");
            }
        };

        send.send((vec![member.clone()], None)).unwrap();
        ready();

        fixture.git(&fixture.repo, ["add", "-f", "--", "forced/deep/sample"]);
        ready();
        edit("forced/deep/sample");

        fs::write(fixture.repo.join(".gitignore"), "forced/\n").unwrap();
        ready();
        edit("generated/deep/sample");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn submodule_metadata_refreshes_the_parent_and_invalidates_delegation() {
        use std::{ffi::OsStr, fs};

        let fixture = GitFixture::new();
        let upstream = GitFixture::new();
        fs::write(upstream.repo.join(".gitignore"), "build/\n").unwrap();
        upstream.git(&upstream.repo, ["add", ".gitignore"]);
        upstream.git(&upstream.repo, ["commit", "-m", "Ignore build output"]);
        fixture.git(
            &fixture.repo,
            [
                OsStr::new("-c"),
                OsStr::new("protocol.file.allow=always"),
                OsStr::new("submodule"),
                OsStr::new("add"),
                upstream.repo.as_os_str(),
                OsStr::new("child"),
            ],
        );
        fixture.git(&fixture.repo, ["commit", "-m", "Add submodule"]);
        let parent = Worktree::discover(&fixture.repo).unwrap();
        let child = Worktree::discover(&fixture.repo.join("child")).unwrap();
        let output = child.root_path.join("build/deep/output");
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, "before").unwrap();
        let exclude = child.common_git_dir.join("info/exclude");
        fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        fs::write(&exclude, "scratch.tmp\n").unwrap();
        fs::write(child.root_path.join("scratch.tmp"), "ignored leaf").unwrap();
        let members = vec![parent.clone(), child.clone()];
        let before = WatchScope::build(&members);
        assert!(before.should_prune(&output));

        let (queue, wakes) = RefreshQueue::channel();
        let (send, coverage) = start(queue.clone()).unwrap();
        let ready = || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut installed = BTreeSet::new();
            while installed.len() < members.len() {
                if let Ok((owner, error)) = coverage.try_recv() {
                    assert_eq!(error, None);
                    installed.insert(owner);
                }
                assert!(Instant::now() < deadline, "missing watch registration");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let parent_refresh = || {
            let deadline = Instant::now() + Duration::from_secs(6);
            while !queue.drain().worktrees.contains(&parent) {
                wakes
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("missing parent refresh");
            }
        };
        send.send((members.clone(), None)).unwrap();
        ready();
        queue.drain();
        fs::write(&exclude, "").unwrap();
        parent_refresh();
        assert_eq!(before, WatchScope::build(&members));
        assert!(
            String::from_utf8_lossy(&fixture.git(
                &fixture.repo,
                ["status", "--porcelain=v2", "--ignore-submodules=none"],
            ))
            .contains("S..U")
        );

        fs::write(child.root_path.join(".git"), "gitdir: missing\n").unwrap();
        ready();
        queue.drain();
        fs::write(output, "after identity was lost").unwrap();
        parent_refresh();
    }

    #[test]
    fn a_nested_worktree_remains_watched_when_its_outer_root_leaves() {
        let f = GitFixture::new();
        let nested = f.repo.join("nested");
        std::fs::create_dir(&nested).unwrap();
        f.git(&nested, ["init", "--template=", "-b", "main"]);
        let outer = Worktree::discover(&f.repo).unwrap();
        let inner = Worktree::discover(&nested).unwrap();
        let (queue, wakes) = RefreshQueue::channel();
        let (send, coverage) = start(queue.clone()).unwrap();
        let ready = || {
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                if let Ok((owner, reason)) = coverage.try_recv() {
                    assert!(reason.is_none(), "{reason:?}");
                    if owner == inner {
                        return;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "watch registration did not finish"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        send.send((vec![outer, inner.clone()], None)).unwrap();
        ready();
        send.send((vec![inner.clone()], None)).unwrap();
        ready();
        send.send((vec![inner.clone()], Some(inner.clone())))
            .unwrap();
        ready();
        queue.drain();
        std::fs::write(nested.join("external.txt"), "external").unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if queue.drain().worktrees.contains(&inner) {
                break;
            }
            wakes
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("missing external change");
        }
    }
}
