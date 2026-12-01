use super::*;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, TextEdit,
};
use std::{path::Component, time::Instant};

const MAX_SUGGESTIONS: usize = 24;
const DIRECTORY_CACHE_TIME: Duration = Duration::from_secs(2);

struct IgnoreCompletion {
    scope: FileScope,
    base: PathBuf,
    docker: bool,
    cache: Rc<RefCell<Option<CachedDirectory>>>,
}

struct CachedDirectory {
    path: PathBuf,
    loaded: Instant,
    entries: Arc<[DirectoryEntry]>,
}

struct PathQuery {
    directory: PathBuf,
    rule_start: String,
    prefix: String,
}

impl FilesPage {
    pub(super) fn sync_ignore_completion(&self, cx: &mut App) {
        let Some(fields) = &self.fields else { return };
        let provider = self
            .scope
            .as_ref()
            .zip(self.document.as_ref())
            .and_then(|(scope, doc)| {
                (doc.generation == self.generation
                    && doc.original().is_some()
                    && ignore::is_ignore_file(&doc.path))
                .then(|| {
                    Rc::new(IgnoreCompletion {
                        scope: scope.clone(),
                        base: doc.path.parent().unwrap_or(Path::new("")).to_owned(),
                        docker: doc
                            .path
                            .file_name()
                            .is_some_and(|name| name == ".dockerignore"),
                        cache: Rc::default(),
                    }) as Rc<dyn CompletionProvider>
                })
            });
        fields.editor.update(cx, |editor, cx| {
            editor.dismiss_lsp_overlays(cx);
            editor.lsp_mut().completion_provider = provider;
        });
    }
}

impl PathQuery {
    fn parse(rule: &str) -> Option<Self> {
        if rule.is_empty() || rule.starts_with('#') || rule.chars().any(char::is_control) {
            return None;
        }
        let path = rule.strip_prefix('!').unwrap_or(rule);
        let path = path.strip_prefix('/').unwrap_or(path);
        let (parent, prefix) = path.rsplit_once('/').unwrap_or(("", path));
        let mut directory = PathBuf::new();
        if path.contains('/') {
            for segment in parent.split('/') {
                let segment = literal_part(segment)?;
                let mut parts = Path::new(&segment).components();
                let Component::Normal(name) = parts.next()? else {
                    return None;
                };
                if parts.next().is_some() || name != segment.as_str() {
                    return None;
                }
                directory.push(name);
            }
        }
        Some(Self {
            directory,
            rule_start: rule[..rule.len() - prefix.len()].to_owned(),
            prefix: literal_part(prefix)?.to_lowercase(),
        })
    }

    fn items(
        &self,
        entries: &[DirectoryEntry],
        docker: bool,
        line: &str,
        range: lsp_types::Range,
    ) -> Vec<CompletionItem> {
        entries
            .iter()
            .filter_map(|entry| {
                if !matches!(
                    entry.kind,
                    EntryKind::File | EntryKind::Directory | EntryKind::Link
                ) {
                    return None;
                }
                let name = entry.path.file_name()?.to_str()?;
                if !name.to_lowercase().starts_with(&self.prefix) {
                    return None;
                }
                let folder = entry.kind == EntryKind::Directory;
                let suffix = if folder && !docker { "/" } else { "" };
                let literal = rule_name(name, docker)?;
                let rule = format!("{}{literal}{suffix}", self.rule_start);
                if rule == line {
                    return None;
                }
                Some(CompletionItem {
                    label: rule.clone(),
                    kind: Some(if folder {
                        CompletionItemKind::FOLDER
                    } else {
                        CompletionItemKind::FILE
                    }),
                    text_edit: Some(TextEdit::new(range, rule).into()),
                    ..CompletionItem::default()
                })
            })
            .take(MAX_SUGGESTIONS)
            .collect()
    }
}

fn literal_part(value: &str) -> Option<String> {
    let mut result = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => result.push(chars.next()?),
            '*' | '?' | '[' => return None,
            _ => result.push(ch),
        }
    }
    Some(result)
}

fn rule_name(name: &str, docker: bool) -> Option<String> {
    if name.chars().any(char::is_control) || (docker && name.trim() != name) {
        return None;
    }
    let trailing_spaces = name.trim_end_matches(' ').len();
    let mut rule = String::new();
    for (i, ch) in name.char_indices() {
        let escape = matches!(ch, '\\' | '*' | '?' | '[' | ']')
            || (i == 0 && matches!(ch, '#' | '!'))
            || (ch == ' ' && i >= trailing_spaces);
        if escape {
            // The Docker matcher treats separators and escapes differently across OSes.
            if docker {
                return None;
            }
            rule.push('\\');
        }
        rule.push(ch);
    }
    Some(rule)
}

impl CompletionProvider for IgnoreCompletion {
    fn is_completion_trigger(&self, _: usize, text: &str, _: &mut App) -> bool {
        !text.is_empty() && !text.chars().any(char::is_control)
    }

    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<gpui_kit::Result<CompletionResponse>> {
        let point = text.offset_to_point(offset);
        if offset != text.line_end_offset(point.row) || point.column > 2048 {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let start = text.line_start_offset(point.row);
        let line = text.slice(start..offset).to_string();
        let Some(query) = PathQuery::parse(&line) else {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        };
        let path = self.base.join(&query.directory);
        let range = lsp_types::Range::new(
            Position::new(point.row as u32, 0),
            text.offset_to_position(offset),
        );
        let cached = self
            .cache
            .borrow()
            .as_ref()
            .filter(|cache| cache.path == path && cache.loaded.elapsed() < DIRECTORY_CACHE_TIME)
            .map(|cache| cache.entries.clone());
        let cache = self.cache.clone();
        let executor = cx.background_executor().clone();
        let scope = self.scope.clone();
        let docker = self.docker;
        cx.spawn(async move |_| {
            let load = cached.is_none();
            if load {
                executor.timer(Duration::from_millis(65)).await;
            }
            let (items, entries) = executor
                .spawn(async move {
                    let entries = cached.or_else(|| scope.entries(&path, None).ok().map(Arc::from));
                    let items = entries.as_ref().map_or_else(Vec::new, |entries| {
                        query.items(entries, docker, &line, range)
                    });
                    let updated = if load {
                        entries.map(|entries| CachedDirectory {
                            path,
                            loaded: Instant::now(),
                            entries,
                        })
                    } else {
                        None
                    };
                    (items, updated)
                })
                .await;
            if let Some(entries) = entries {
                cache.replace(Some(entries));
            }
            Ok(CompletionResponse::Array(items))
        })
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn path_query_retains_markers_and_rejects_traversal_or_glob_patterns() {
    let query = PathQuery::parse("!/packages/文").unwrap();
    assert_eq!(query.directory, Path::new("packages"));
    assert_eq!(query.rule_start, "!/packages/");
    assert_eq!(query.prefix, "文");
    assert_eq!(
        PathQuery::parse(r"/dir\[1]/b").unwrap().directory,
        Path::new("dir[1]")
    );
    assert_eq!(rule_name("a[*] ", false).as_deref(), Some(r"a\[\*\]\ "));
    for rule in ["", "# comment", "../d", "//d", "/.//d", "**/d", "pkg/[ab"] {
        assert!(PathQuery::parse(rule).is_none(), "{rule}");
    }
}
