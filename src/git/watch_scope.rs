//! Linux workspace watches may omit directory trees explicitly excluded by Git.
use super::Worktree;
use crate::git::run;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct WatchScope {
    pruned: HashSet<PathBuf>,
    gitlinks: BTreeSet<(Worktree, Worktree)>,
}

impl WatchScope {
    pub(super) fn build(members: &[Worktree]) -> Self {
        Self::plan(members).unwrap_or_default()
    }

    pub(super) fn should_prune(&self, path: &Path) -> bool {
        excluded(&self.pruned, path)
    }

    pub(super) fn changes_under(&self, next: &Self, root: &Path) -> bool {
        self.pruned
            .symmetric_difference(&next.pruned)
            .any(|path| path.starts_with(root) || root.starts_with(path))
    }

    pub(super) fn gitlinks(&self) -> impl Iterator<Item = (&Worktree, &Worktree)> {
        self.gitlinks.iter().map(|(parent, child)| (parent, child))
    }

    fn plan(members: &[Worktree]) -> Option<Self> {
        if ["GIT_INDEX_FILE", "GIT_COMMON_DIR"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
        {
            return None;
        }
        let excluded_by_owner: Vec<_> = members
            .iter()
            .map(ignored_directories)
            .collect::<Option<_>>()?;
        let mut pruned: HashSet<_> = excluded_by_owner
            .iter()
            .flat_map(|roots| roots.iter())
            .filter(|candidate| {
                members.iter().all(|member| {
                    !member.root_path.starts_with(candidate)
                        && [&member.git_dir, &member.common_git_dir]
                            .iter()
                            .all(|admin| {
                                !admin.starts_with(candidate) && !candidate.starts_with(admin)
                            })
                })
            })
            .cloned()
            .collect();

        let mut gitlinks = BTreeSet::new();
        for (member, ignored) in members.iter().zip(&excluded_by_owner) {
            if pruned
                .iter()
                .any(|path| path.starts_with(&member.root_path))
                || members.iter().any(|child| {
                    child.root_path != member.root_path
                        && child.root_path.starts_with(&member.root_path)
                })
            {
                let delegated = filter_owner(member, ignored, members, &mut pruned)?;
                gitlinks.extend(
                    delegated
                        .into_iter()
                        .map(|child| (member.clone(), child.clone())),
                );
            }
        }
        Some(Self { pruned, gitlinks })
    }
}

fn excluded(roots: &HashSet<PathBuf>, path: &Path) -> bool {
    path.ancestors().any(|parent| roots.contains(parent))
}

fn ignored_directories(member: &Worktree) -> Option<HashSet<PathBuf>> {
    let info = member.common_git_dir.join("info");
    for path in [&info, &info.join("exclude")] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.file_type().is_symlink() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            // A symlink target can change outside the watched Git directories.
            _ => return None,
        }
    }
    // Global excludes can change outside the workspace. Repo rules take precedence over them.
    let read = |case| {
        let stdout = git(
            member,
            &[
                "-c",
                "core.excludesFile=/dev/null",
                "-c",
                "core.untrackedCache=false",
                "-c",
                case,
                "status",
                "--porcelain=v2",
                "--ignored=matching",
                "--untracked-files=normal",
                "--no-renames",
                "--ignore-submodules=all",
                "-z",
            ],
        )?;
        records(&stdout)?
            .filter_map(|entry| entry.strip_prefix(b"! ")?.strip_suffix(b"/"))
            .map(|entry| worktree_path(member, entry))
            .collect::<Option<HashSet<_>>>()
    };
    // Both settings must exclude a path so external config cannot invalidate the choice.
    let mut sensitive = read("core.ignoreCase=false")?;
    if !sensitive.is_empty() {
        let insensitive = read("core.ignoreCase=true")?;
        sensitive.retain(|path| excluded(&insensitive, path));
    }
    Some(sensitive)
}

