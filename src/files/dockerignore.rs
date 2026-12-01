use regex::Regex;
use std::path::{Path, PathBuf};

use super::ignore::{IgnoreCheck, IgnoreDiagnostic, IgnoreMatch};

enum Pattern {
    Exact(String),
    StartsWith(String),
    EndsWith(String),
    Regex(Regex),
}

impl Pattern {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Exact(value) => path == value,
            Self::StartsWith(value) => path.starts_with(value),
            Self::EndsWith(value) => {
                path.ends_with(value) || value.strip_prefix('/').is_some_and(|value| path == value)
            }
            Self::Regex(pattern) => pattern.is_match(path),
        }
    }
}

pub(super) fn check(source: &Path, context: PathBuf, document: &str, target: &Path) -> IgnoreCheck {
    let path = target
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let mut diagnostics = Vec::new();
    let mut matched = None;
    for (index, raw) in document
        .strip_prefix('\u{feff}')
        .unwrap_or(document)
        .lines()
        .enumerate()
    {
        if raw.starts_with('#') {
            continue;
        }
        let line = index + 1;
        let raw_pattern = raw.trim();
        if raw_pattern.is_empty() {
            continue;
        }
        let negated = raw_pattern.starts_with('!');
        let rule = raw_pattern.strip_prefix('!').unwrap_or(raw_pattern).trim();
        let clean = clean_pattern(rule);
        let pattern = if rule.is_empty() {
            Err("missing negated pattern".to_owned())
        } else if clean.is_empty() {
            continue;
        } else {
            compile(&clean)
        };
        match pattern {
            Ok(pattern)
                if pattern.matches(&path)
                    || path
                        .match_indices('/')
                        .any(|(i, _)| pattern.matches(&path[..i])) =>
            {
                matched = Some(IgnoreMatch {
                    source: source.to_owned(),
                    line,
                    pattern: raw.to_owned(),
                    ignored: !negated,
                });
            }
            Ok(_) => (),
            Err(message) => diagnostics.push(IgnoreDiagnostic {
                source: source.to_owned(),
                line,
                message,
            }),
        }
    }
    IgnoreCheck {
        context,
        matched,
        diagnostics,
        tracked: None,
    }
}

fn clean_pattern(pattern: &str) -> String {
    #[cfg(windows)]
    let current = pattern.replace('\\', "/");
    #[cfg(windows)]
    let pattern = current.as_str();
    let rooted = pattern.starts_with('/');
    let mut parts = Vec::new();
    for part in pattern.split('/') {
        match part {
            "" | "." => (),
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if rooted => (),
            part => parts.push(part),
        }
    }
    parts.join("/")
}

#[derive(PartialEq)]
enum Form {
    Exact,
    Prefix,
    Suffix,
    Regex,
}

fn compile(pattern: &str) -> Result<Pattern, String> {
    let mut chars = pattern.chars().enumerate().peekable();
    let mut expression = String::from(r"\A");
    let mut form = Form::Exact;
    while let Some((index, char)) = chars.next() {
        match char {
            '*' if chars.next_if(|(_, next)| *next == '*').is_some() => {
                chars.next_if(|(_, next)| *next == '/');
                if chars.peek().is_none() {
                    if form == Form::Exact {
                        form = Form::Prefix;
                    } else {
                        expression.push_str(".*");
                        form = Form::Regex;
                    }
                } else {
                    expression.push_str("(?:.*/)?");
                    form = Form::Regex;
                }
                if index == 0 {
                    form = Form::Suffix;
                }
            }
            '*' => {
                expression.push_str("[^/]*");
                form = Form::Regex;
            }
            '?' => {
                expression.push_str("[^/]");
                form = Form::Regex;
            }
            '[' => {
                expression.push('[');
                if chars.next_if(|(_, next)| *next == '^').is_some() {
                    expression.push('^');
                }
                let mut closed = false;
                let mut count = 0;
                while let Some((_, next)) = chars.next() {
                    match next {
                        ']' if count > 0 => {
                            expression.push(']');
                            closed = true;
                            break;
                        }
                        '\\' => {
                            let (_, escaped) = chars
                                .next()
                                .ok_or_else(|| "unterminated escape".to_owned())?;
                            expression.push_str(&regex::escape(&escaped.to_string()));
                        }
                        '-' => expression.push('-'),
                        literal => expression.push_str(&regex::escape(&literal.to_string())),
                    }
                    count += 1;
                }
                if !closed {
                    return Err("unterminated character class".into());
                }
                form = Form::Regex;
            }
            '\\' => {
                let (_, escaped) = chars
                    .next()
                    .ok_or_else(|| "unterminated escape".to_owned())?;
                expression.push_str(&regex::escape(&escaped.to_string()));
                form = Form::Regex;
            }
            literal => expression.push_str(&regex::escape(&literal.to_string())),
        }
    }
    Ok(match form {
        Form::Exact => Pattern::Exact(pattern.into()),
        Form::Prefix => {
            Pattern::StartsWith(pattern.trim_end_matches('/').trim_end_matches("**").into())
        }
        Form::Suffix => Pattern::EndsWith(pattern[2..].into()),
        Form::Regex => {
            expression.push_str(r"\z");
            Pattern::Regex(Regex::new(&expression).map_err(|error| error.to_string())?)
        }
    })
}
