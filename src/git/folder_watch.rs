//! One watcher covers overlapping checkouts and shared Git directories within a folder workspace.
use super::{RefreshQueue, Worktree, watch_config};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, RwLock, mpsc},
    thread,
};

/// The optional worktree requests a registration acknowledgement even if coverage is unchanged.
pub(crate) type Membership = mpsc::Sender<(Vec<Worktree>, Option<Worktree>)>;
pub(crate) type Coverage = async_channel::Receiver<(Worktree, Option<String>)>;

pub(crate) fn start(queue: RefreshQueue) -> std::io::Result<(Membership, Coverage)> {
    let (send, requests) = mpsc::channel::<(Vec<Worktree>, Option<Worktree>)>();
    let (updates, receive) = async_channel::unbounded();
    thread::Builder::new()
        .name("patchfolio-folder-watch".into())
        .spawn(move || {
            let owners = Arc::new(RwLock::new(Vec::<Worktree>::new()));
            let live = owners.clone();
            let mut watcher = RecommendedWatcher::new(
                move |event: notify::Result<Event>| {
                    for owner in live.read().unwrap_or_else(|e| e.into_inner()).iter() {
                        queue.route(owner, &event);
                    }
                },
                watch_config(),
            );
            let mut registered = BTreeSet::<PathBuf>::new();
            let mut previous = HashMap::new();
            while let Ok((mut members, arrival)) = requests.recv() {
                let mut arrivals: BTreeSet<_> = arrival.into_iter().collect();
                for (latest, arrival) in requests.try_iter() {
                    members = latest;
                    arrivals.extend(arrival);
                }
                *owners.write().unwrap_or_else(|e| e.into_inner()) = members.clone();
                let mut roots: Vec<_> = members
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
                for member in members {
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
                            }
                            Err(e) => {
                                errors.insert(root.clone(), e);
                            }
                        }
                    }
                    let problem = coverage.iter().find_map(|p| errors.get(p).cloned());
                    let state = (coverage, problem.clone());
                    // A member can leave and return between two registration passes.
                    if (arrivals.contains(&member) || previous.get(&member) != Some(&state))
                        && updates.send_blocking((member.clone(), problem)).is_err()
                    {
                        return;
                    }
                    current.insert(member, state);
                }
                previous = current;
            }
        })?;
    Ok((send, receive))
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
