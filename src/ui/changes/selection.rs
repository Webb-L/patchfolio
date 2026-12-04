use crate::git::diff::{DiffLine, Hunk};
use std::{ops::Range, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Version {
    Old,
    New,
}

impl Version {
    pub(super) fn number(self, line: &DiffLine) -> Option<usize> {
        match self {
            Self::Old => line.old_number,
            Self::New => line.new_number,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Point {
    pub(super) row: (usize, usize),
    pub(super) offset: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) version: Version,
    pub(super) anchor: Point,
    pub(super) head: Point,
}

impl Selection {
    pub(super) fn offsets(self, row: (usize, usize), len: usize) -> Option<Range<usize>> {
        let start = self.anchor.min(self.head);
        let end = self.anchor.max(self.head);
        if start == end || row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row {
            start.offset.min(len)
        } else {
            0
        };
        let to = if row == end.row {
            end.offset.min(len)
        } else {
            len
        };
        Some(from..to)
    }

    pub(super) fn clipboard(self, path: &Path, hunks: &[Hunk]) -> Option<String> {
        let first = self.anchor.min(self.head);
        let last = self.anchor.max(self.head);
        if first == last {
            return None;
        }
        let mut start = None;
        let mut end = None;
        let mut content = String::new();
        for h in first.row.0..=last.row.0 {
            let lines = &hunks.get(h)?.lines;
            let from = if h == first.row.0 { first.row.1 } else { 0 };
            let to = if h == last.row.0 {
                last.row.1 + 1
            } else {
                lines.len()
            };
            for (i, line) in lines.get(from..to)?.iter().enumerate() {
                let Some(number) = self.version.number(line) else {
                    continue;
                };
                let range = self.offsets((h, from + i), usize::MAX)?;
                let text = String::from_utf8_lossy(&line.content);
                let a = source_offset(&text, range.start);
                let b = source_offset(&text, range.end);
                if start.is_some() {
                    content.push('\n');
                } else {
                    start = Some((number, text[..a].chars().count() + 1));
                }
                // The end is inclusive, except that column 1 also identifies a blank line.
                end = Some((number, text[..b].chars().count().max(1)));
                content.push_str(&text[a..b]);
            }
        }
        let ((a_line, a_col), (b_line, b_col)) = (start?, end?);
        let relative_path = path.to_string_lossy().replace(['\r', '\n'], "\\n");
        Some(format!(
            "{relative_path} {a_line}:{a_col}~{b_line}:{b_col}\n{content}"
        ))
    }
}

fn source_offset(text: &str, displayed: usize) -> usize {
    let mut offset = 0;
    for (byte, ch) in text.char_indices() {
        let width = if ch == '\t' { 4 } else { ch.len_utf8() };
        if displayed < offset + width.div_ceil(2) {
            return byte;
        }
        offset += width;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copy_uses_the_repository_relative_path_and_inclusive_character_columns() {
        let hunks = [Hunk {
            header: String::new(),
            lines: [
                (Some(40), None, "old"),
                (None, Some(45), "\t你好 world"),
                (None, Some(46), "second"),
                (Some(41), Some(47), "context"),
            ]
            .map(|(old_number, new_number, text)| DiffLine {
                old_number,
                new_number,
                content: text.as_bytes().to_vec(),
                no_newline: false,
            })
            .into(),
        }];
        let mut selection = Selection {
            version: Version::New,
            anchor: Point {
                row: (0, 2),
                offset: 3,
            },
            head: Point {
                row: (0, 1),
                offset: 4,
            },
        };
        assert_eq!(
            selection
                .clipboard(Path::new("nested/file.kt"), &hunks)
                .as_deref(),
            Some("nested/file.kt 45:2~46:3\n你好 world\nsec"),
        );
        selection.head.offset = 0;
        assert_eq!(
            selection
                .clipboard(Path::new("nested dir/file.kt"), &hunks)
                .as_deref(),
            Some("nested dir/file.kt 45:1~46:3\n\t你好 world\nsec"),
        );
        selection.version = Version::Old;
        selection.anchor = Point {
            row: (0, 0),
            offset: 1,
        };
        selection.head = Point {
            row: (0, 3),
            offset: 2,
        };
        assert_eq!(
            selection.clipboard(Path::new("file.kt"), &hunks).as_deref(),
            Some("file.kt 40:2~41:2\nld\nco"),
        );
    }
}
