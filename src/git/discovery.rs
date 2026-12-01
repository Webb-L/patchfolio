use super::repository::Worktree;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    collections::VecDeque,
    fs, io,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

struct IgnoreRules {
    matcher: Gitignore,
    parent: Option<Rc<Self>>,
}

impl IgnoreRules {
    fn inherit(root: &Path, unreadable: &mut usize) -> Option<Rc<Self>> {
        let repo = root.ancestors().find(|dir| dir.join(".git").exists())?;
        let parents: Vec<_> = root
            .ancestors()
            .skip(1)
            .take_while(|parent| parent.starts_with(repo))
            .collect();
        let mut rules = None;
        for dir in parents.into_iter().rev() {
            match fs::symlink_metadata(dir.join(".gitignore")) {
                Ok(meta) if meta.is_file() => Self::load(dir, &mut rules, unreadable),
                Err(error) if error.kind() != io::ErrorKind::NotFound => *unreadable += 1,
                _ => (),
            }
        }
        rules
    }

    fn load(dir: &Path, rules: &mut Option<Rc<Self>>, unreadable: &mut usize) {
        let mut builder = GitignoreBuilder::new(dir);
        if builder.add(dir.join(".gitignore")).is_some() {
            *unreadable += 1;
        }
        match builder.build() {
            Ok(matcher) if !matcher.is_empty() => {
                *rules = Some(Rc::new(Self {
                    matcher,
                    parent: rules.take(),
                }));
            }
            Ok(_) => (),
            Err(_) => *unreadable += 1,
        }
    }

    fn excludes(rules: Option<&Self>, dir: &Path) -> bool {
        std::iter::successors(rules, |rules| rules.parent.as_deref())
            .map(|rules| rules.matcher.matched(dir, true))
            .find(|matched| !matched.is_none())
            .is_some_and(|matched| matched.is_ignore())
    }
}

/// Report verified worktrees in breadth-first order, pruning ignored and Git metadata directories.
pub(crate) fn search(root: &Path, stop: &AtomicBool, mut found: impl FnMut(Worktree)) -> usize {
    if stop.load(Ordering::Acquire) {
        return 0;
    }
    let mut unreadable = 0;
    let inherited = IgnoreRules::inherit(root, &mut unreadable);
    let mut dirs = VecDeque::from([(root.to_owned(), inherited)]);
    while let Some((dir, mut rules)) = dirs.pop_front() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            unreadable += 1;
            continue;
        };
        let mut children = Vec::new();
        for entry in entries {
            if stop.load(Ordering::Acquire) {
                return unreadable;
            }
            let Ok(entry) = entry else {
                unreadable += 1;
                continue;
            };
            let name = entry.file_name();
            if name == ".git" {
                match Worktree::discover(&dir) {
                    Ok(tree) if dir.canonicalize().ok().as_ref() == Some(&tree.root_path) => {
                        found(tree)
                    }
                    _ => unreadable += 1,
                }
            } else {
                match entry.file_type() {
                    Ok(ty) if ty.is_dir() => children.push(entry.path()),
                    Ok(ty) if ty.is_file() && name == ".gitignore" => {
                        IgnoreRules::load(&dir, &mut rules, &mut unreadable);
                    }
                    Err(_) => unreadable += 1,
                    _ => (),
                }
            }
        }
        children.sort();
        dirs.extend(
            children
                .into_iter()
                .filter(|child| !IgnoreRules::excludes(rules.as_deref(), child))
                .map(|child| (child, rules.clone())),
        );
    }
    unreadable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;
    #[test]
    fn finds_nested_and_linked_worktrees_without_following_links() {
        let fixture = GitFixture::new();
        let linked = fixture.add_worktree("checkout");
        let nested = fixture.repo.join("packages/nested");
        fs::create_dir_all(&nested).unwrap();
        fixture.git(&nested, ["init", "--template=", "-b", "main"]);
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.root(), nested.join("cycle")).unwrap();
        let mut paths = Vec::new();
        let skipped = search(fixture.root(), &AtomicBool::default(), |path| {
            paths.push(path.root_path)
        });
        assert_eq!(
            paths,
            [linked, fixture.repo.clone(), nested].map(|p| p.canonicalize().unwrap())
        );
        assert_eq!(skipped, 0);
        search(fixture.root(), &AtomicBool::new(true), |_| {
            panic!("cancelled search")
        });
    }

    #[test]
    fn prunes_gitignored_directories_and_respects_nested_exceptions() {
        let fixture = GitFixture::new();
        fs::write(
            fixture.root().join(".gitignore"),
            "/hidden/\n!/hidden/child/\n",
        )
        .unwrap();
        fs::write(
            fixture.repo.join(".gitignore"),
            "/build/*\n!/build/kept/\ncache/\n/area/excluded/\n",
        )
        .unwrap();
        let area = fixture.repo.join("area");
        fs::create_dir(&area).unwrap();
        fs::write(area.join(".gitignore"), "!cache/\n/ignored/\n").unwrap();

        let kept = fixture.repo.join("build/kept");
        let restored = area.join("cache");
        for path in [&kept, &restored] {
            fs::create_dir_all(path).unwrap();
            fixture.git(path, ["init", "--template=", "-b", "main"]);
        }
        for path in [
            fixture.root().join("hidden/child"),
            fixture.repo.join("build/dropped"),
            fixture.repo.join("cache"),
            area.join("ignored"),
            area.join("excluded"),
        ] {
            fs::create_dir_all(&path).unwrap();
            // Visiting this directory would report an unreadable repository.
            fs::write(path.join(".git"), "invalid Git metadata").unwrap();
        }

        let mut paths = Vec::new();
        let skipped = search(fixture.root(), &AtomicBool::default(), |tree| {
            paths.push(tree.root_path);
        });
        assert_eq!(skipped, 0);
        assert_eq!(
            paths,
            [&fixture.repo, &restored, &kept].map(|path| path.canonicalize().unwrap())
        );

        paths.clear();
        let skipped = search(&area, &AtomicBool::default(), |tree| {
            paths.push(tree.root_path)
        });
        assert_eq!(skipped, 0);
        assert_eq!(paths, [restored.canonicalize().unwrap()]);
    }
}