fn filter_owner<'a>(
    member: &Worktree,
    ignored: &HashSet<PathBuf>,
    members: &'a [Worktree],
    pruned: &mut HashSet<PathBuf>,
) -> Option<Vec<&'a Worktree>> {
    let stdout = git(member, &["ls-files", "--stage", "-z"])?;
    let mut links = Vec::new();
    let mut conflicted = false;
    for entry in records(&stdout)? {
        let tab = entry.iter().position(|&byte| byte == b'\t')?;
        let mut fields = entry[..tab].split(|&byte| byte == b' ');
        let mode = fields.next()?;
        fields.next()?; // Object ID.
        let stage = fields.next()?;
        if fields.next().is_some() || !matches!(stage, b"0" | b"1" | b"2" | b"3") {
            return None;
        }
        conflicted |= stage != b"0";
        let tracked = worktree_path(member, &entry[tab + 1..])?;
        for parent in tracked.ancestors() {
            pruned.remove(parent);
        }
        match mode {
            b"160000" => links.push(tracked),
            b"100644" | b"100755" | b"120000" => {}
            _ => return None,
        }
    }

    let mut delegated = Vec::new();
    let mut opaque = HashSet::new();
    for path in links {
        let child = members.iter().find(|child| child.root_path == path);
        if !conflicted && let Some(child) = child.filter(|child| verified_gitlink(child)) {
            delegated.push(child);
        } else {
            opaque.insert(path);
        }
    }
    // Git evaluates worktree dirt inside a gitlink using that checkout's own rules.
    pruned.retain(|candidate| {
        !candidate.starts_with(&member.root_path)
            || (!excluded(&opaque, candidate)
                && (excluded(ignored, candidate)
                    || delegated
                        .iter()
                        .any(|child| candidate.starts_with(&child.root_path))))
    });
    Some(delegated)
}

fn verified_gitlink(child: &Worktree) -> bool {
    fs::symlink_metadata(&child.root_path).is_ok_and(|root| root.is_dir())
        && fs::symlink_metadata(child.root_path.join(".git"))
            .is_ok_and(|marker| marker.is_file() || marker.is_dir())
        && Worktree::discover(&child.root_path).is_ok_and(|current| current == *child)
}

fn git(member: &Worktree, command: &[&str]) -> Option<Vec<u8>> {
    let mut args = vec![
        OsStr::new("-c"),
        OsStr::new("core.fsmonitor=false"),
        OsStr::new("--git-dir"),
        member.git_dir.as_os_str(),
        OsStr::new("--work-tree"),
        member.root_path.as_os_str(),
    ];
    args.extend(command.iter().map(OsStr::new));
    run(&member.root_path, &args).ok()
}

fn records(stdout: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let body = if stdout.is_empty() {
        stdout
    } else {
        stdout.strip_suffix(b"\0")?
    };
    Some(
        body.split(|&byte| byte == 0)
            .filter(|entry| !entry.is_empty()),
    )
}

