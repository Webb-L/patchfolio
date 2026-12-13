use ::ignore::gitignore::{Gitignore, GitignoreBuilder, Glob};
use cap_fs_ext::DirExt;
use cap_std::ambient_authority;
use cap_std::fs::Dir;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::path::{FileScope, open_file, unsafe_path};
use crate::git::repository::{Worktree, git_config_path};
use crate::git::{Mode, execute};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IgnoreMatch {
    pub source: PathBuf,
    pub line: usize,
    pub pattern: String,
    pub ignored: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IgnoreDiagnostic {
    pub source: PathBuf,
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IgnoreCheck {
    pub context: PathBuf,
    pub matched: Option<IgnoreMatch>,
    pub diagnostics: Vec<IgnoreDiagnostic>,
    pub tracked: Option<bool>,
}

type Draft<'a> = (&'a Path, &'a str);

struct RuleFile {
    source: PathBuf,
    patterns: Vec<String>,
    matcher: Gitignore,
}

struct MatchedRule<'a> {
    file: &'a RuleFile,
    glob: &'a Glob,
}

impl MatchedRule<'_> {
    fn ignored(&self) -> bool {
        !self.glob.is_whitelist()
    }

    fn detail(self) -> Option<IgnoreMatch> {
        let line: usize = self.glob.from()?.to_str()?.parse().ok()?;
        Some(IgnoreMatch {
            source: self.file.source.clone(),
            line,
            pattern: self.file.patterns.get(line - 1)?.clone(),
            ignored: self.ignored(),
        })
    }
}

impl RuleFile {
    fn compile(
        source: PathBuf,
        base: &Path,
        text: &str,
        case_insensitive: bool,
        diagnostics: &mut Vec<IgnoreDiagnostic>,
    ) -> io::Result<Self> {
        let mut builder = GitignoreBuilder::new(base);
        builder
            .case_insensitive(case_insensitive)
            .map_err(io::Error::other)?;
        let mut patterns = Vec::new();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for (index, pattern) in text.lines().enumerate() {
            patterns.push(pattern.to_owned());
            let line = index + 1;
            if pattern.trim() == "!" {
                diagnostics.push(IgnoreDiagnostic {
                    source: source.clone(),
                    line,
                    message: "missing negated pattern".into(),
                });
                continue;
            }
            // Glob::from is diagnostic metadata and need not name an actual file.
            if let Err(error) = builder.add_line(Some(line.to_string().into()), pattern) {
                diagnostics.push(IgnoreDiagnostic {
                    source: source.clone(),
                    line,
                    message: error.to_string(),
                });
            }
        }
        Ok(Self {
            source,
            patterns,
            matcher: builder.build().map_err(io::Error::other)?,
        })
    }

    fn matching(&self, path: &Path, directory: bool) -> Option<MatchedRule<'_>> {
        let result = self.matcher.matched(path, directory);
        Some(MatchedRule {
            file: self,
            glob: result.inner()?,
        })
    }
}

struct GitRules {
    case_insensitive: bool,
    excludes: Vec<RuleFile>,
}

impl GitRules {
    fn new(scope: &FileScope, worktree: Worktree, relative: &Path) -> io::Result<Self> {
        let root = &worktree.root_path;
        let case = execute(
            root,
            &["config", "--bool", "--get", "core.ignoreCase"].map(OsStr::new),
            Mode::Read,
            |_| {},
        );
        let case_insensitive =
            case.is_ok_and(|value| value.status.success() && value.stdout == b"true\n");
        let mut excludes = Vec::new();
        let effective = git_config_path(root, "core.excludesFile", false)?;
        let global = git_config_path(root, "core.excludesFile", true)?
            .or_else(::ignore::gitignore::gitconfig_excludes_path);
        if let Some(path) = effective.as_ref().or(global.as_ref()) {
            let path = root.join(path);
            let text = if let Ok(relative) = path.strip_prefix(scope.root()) {
                scope
                    .open_file_unchecked_root(relative)
                    .ok()
                    .and_then(read_rule_contents)
            } else if global
                .as_ref()
                .is_some_and(|global| root.join(global) == path)
            {
                read_external_rule(&path)
            } else {
                None
            };
            if let Some(text) = text {
                excludes.push(RuleFile::compile(
                    path,
                    relative,
                    &text,
                    case_insensitive,
                    &mut Vec::new(),
                )?);
            }
        }
        let path = worktree.common_git_dir.join("info").join("exclude");
        let info_rule = (|| {
            let dir = Dir::open_ambient_dir(&worktree.common_git_dir, ambient_authority()).ok()?;
            super::platform::require_plain_dir(&dir).ok()?;
            let info = dir.open_dir_nofollow("info").ok()?;
            super::platform::require_plain_dir(&info).ok()?;
            read_rule(&info, OsStr::new("exclude")).ok().flatten()
        })();
        if let Some(text) = info_rule {
            excludes.push(RuleFile::compile(
                path,
                relative,
                &text,
                case_insensitive,
                &mut Vec::new(),
            )?);
        }
        Ok(Self {
            case_insensitive,
            excludes,
        })
    }
}

