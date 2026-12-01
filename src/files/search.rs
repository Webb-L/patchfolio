use cap_std::fs::{File, Metadata};
use cap_std::time::SystemTime;
use similar::TextDiff;
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::ignore::FolderRules;
use super::path::{DirectoryEntry, EntryKind, FileIdentity, FileScope, open_file, stale};
use super::text::{FilePreview, Snapshot, TextDocument, read_text};

const SEARCH_CHUNK: usize = 64 * 1024;
const SEARCH_CONTEXT: usize = 240 * 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SearchMode {
    Names,
    Content,
}

#[derive(Clone, Debug)]
pub(crate) struct SearchHit {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub snippet: String,
    scope: FileIdentity,
    identity: FileIdentity,
    source: HitSource,
}

#[derive(Clone, Debug)]
enum HitSource {
    Name,
    Editable(Snapshot),
    ReadOnly {
        revision: FileRevision,
        offset: u64,
        witness: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileRevision {
    len: u64,
    modified: Option<SystemTime>,
}

impl From<&Metadata> for FileRevision {
    fn from(metadata: &Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

impl SearchHit {
    pub(crate) fn is_read_only(&self) -> bool {
        matches!(self.source, HitSource::ReadOnly { .. })
    }

    pub(crate) fn is_current(&self, scope: &FileScope) -> io::Result<bool> {
        if self.scope != scope.root_identity() {
            return Ok(false);
        }
        match &self.source {
            HitSource::Name => Ok(scope.entry(&self.path)?.identity() == self.identity),
            HitSource::Editable(snapshot) => Ok(scope
                .text(&self.path)?
                .is_some_and(|document| document.snapshot == *snapshot)),
            HitSource::ReadOnly {
                revision,
                offset,
                witness,
            } => {
                scope.check_root()?;
                let mut file = scope.open_file_unchecked_root(&self.path)?;
                let metadata = file.metadata()?;
                if FileIdentity::from(&metadata) != self.identity
                    || FileRevision::from(&metadata) != *revision
                {
                    return Ok(false);
                }
                file.seek(SeekFrom::Start(*offset))?;
                let mut bytes = vec![0; witness.len()];
                match file.read_exact(&mut bytes) {
                    Ok(()) => {
                        Ok(bytes == *witness && FileRevision::from(&file.metadata()?) == *revision)
                    }
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
                    Err(error) => Err(error),
                }
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct ReplacePreview {
    pub path: PathBuf,
    pub diff: Vec<String>,
    scope: FileIdentity,
    before: TextDocument,
    after: String,
}

impl FileScope {
    pub(crate) fn search(
        &self,
        query: &str,
        mode: SearchMode,
        include_ignored: bool,
        cancel: &AtomicBool,
        mut on_hit: impl FnMut(SearchHit) -> bool,
    ) -> io::Result<()> {
        if query.is_empty() || cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        self.check_root()?;
        let name_query = (mode == SearchMode::Names).then(|| query.to_lowercase());
        let mut stack: Vec<(PathBuf, Option<Arc<FolderRules>>)> = vec![(PathBuf::new(), None)];
        let mut unreadable = None;
        while let Some((relative, parent_rules)) = stack.pop() {
            if cancel.load(Ordering::Acquire) {
                return Ok(());
            }
            let directory = match self.directory_unchecked_root(&relative) {
                Ok(value) => value,
                Err(error) if !relative.as_os_str().is_empty() => {
                    unreadable.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let rules = if include_ignored {
                None
            } else {
                Some(FolderRules::load(
                    self,
                    &relative,
                    Some(&directory),
                    parent_rules,
                    None,
                )?)
            };
            let entries = match self.entries_in(&directory, &relative, Some(cancel)) {
                Ok(entries) => entries,
                Err(error) if !relative.as_os_str().is_empty() => {
                    unreadable.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut directories = Vec::new();
            for entry in entries {
                if cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                if !matches!(entry.kind, EntryKind::Directory | EntryKind::File)
                    || rules.as_ref().is_some_and(|rules| {
                        rules.ignored(
                            &self.root().join(&entry.path),
                            entry.kind == EntryKind::Directory,
                        )
                    })
                {
                    continue;
                }
                if entry.kind == EntryKind::Directory {
                    directories.push(entry.path);
                    continue;
                }
                if let Some(name_query) = &name_query {
                    let label = entry.path.to_string_lossy();
                    if label.to_lowercase().contains(name_query) {
                        let hit = SearchHit {
                            path: entry.path.clone(),
                            line: None,
                            column: None,
                            snippet: label.into_owned(),
                            scope: self.root_identity(),
                            identity: entry.identity(),
                            source: HitSource::Name,
                        };
                        if !on_hit(hit) {
                            return Ok(());
                        }
                    }
                    continue;
                }
                let Some(name) = entry.path.file_name() else {
                    continue;
                };
                let result = open_file(&directory, name).and_then(|file| {
                    search_file(
                        file,
                        &entry,
                        self.root_identity(),
                        query,
                        cancel,
                        &mut on_hit,
                    )
                });
                match result {
                    Ok(true) => (),
                    Ok(false) => return Ok(()),
                    Err(error) => {
                        unreadable.get_or_insert(error);
                    }
                }
            }
            stack.extend(
                directories
                    .into_iter()
                    .rev()
                    .map(|directory| (directory, rules.clone())),
            );
        }
        if let Some(error) = unreadable {
            Err(error)
        } else {
            Ok(())
        }
    }

    pub(crate) fn preview_replace(
        &self,
        hit: &SearchHit,
        query: &str,
        replacement: &str,
    ) -> io::Result<ReplacePreview> {
        if query.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "search text is empty",
            ));
        }
        let stale_hit = || io::Error::other("stale search result");
        let HitSource::Editable(snapshot) = hit.source else {
            return Err(stale_hit());
        };
        if hit.scope != self.root_identity() {
            return Err(stale_hit());
        }
        let path = &hit.path;
        let before = self
            .text(path)?
            .filter(|document| document.snapshot == snapshot)
            .ok_or_else(stale_hit)?;
        if !before.text.contains(query) {
            return Err(stale());
        }
        let after = before.text.replace(query, replacement);
        let name = path.to_string_lossy();
        let diff = TextDiff::from_lines(&before.text, &after)
            .unified_diff()
            .header(&name, &name)
            .to_string()
            .lines()
            .map(str::to_owned)
            .collect();
        Ok(ReplacePreview {
            path: path.to_owned(),
            diff,
            scope: self.root_identity(),
            before,
            after,
        })
    }

    pub(crate) fn apply_replacement(&self, preview: &ReplacePreview) -> io::Result<TextDocument> {
        if self.root_identity() != preview.scope {
            return Err(stale());
        }
        self.save(&preview.path, &preview.before, &preview.after)
    }
}

fn search_file(
    mut file: File,
    entry: &DirectoryEntry,
    scope: FileIdentity,
    query: &str,
    cancel: &AtomicBool,
    on_hit: &mut impl FnMut(SearchHit) -> bool,
) -> io::Result<bool> {
    let metadata = file.metadata()?;
    if FileIdentity::from(&metadata) != entry.identity() {
        return Ok(true);
    }
    let hit = |(line, column), snippet, source| SearchHit {
        path: entry.path.clone(),
        line: Some(line),
        column: Some(column),
        snippet,
        scope,
        identity: entry.identity(),
        source,
    };
    let document = match read_text(&file, false)? {
        FilePreview::Text(document) => document,
        FilePreview::Large(_) => {
            file.rewind()?;
            let revision = FileRevision::from(&metadata);
            return search_read_only(file, query, cancel, |position, snippet, offset, witness| {
                on_hit(hit(
                    position,
                    snippet,
                    HitSource::ReadOnly {
                        revision,
                        offset,
                        witness,
                    },
                ))
            });
        }
        _ => return Ok(true),
    };
    let mut position = (1, 1);
    let mut previous = 0;
    let mut line_start = 0;
    let mut line_end = document.text.find('\n').unwrap_or(document.text.len());
    for (offset, _) in document.text.match_indices(query) {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        advance(&mut position, &document.text[previous..offset]);
        previous = offset;
        while line_end < offset {
            line_start = line_end + 1;
            line_end = document.text[line_start..]
                .find('\n')
                .map_or(document.text.len(), |end| line_start + end);
        }
        let snippet = document.text[line_start..line_end]
            .chars()
            .take(240)
            .collect();
        if !on_hit(hit(
            position,
            snippet,
            HitSource::Editable(document.snapshot),
        )) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn search_read_only(
    mut file: impl Read,
    query: &str,
    cancel: &AtomicBool,
    mut on_hit: impl FnMut((usize, usize), String, u64, Vec<u8>) -> bool,
) -> io::Result<bool> {
    let mut chunk = vec![0; SEARCH_CHUNK];
    let mut bytes = Vec::with_capacity(SEARCH_CHUNK + 2 * SEARCH_CONTEXT);
    let mut base = 0;
    let mut cursor = 0;
    let mut position = (1, 1);
    let mut at_start = true;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let count = match file.read(&mut chunk) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        bytes.extend_from_slice(&chunk[..count]);
        let eof = count == 0;
        if at_start {
            if bytes.len() < 3 && !eof {
                continue;
            }
            at_start = false;
            if bytes.starts_with(b"\xef\xbb\xbf") {
                bytes.drain(..3);
                base = 3;
            }
        }
        if bytes.contains(&0) {
            return Ok(true);
        }
        let raw = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) if !eof && error.error_len().is_none() => {
                std::str::from_utf8(&bytes[..error.valid_up_to()]).expect("valid UTF-8 prefix")
            }
            Err(_) => return Ok(true),
        };
        // Hold a trailing CR until the next read determines whether it belongs to a CRLF.
        let raw = if eof {
            raw
        } else {
            raw.strip_suffix('\r').unwrap_or(raw)
        };
        let crlf: Vec<_> = raw
            .match_indices("\r\n")
            .enumerate()
            .map(|(index, (offset, _))| offset - index)
            .collect();
        let text = if crlf.is_empty() {
            Cow::Borrowed(raw)
        } else {
            Cow::Owned(raw.replace("\r\n", "\n"))
        };
        let raw_offset = |offset| offset + crlf.partition_point(|&cr| cr < offset);
        // Preserve all possible matching prefixes and their right-hand preview context.
        let search_end = if eof {
            text.len()
        } else {
            text.floor_char_boundary(
                text.len()
                    .saturating_sub(query.len().saturating_add(SEARCH_CONTEXT)),
            )
        };
        while cursor < search_end {
            if cancel.load(Ordering::Acquire) {
                return Ok(false);
            }
            let Some(offset) = text[cursor..]
                .find(query)
                .map(|offset| cursor + offset)
                .filter(|&offset| offset < search_end)
            else {
                advance(&mut position, &text[cursor..search_end]);
                cursor = search_end;
                break;
            };
            advance(&mut position, &text[cursor..offset]);
            let witness_start = raw_offset(offset);
            let witness_end = (witness_start + 96).min(raw.len());
            if !on_hit(
                position,
                nearby_excerpt(&text, offset),
                base + witness_start as u64,
                bytes[witness_start..witness_end].to_vec(),
            ) {
                return Ok(false);
            }
            cursor = offset + query.len();
            advance(&mut position, &text[offset..cursor]);
        }
        if eof {
            return Ok(true);
        }
        let retain = text.floor_char_boundary(cursor.saturating_sub(SEARCH_CONTEXT));
        let discard = raw_offset(retain);
        bytes.drain(..discard);
        cursor -= retain;
        base += discard as u64;
    }
}

fn advance((line, column): &mut (usize, usize), text: &str) {
    if let Some(end) = text.rfind('\n') {
        *line += text[..=end].bytes().filter(|&byte| byte == b'\n').count();
        *column = text[end + 1..].chars().count() + 1;
    } else {
        *column += text.chars().count();
    }
}

fn nearby_excerpt(text: &str, offset: usize) -> String {
    let start = text[..offset]
        .char_indices()
        .rev()
        .take(80)
        .take_while(|&(_, ch)| ch != '\n')
        .last()
        .map_or(offset, |(start, _)| start);
    let mut excerpt = text[start..offset].to_owned();
    excerpt.extend(
        text[offset..]
            .chars()
            .take_while(|&ch| ch != '\n')
            .take(240 - excerpt.chars().count()),
    );
    excerpt
}
