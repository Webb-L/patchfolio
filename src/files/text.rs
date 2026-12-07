use cap_std::fs::{Dir, File};
use sha2::{Digest, Sha256};
use similar::{DiffOp, TextDiff};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::path::Path;

use super::image::{decode_image, probe_image};
use super::path::{FileIdentity, FileScope, open_file, open_regular_file, stale};
use super::platform::{Stage, create_file, rename};

pub(crate) const MAX_EDITOR_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_EDITOR_LINES: usize = 8_000;
const MAX_EDITOR_LINE_BYTES: usize = 16 * 1024;
const EXCERPT_BYTES: usize = 8 * 1024;

pub(crate) enum FilePreview {
    Text(TextDocument),
    Image(::image::RgbaImage),
    Large(Option<String>),
    External,
    ImageTooLarge,
    InvalidImage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Snapshot {
    pub identity: FileIdentity,
    digest: [u8; 32],
}

#[derive(Clone, Debug)]
pub(crate) struct TextDocument {
    pub text: String,
    pub(super) snapshot: Snapshot,
    bom: bool,
    endings: Vec<LineEnding>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineEnding {
    Lf,
    CrLf,
}

impl FileScope {
    pub(crate) fn preview(&self, path: &Path) -> io::Result<FilePreview> {
        self.check_root()?;
        let mut file = self.open_file_unchecked_root(path)?;
        let Some(format) = probe_image(&mut file)? else {
            return read_text(&file, true);
        };
        match decode_image(file, format) {
            Ok(image) => Ok(FilePreview::Image(image)),
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                Ok(FilePreview::ImageTooLarge)
            }
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                Ok(FilePreview::InvalidImage)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn text(&self, path: &Path) -> io::Result<Option<TextDocument>> {
        self.check_root()?;
        TextDocument::read(self.open_file_unchecked_root(path)?)
    }

    pub(crate) fn save(
        &self,
        path: &Path,
        original: &TextDocument,
        text: &str,
    ) -> io::Result<TextDocument> {
        self.mutate(&[path], || {
            let (parent, name) = self.parent(path)?;
            let source = self.open_file_unchecked_root(path)?;
            let permissions = source.metadata()?.permissions();
            let current = TextDocument::read(source)?.ok_or_else(stale)?;
            if current.snapshot != original.snapshot {
                return Err(stale());
            }
            let text = text.replace("\r\n", "\n");
            if text == original.text {
                return Ok(current);
            }
            let writable = open_regular_file(&parent, name, true)?;
            if FileIdentity::from(&writable.metadata()?) != original.snapshot.identity {
                return Err(stale());
            }
            drop(writable);
            let stage = Stage::new(&parent)?;
            let staged = OsStr::new("document");
            let mut output = create_file(stage.dir(), staged)?;
            output.write_all(&original.encode(&text))?;
            output.set_permissions(permissions)?;
            output.sync_all()?;
            drop(output);
            let updated = match read_text(&open_file(stage.dir(), staged)?, false)? {
                FilePreview::Text(document) => document,
                FilePreview::Large(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "the edited text exceeds the workspace editor limits",
                    ));
                }
                _ => return Err(stale()),
            };
            self.check_parent(path, &parent)?;
            if snapshot_in(&parent, name)? != original.snapshot {
                return Err(stale());
            }
            rename(stage.dir(), staged, &parent, name, true)?;
            Ok(updated)
        })
    }
}

fn snapshot_in(parent: &Dir, name: &OsStr) -> io::Result<Snapshot> {
    let file = open_file(parent, name)?;
    let metadata = file.metadata()?;
    if metadata.len() > MAX_EDITOR_BYTES as u64 {
        return Err(stale());
    }
    let identity = FileIdentity::from(&metadata);
    let mut file = file.take((MAX_EDITOR_BYTES + 1) as u64);
    let mut digest = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    if file.limit() == 0 {
        return Err(stale());
    }
    Ok(Snapshot {
        identity,
        digest: digest.finalize().into(),
    })
}

impl TextDocument {
    pub(crate) fn same_snapshot(&self, other: &Self) -> bool {
        self.snapshot == other.snapshot
    }