fn read_rule_contents(mut file: cap_std::fs::File) -> Option<String> {
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    Some(text)
}

fn read_external_rule(path: &Path) -> Option<String> {
    let dir = Dir::open_ambient_dir(path.parent()?, ambient_authority()).ok()?;
    super::platform::require_plain_dir(&dir).ok()?;
    read_rule(&dir, path.file_name()?).ok().flatten()
}

fn read_rule(dir: &Dir, name: &OsStr) -> io::Result<Option<String>> {
    let meta = match dir.symlink_metadata(name) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_file() || meta.is_symlink() {
        return Ok(None);
    }
    let mut file = open_file(dir, name)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some(text))
}

pub(super) struct FolderRules {
    parent: Option<Arc<Self>>,
    git: Option<Arc<GitRules>>,
    git_boundary: bool,
    git_file: Option<RuleFile>,
    ignore_file: Option<RuleFile>,
}

#[derive(Clone, Default)]
pub(super) struct ListingRules {
    folder: Option<Arc<FolderRules>>,
    ignored_by_git: bool,
    ignored_by_ignore: bool,
}

impl ListingRules {
    pub(super) fn for_listing(
        scope: &FileScope,
        path: &Path,
        directory: &Dir,
        cancel: Option<&AtomicBool>,
    ) -> Option<Self> {
        let ancestors: Vec<_> = path.ancestors().collect();
        let mut rules = Self::default();
        for relative in ancestors.into_iter().rev() {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
                return None;
            }
            let ancestor;
            let dir = if relative == path {
                directory
            } else {
                ancestor = scope.directory_unchecked_root(relative).ok()?;
                &ancestor
            };
            rules = rules.descend(scope, relative, dir)?;
        }
        Some(rules)
    }

    pub(super) fn descend(&self, scope: &FileScope, path: &Path, dir: &Dir) -> Option<Self> {
        let mut child = self.clone();
        if let Some(parent) = &self.folder {
            if let Some(matched) = parent.matching_ignore(path, true) {
                child.ignored_by_ignore |= matched.ignored();
            } else {
                child.ignored_by_git |= parent
                    .matching_git(path, true)
                    .is_some_and(|matched| matched.ignored());
            }
        }
        let folder = FolderRules::load(scope, path, Some(dir), self.folder.clone(), None).ok()?;
        // Once inside a nested worktree, the outer Git rules no longer apply.
        child.ignored_by_git &= !folder.git_boundary;
        child.folder = Some(folder);
        Some(child)
    }

    pub(super) fn ignored(&self, path: &Path, directory: bool) -> bool {
        self.ignored_by_ignore
            || self.ignored_by_git
            || self
                .folder
                .as_ref()
                .is_some_and(|folder| folder.ignored(path, directory))
    }
}

impl FolderRules {
    pub(super) fn load(
        scope: &FileScope,
        relative: &Path,
        dir: Option<&Dir>,
        parent: Option<Arc<Self>>,
        draft: Option<Draft<'_>>,
    ) -> io::Result<Arc<Self>> {
        let base = scope.root().join(relative);
        let worktree = scope
            .worktrees()
            .iter()
            .find(|tree| tree.root_path == base)
            .cloned()
            .or_else(|| {
                if parent.is_none() || dir.is_some_and(|dir| dir.symlink_metadata(".git").is_ok()) {
                    Worktree::discover(&base)
                        .ok()
                        .filter(|tree| tree.root_path == base)
                } else {
                    None
                }
            });
        let git_boundary = worktree.is_some();
        let git = match worktree {
            Some(worktree) => Some(Arc::new(GitRules::new(scope, worktree, relative)?)),
            None => parent.as_ref().and_then(|parent| parent.git.clone()),
        };
        let load = |name: &str, case_insensitive| -> io::Result<Option<RuleFile>> {
            let source = relative.join(name);
            let content = if let Some((path, draft)) = draft
                && path == source
            {
                Some(draft.to_owned())
            } else if let Some(dir) = dir {
                match read_rule(dir, OsStr::new(name)) {
                    Ok(value) => value,
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
                    Err(error) => return Err(error),
                }
            } else {
                None
            };
            content
                .map(|text| {
                    RuleFile::compile(source, relative, &text, case_insensitive, &mut Vec::new())
                })
                .transpose()
        };
        let git_file = load(
            ".gitignore",
            git.as_ref().is_some_and(|git| git.case_insensitive),
        )?;
        let ignore_file = load(".ignore", false)?;
        Ok(Arc::new(Self {
            parent,
            git,
            git_boundary,
            git_file,
            ignore_file,
        }))
    }

