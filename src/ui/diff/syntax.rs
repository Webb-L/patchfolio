use std::{
    ops::Range,
    path::Path,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::{HighlightStyle, SharedString, rgb};
use syntect::{
    easy::ScopeRangeIterator,
    parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet},
};

use super::{DiffLine, Document, FileChange, LONG_LINE_BYTES, line_source};
use crate::ui::theme::SyntaxToken as Token;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

static SCOPES: LazyLock<Vec<(Scope, Token)>> = LazyLock::new(|| {
    [
        ("comment", Token::Comment),
        ("keyword", Token::Keyword),
        ("storage", Token::Keyword),
        ("string", Token::String),
        ("constant", Token::Constant),
        ("entity.name.function", Token::Function),
        ("support.function", Token::Function),
        ("entity.name.type", Token::Type),
        ("entity.name.tag", Token::Type),
        ("support.type", Token::Type),
        ("support.class", Token::Type),
    ]
    .into_iter()
    .map(|(scope, token)| (Scope::new(scope).expect("valid syntax scope"), token))
    .collect()
});

pub(super) struct Span {
    range: Range<usize>,
    token: Token,
}

impl Span {
    pub(super) fn style(&self, dark: bool) -> (Range<usize>, HighlightStyle) {
        (
            self.range.clone(),
            HighlightStyle {
                color: Some(rgb(self.token.color(dark)).into()),
                ..Default::default()
            },
        )
    }
}

pub(super) type FileHighlights = [Vec<Vec<Span>>; 2];

pub(in crate::ui) fn language_token(path: &Path) -> Option<&str> {
    // Syntect accepts both extensions and names such as Makefile and Dockerfile.
    if path.file_name()?.eq_ignore_ascii_case("CMakeLists.txt") {
        return Some("cmake");
    }
    let token = path.extension().or_else(|| path.file_name())?.to_str()?;
    Some(match token.to_ascii_lowercase().as_str() {
        "jsx" | "mjs" | "cjs" => "js",
        "jsonc" => "json",
        "mts" | "cts" => "ts",
        _ => token,
    })
}

fn syntax(path: &Path) -> Option<&'static SyntaxReference> {
    path.file_name()
        .and_then(|name| SYNTAXES.find_syntax_by_extension(name.to_str()?))
        .or_else(|| SYNTAXES.find_syntax_by_extension(language_token(path)?))
        .filter(|syntax| syntax.name != "Plain Text")
}

pub(super) fn highlight(
    doc: &Document,
    file: &FileChange,
    cancel: &AtomicBool,
) -> Option<FileHighlights> {
    let paths = [file.old_path.as_deref().unwrap_or(&file.path), &file.path];
    let mut sides = FileHighlights::default();
    for (side, grammar) in paths.into_iter().map(syntax).enumerate() {
        let Some(grammar) = grammar else { continue };
        let rows = &mut sides[side];
        rows.reserve(doc.lines.len());
        let mut parser = ParseState::new(grammar);
        let mut scopes = ScopeStack::new();
        let mut hunk_starts = doc.hunk_starts.iter().copied().peekable();
        for (i, line) in doc.lines.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if hunk_starts.next_if_eq(&i).is_some() {
                parser = ParseState::new(grammar);
                scopes = ScopeStack::new();
            }
            let present = [line.old_number, line.new_number][side].is_some();
            let mut spans = Vec::new();
            if present {
                if let Some(parsed) = highlight_line(line, &mut parser, &mut scopes) {
                    spans = parsed;
                } else {
                    parser = ParseState::new(grammar);
                    scopes = ScopeStack::new();
                }
            }
            rows.push(spans);
        }
    }
    Some(sides)
}

fn highlight_line(
    line: &DiffLine,
    parser: &mut ParseState,
    scopes: &mut ScopeStack,
) -> Option<Vec<Span>> {
    source_spans(line_source(line), parser, scopes)
}

pub(in crate::ui) struct PreviewLine {
    pub text: SharedString,
    spans: Vec<Span>,
}

impl PreviewLine {
    pub(in crate::ui) fn highlights(&self, dark: bool) -> Vec<(Range<usize>, HighlightStyle)> {
        self.spans.iter().map(|span| span.style(dark)).collect()
    }
}

pub(in crate::ui) fn preview(
    path: &Path,
    text: &str,
    cancel: &AtomicBool,
) -> Option<Vec<PreviewLine>> {
    let grammar = syntax(path);
    let mut parser = grammar.map(ParseState::new);
    let mut scopes = ScopeStack::new();
    let mut lines = Vec::new();
    for line in text.lines() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let text = line.replace('\t', "    ");
        let spans = parser
            .as_mut()
            .and_then(|parser| source_spans(text.clone(), parser, &mut scopes));
        if spans.is_none() && grammar.is_some() {
            parser = grammar.map(ParseState::new);
            scopes = ScopeStack::new();
        }
        lines.push(PreviewLine {
            text: text.into(),
            spans: spans.unwrap_or_default(),
        });
    }
    Some(lines)
}