    pub(super) fn read(file: File) -> io::Result<Option<Self>> {
        match read_text(&file, false)? {
            FilePreview::Text(document) => Ok(Some(document)),
            _ => Ok(None),
        }
    }

    pub(crate) fn encode(&self, edited: &str) -> Vec<u8> {
        let crlf = self
            .endings
            .iter()
            .filter(|ending| **ending == LineEnding::CrLf)
            .count();
        let preferred = if crlf * 2 > self.endings.len() {
            LineEnding::CrLf
        } else {
            self.endings
                .first()
                .copied()
                .filter(|_| crlf * 2 == self.endings.len())
                .unwrap_or(LineEnding::Lf)
        };
        let lines: Vec<_> = edited.split_inclusive('\n').collect();
        let mut endings = vec![preferred; lines.len()];
        let diff = TextDiff::from_lines(self.text.as_str(), edited);
        for op in diff.ops() {
            let (old, new, count) = match *op {
                DiffOp::Equal {
                    old_index,
                    new_index,
                    len,
                } => (old_index, new_index, len),
                DiffOp::Replace {
                    old_index,
                    old_len,
                    new_index,
                    new_len,
                } => (old_index, new_index, old_len.min(new_len)),
                _ => continue,
            };
            let count = count.min(self.endings.len().saturating_sub(old));
            if count > 0 {
                endings[new..new + count].copy_from_slice(&self.endings[old..old + count]);
            }
        }
        let mut result = Vec::with_capacity(edited.len() + usize::from(self.bom) * 3);
        if self.bom {
            result.extend_from_slice(b"\xef\xbb\xbf");
        }
        for (line, ending) in lines.into_iter().zip(endings) {
            if let (Some(content), LineEnding::CrLf) = (line.strip_suffix('\n'), ending) {
                result.extend_from_slice(content.as_bytes());
                result.extend_from_slice(b"\r\n");
            } else {
                result.extend_from_slice(line.as_bytes());
            }
        }
        result
    }
}

pub(super) fn read_text(file: &File, show_excerpt: bool) -> io::Result<FilePreview> {
    let metadata = file.metadata()?;
    let oversized = metadata.len() > MAX_EDITOR_BYTES as u64;
    if oversized && !show_excerpt {
        return Ok(FilePreview::Large(None));
    }
    let limit = if oversized {
        EXCERPT_BYTES
    } else {
        MAX_EDITOR_BYTES + 1
    };
    let mut bytes = Vec::new();
    file.take(limit as u64).read_to_end(&mut bytes)?;
    let body = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let large = || FilePreview::Large(show_excerpt.then(|| text_excerpt(body)).flatten());
    if oversized || bytes.len() > MAX_EDITOR_BYTES {
        return Ok(large());
    }
    if body.contains(&0) {
        return Ok(FilePreview::External);
    }
    let Ok(source) = std::str::from_utf8(body) else {
        return Ok(FilePreview::External);
    };
    let mut endings = Vec::new();
    for (index, line) in source.split_inclusive('\n').enumerate() {
        if index >= MAX_EDITOR_LINES || line.len() > MAX_EDITOR_LINE_BYTES {
            return Ok(large());
        }
        if line.ends_with("\r\n") {
            endings.push(LineEnding::CrLf);
        } else if line.ends_with('\n') {
            endings.push(LineEnding::Lf);
        }
    }
    Ok(FilePreview::Text(TextDocument {
        text: source.replace("\r\n", "\n"),
        snapshot: Snapshot {
            identity: FileIdentity::from(&metadata),
            digest: Sha256::digest(&bytes).into(),
        },
        bom: body.len() != bytes.len(),
        endings,
    }))
}

fn text_excerpt(body: &[u8]) -> Option<String> {
    let prefix = &body[..body.len().min(EXCERPT_BYTES)];
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&prefix[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    if text.is_empty()
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(
        text.lines()
            .take(64)
            .map(|line| line.chars().take(240).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}