    pub(super) fn ignored(&self, path: &Path, is_directory: bool) -> bool {
        self.matching(path, is_directory, true)
            .is_some_and(|rule| rule.ignored())
    }

    fn ancestors(&self) -> impl Iterator<Item = (&Self, bool)> {
        std::iter::successors(Some((self, true)), |(rule, in_git)| {
            rule.parent
                .as_deref()
                .map(|parent| (parent, *in_git && !rule.git_boundary))
        })
    }

    fn matching(
        &self,
        path: &Path,
        is_directory: bool,
        with_ignore: bool,
    ) -> Option<MatchedRule<'_>> {
        with_ignore
            .then(|| self.matching_ignore(path, is_directory))
            .flatten()
            .or_else(|| self.matching_git(path, is_directory))
    }

    fn matching_ignore(&self, path: &Path, is_directory: bool) -> Option<MatchedRule<'_>> {
        self.ancestors()
            .find_map(|(level, _)| level.ignore_file.as_ref()?.matching(path, is_directory))
    }

    fn matching_git(&self, path: &Path, is_directory: bool) -> Option<MatchedRule<'_>> {
        for (level, _) in self.ancestors().take_while(|(_, in_git)| *in_git) {
            if let Some(matched) = level
                .git_file
                .as_ref()
                .and_then(|file| file.matching(path, is_directory))
            {
                return Some(matched);
            }
        }
        self.git
            .as_ref()?
            .excludes
            .iter()
            .rev()
            .find_map(|rules| rules.matching(path, is_directory))
    }
}

impl FileScope {
    pub(crate) fn test_ignore(
        &self,
        rule_file: &Path,
        draft: &str,
        relative_target: &Path,
        is_directory: bool,
    ) -> io::Result<IgnoreCheck> {
        self.check_path(rule_file)?;
        self.check_path(relative_target)?;
        self.check_root()?;
        let rule_name = rule_file
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(unsafe_path)?;
        let base = rule_file.parent().ok_or_else(unsafe_path)?;
        let context = self.resolve(base)?;
        if relative_target.as_os_str().is_empty() {
            return Err(unsafe_path());
        }
        if rule_name == ".dockerignore" {
            return Ok(super::dockerignore::check(
                rule_file,
                context,
                draft,
                relative_target,
            ));
        }
        if !matches!(rule_name, ".gitignore" | ".ignore") {
            return Err(unsafe_path());
        }
        let mut diagnostics = Vec::new();
        RuleFile::compile(rule_file.to_owned(), base, draft, false, &mut diagnostics)?;
        let target = base.join(relative_target);
        let tracked = if rule_name == ".gitignore" {
            self.worktrees()
                .iter()
                .filter(|tree| context.starts_with(&tree.root_path))
                .max_by_key(|tree| tree.root_path.components().count())
                .cloned()
                .or_else(|| Worktree::discover(&context).ok())
                .and_then(|tree| {
                    let absolute = self.root().join(&target);
                    let path = absolute.strip_prefix(&tree.root_path).ok()?;
                    let output = execute(
                        &tree.root_path,
                        &[
                            OsStr::new("--literal-pathspecs"),
                            OsStr::new("ls-files"),
                            OsStr::new("--cached"),
                            OsStr::new("-z"),
                            OsStr::new("--"),
                            path.as_os_str(),
                        ],
                        Mode::Read,
                        |_| {},
                    )
                    .ok()?;
                    output.status.success().then_some(!output.stdout.is_empty())
                })
        } else {
            None
        };
        let mut current = PathBuf::new();
        let dir = self.directory_unchecked_root(&current)?;
        let mut rules =
            FolderRules::load(self, &current, Some(&dir), None, Some((rule_file, draft)))?;
        let mut components = target.components().peekable();
        let mut matched = None;
        while let Some(component) = components.next() {
            current.push(component.as_os_str());
            let last = components.peek().is_none();
            let result = rules.matching(&current, !last || is_directory, rule_name == ".ignore");
            if last || result.as_ref().is_some_and(MatchedRule::ignored) {
                matched = result.and_then(MatchedRule::detail);
                break;
            }
            let dir = match self.directory_unchecked_root(&current) {
                Ok(dir) => Some(dir),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            rules = FolderRules::load(
                self,
                &current,
                dir.as_ref(),
                Some(rules),
                Some((rule_file, draft)),
            )?;
        }
        Ok(IgnoreCheck {
            context,
            matched,
            diagnostics,
            tracked,
        })
    }
}