fn worktree_path(member: &Worktree, path: &[u8]) -> Option<PathBuf> {
    if path
        .split(|&byte| byte == b'/')
        .any(|part| matches!(part, b"" | b"." | b".."))
    {
        return None;
    }
    Some(member.root_path.join(OsStr::from_bytes(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::support::GitFixture;
    use std::fs;

    fn write(root: &Path, path: impl AsRef<Path>, contents: &[u8]) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn prunes_explicit_ignored_directories_and_preserves_paths_git_needs() {
        let f = GitFixture::new();
        write(
            &f.repo,
            ".gitignore",
            b"generated/\n*.log\nforced/\nmodules/\nraw-\xff/\nCaseSpecific/\n!casespecific/\n",
        );
        for path in [
            "generated/deep/cache",
            "visible/deep/a.log",
            "forced/deep/tracked",
            "modules/plugin/content",
            "outside-ignore/content",
            "CaseSpecific/file",
            "local-ignore/file",
        ] {
            write(&f.repo, path, b"sample");
        }
        let raw = Path::new(OsStr::from_bytes(b"raw-\xff/build"));
        write(&f.repo, raw, b"sample");
        f.git(&f.repo, ["add", "-f", "--", "forced/deep/tracked"]);
        let head = f.git(&f.repo, ["rev-parse", "HEAD"]);
        let head = std::str::from_utf8(&head).unwrap().trim();
        f.git(
            &f.repo,
            [
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},modules/plugin"),
            ],
        );
        let external = f.root().join("outside-rules");
        fs::write(&external, "outside-ignore/\n").unwrap();
        f.git(
            &f.repo,
            [
                "config".as_ref(),
                "core.excludesFile".as_ref(),
                external.as_os_str(),
            ],
        );

        let member = Worktree::discover(&f.repo).unwrap();
        write(&member.common_git_dir, "info/exclude", b"local-ignore/\n");
        let plan = WatchScope::build(std::slice::from_ref(&member));
        assert!(plan.should_prune(&f.repo.join("generated/deep")));
        assert!(plan.should_prune(&f.repo.join(raw)));
        assert!(plan.should_prune(&f.repo.join("local-ignore")));
        for path in [
            "visible/deep",
            "forced/deep",
            "modules/plugin",
            "outside-ignore",
            "CaseSpecific",
            ".git",
        ] {
            assert!(!plan.should_prune(&f.repo.join(path)), "{path}");
        }
        let exclude = member.common_git_dir.join("info/exclude");
        fs::remove_file(&exclude).unwrap();
        std::os::unix::fs::symlink(external, exclude).unwrap();
        assert!(!WatchScope::build(&[member]).should_prune(&f.repo.join("generated")));
    }

    #[test]
    fn overlapping_worktrees_must_agree_and_missing_roots_fall_back_to_full_coverage() {
        let f = GitFixture::new();
        let inner_root = f.repo.join("nested");
        fs::create_dir(&inner_root).unwrap();
        f.git(&inner_root, ["init", "--template=", "-b", "main"]);
        write(&inner_root, ".gitignore", b"generated/\n");
        write(&inner_root, "generated/cache", b"sample");
        let outer = Worktree::discover(&f.repo).unwrap();
        let inner = Worktree::discover(&inner_root).unwrap();
        let path = inner_root.join("generated");
        let initial = WatchScope::build(&[outer.clone(), inner.clone()]);
        assert!(!initial.should_prune(&path));
        write(&f.repo, ".gitignore", b"nested/\n");
        let plan = WatchScope::build(&[outer.clone(), inner.clone()]);
        assert!(plan.should_prune(&path));
        assert!(!plan.should_prune(&inner_root));
        assert!(initial.changes_under(&plan, &f.repo));
        assert!(initial.changes_under(&plan, &path));
        assert!(!initial.changes_under(&plan, &f.root().join("sibling")));
        let missing = Worktree {
            git_dir: f.repo.join("missing-git-dir"),
            ..outer
        };
        assert!(!WatchScope::build(&[missing, inner]).should_prune(&path));
    }

    #[test]
    fn only_live_stage_zero_gitlinks_can_delegate_their_ignore_rules() {
        let f = GitFixture::new();
        let source = GitFixture::new();
        write(&source.repo, ".gitignore", b"generated/\nforced/\n");
        source.git(&source.repo, ["add", ".gitignore"]);
        source.git(&source.repo, ["commit", "-m", "Ignore generated files"]);
        f.git(
            &f.repo,
            [
                "-c".as_ref(),
                "protocol.file.allow=always".as_ref(),
                "submodule".as_ref(),
                "add".as_ref(),
                source.repo.as_os_str(),
                "plugin".as_ref(),
            ],
        );
        f.git(&f.repo, ["commit", "-m", "Add plugin"]);
        let child_root = f.repo.join("plugin");
        let parent = Worktree::discover(&f.repo).unwrap();
        let child = Worktree::discover(&child_root).unwrap();
        let members = [parent.clone(), child.clone()];
        let generated = child_root.join("generated");
        write(&child_root, "generated/deep/cache", b"generated");
        let status = ["status", "--porcelain=v2", "--ignore-submodules=none"];
        assert!(f.git(&f.repo, status).is_empty());
        let plan = WatchScope::build(&members);
        assert_eq!(plan.gitlinks().collect::<Vec<_>>(), [(&parent, &child)]);
        assert!(plan.should_prune(&generated));
        assert!(!plan.should_prune(&child_root));
        assert!(!plan.should_prune(&child.git_dir));

        write(&child_root, "forced/deep/tracked", b"tracked");
        f.git(&child_root, ["add", "-f", "forced/deep/tracked"]);
        assert!(!f.git(&f.repo, status).is_empty());
        assert!(!WatchScope::build(&members).should_prune(&child_root.join("forced")));

        let link = f.git(&child_root, ["rev-parse", "HEAD"]);
        let link = std::str::from_utf8(&link).unwrap().trim();
        let conflict = f.root().join("index-conflict");
        fs::write(
            &conflict,
            format!(
                "0 {}\tplugin\n160000 {link} 2\tplugin\n",
                "0".repeat(link.len())
            ),
        )
        .unwrap();
        assert!(
            f.command(&f.repo)
                .args(["update-index", "--index-info"])
                .stdin(fs::File::open(conflict).unwrap())
                .status()
                .unwrap()
                .success()
        );
        let conflicted = WatchScope::build(&members);
        assert!(!conflicted.should_prune(&generated));
        assert_eq!(conflicted.gitlinks().count(), 0);
        f.git(&f.repo, ["reset", "--mixed", "HEAD"]);
        assert!(WatchScope::build(&members).should_prune(&generated));

        let marker = child_root.join(".git");
        let original = fs::read(&marker).unwrap();
        fs::write(&marker, format!("gitdir: {}/.git\n", source.repo.display())).unwrap();
        let replaced = WatchScope::build(&members);
        assert!(!replaced.should_prune(&generated));
        assert_eq!(replaced.gitlinks().count(), 0);
        fs::write(&marker, original).unwrap();
        f.git(&f.repo, ["update-index", "--force-remove", "plugin"]);
        let unlinked = WatchScope::build(&members);
        assert!(!unlinked.should_prune(&generated));
        assert_eq!(unlinked.gitlinks().count(), 0);
    }
}