fn source_spans(
    mut text: String,
    parser: &mut ParseState,
    scopes: &mut ScopeStack,
) -> Option<Vec<Span>> {
    if text.len() > LONG_LINE_BYTES {
        // shortcut: render unusually long lines as plain text so one generated line cannot hold up the preview.
        return None;
    }
    let len = text.len();
    text.push('\n');
    let operations = parser.parse_line(&text, &SYNTAXES).ok()?;
    let mut spans: Vec<Span> = Vec::new();
    for (mut range, operation) in ScopeRangeIterator::new(&operations, &text) {
        scopes.apply(operation).ok()?;
        range.end = range.end.min(len);
        if range.is_empty() {
            continue;
        }
        if let Some(token) = scopes.scopes.iter().rev().find_map(|&scope| {
            SCOPES
                .iter()
                .find_map(|&(prefix, token)| prefix.is_prefix_of(scope).then_some(token))
        }) {
            if let Some(last) = spans.last_mut()
                && last.token == token
                && last.range.end == range.start
            {
                last.range.end = range.end;
            } else {
                spans.push(Span { range, token });
            }
        }
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::{FileStatus, Hunk};

    #[test]
    fn editor_language_tokens_select_the_same_grammar_as_file_previews() {
        for (file, expected) in [
            ("src/示例.RS", "Rust"),
            ("tool.py", "Python"),
            ("src/main.mjs", "JavaScript"),
            ("app.tsx", "TypeScriptReact"),
            ("config.jsonc", "JSON"),
            ("build/CMakeLists.txt", "CMake"),
            ("Makefile", "Makefile"),
            ("Dockerfile", "Dockerfile"),
        ] {
            let path = Path::new(file);
            let token = language_token(path).unwrap();
            assert_eq!(
                SYNTAXES.find_syntax_by_token(token).unwrap().name,
                expected,
                "{file}"
            );
            assert_eq!(syntax(path).unwrap().name, expected, "{file}");
        }
        for file in ["readme.txt", "source.unknown-extension"] {
            assert!(syntax(Path::new(file)).is_none());
        }
    }

    #[test]
    fn committed_file_preview_uses_the_extension_and_preserves_plain_text() {
        let cancel = AtomicBool::new(false);
        let source = "pub fn target() {\n\tlet number = 42;\n}";
        let rust = preview(Path::new("code.rs"), source, &cancel).unwrap();
        let plain = preview(Path::new("note.patchfolio-unknown"), source, &cancel).unwrap();
        assert!(rust.iter().any(|line| !line.spans.is_empty()));
        assert!(plain.iter().all(|line| line.spans.is_empty()));
        assert_eq!(rust[1].text, "    let number = 42;");
        assert_eq!(rust[1].text, plain[1].text);
    }

    #[test]
    fn kotlin_diff_colors_display_bytes_and_keeps_side_and_hunk_context_separate() {
        let line = |old_number, new_number, text: &str| DiffLine {
            old_number,
            new_number,
            content: text.as_bytes().to_vec(),
            no_newline: false,
        };
        let cancel = AtomicBool::new(false);
        let doc = Document::build(
            vec![
                Hunk {
                    header: "@@ -1,2 +1,2 @@".into(),
                    lines: vec![
                        line(Some(1), None, "/* comment"),
                        line(None, Some(1), "\tval flags = \"开启\" // setting"),
                        line(Some(2), Some(2), "val next = 2"),
                    ],
                },
                Hunk {
                    header: "@@ -10 +10 @@".into(),
                    lines: vec![line(Some(10), Some(10), "val other = 3")],
                },
            ],
            &cancel,
        )
        .unwrap();
        let file = FileChange {
            path: "app/build.gradle.kts".into(),
            old_path: None,
            status: FileStatus::Modified,
        };
        let painted = highlight(&doc, &file, &cancel).unwrap();
        let display = line_source(&doc.lines[1]);
        let marked = painted[1][1]
            .iter()
            .map(|span| (&display[span.range.clone()], span.token))
            .collect::<Vec<_>>();
        assert!(marked.contains(&("val", Token::Keyword)));
        assert!(marked.contains(&("\"开启\"", Token::String)));
        assert!(marked.contains(&("// setting", Token::Comment)));
        assert!(painted[0][1].is_empty() && painted[1][0].is_empty());
        assert_eq!(painted[0][2][0].token, Token::Comment);
        assert_eq!(painted[1][2][0].token, Token::Keyword);
        assert_eq!(painted[0][3][0].token, Token::Keyword);
        assert!(syntax(Path::new("data.unknown-extension")).is_none());
        cancel.store(true, Ordering::Relaxed);
        assert!(highlight(&doc, &file, &cancel).is_none());
    }
}
