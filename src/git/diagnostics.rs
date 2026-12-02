use std::io::{self, Read};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Git's stage, without a remote name, URL, path, or hook-controlled suffix.
    pub stage: &'static str,
    pub percent: Option<u8>,
}

fn progress(line: &str) -> Option<Progress> {
    let line = line.strip_prefix("remote: ").unwrap_or(line);
    if let Some((current, total)) = line
        .trim_end()
        .strip_prefix("Rebasing (")
        .and_then(|value| value.strip_suffix(')'))
        .and_then(|value| value.split_once('/'))
    {
        let current: u64 = current.parse().ok()?;
        let total: u64 = total.parse().ok()?;
        if total > 0 && current <= total {
            return Some(Progress {
                stage: "Rebasing",
                percent: Some((u128::from(current) * 100 / u128::from(total)) as u8),
            });
        }
    }
    for stage in [
        "Enumerating objects",
        "Counting objects",
        "Compressing objects",
        "Writing objects",
        "Receiving objects",
        "Resolving deltas",
        "Updating files",
        "Checking out files",
        "Filtering content",
        "Checking connectivity",
        "Finding sources",
        "Updating references",
    ] {
        if let Some(value) = line.strip_prefix(stage).and_then(|s| s.strip_prefix(':')) {
            let percent = value
                .trim_start()
                .split_once('%')
                .and_then(|(n, _)| n.parse::<u8>().ok())
                .filter(|n| *n <= 100);
            return Some(Progress { stage, percent });
        }
    }
    None
}

// Helpers, hooks and remotes can write arbitrary secrets. Retain Git's diagnostic clauses
// without echoing their arguments, URLs, headers, environment, or free-form remote messages.
fn diagnostic(line: &str) -> String {
    let severity = ["fatal: ", "error: ", "warning: ", "hint: ", "remote: "]
        .into_iter()
        .find(|prefix| line.starts_with(prefix))
        .unwrap_or("");
    let detail = &line[severity.len()..];
    for message in [
        "Authentication failed",
        "authentication failed",
        "Permission denied",
        "permission denied",
        "could not read Username",
        "could not read Password",
        "terminal prompts disabled",
        "Host key verification failed",
        "Could not resolve host",
        "Could not resolve hostname",
        "Connection refused",
        "Connection timed out",
        "The requested URL returned error: 401",
        "The requested URL returned error: 403",
        "The requested URL returned error: 404",
        "Repository not found",
        "repository not found",
        "not a git repository",
        "this operation must be run in a work tree",
        "detected dubious ownership",
        "not a valid object name",
        "Needed a single revision",
        "unknown revision or path not in the working tree",
        "did not match any file(s) known to git",
        "not a git command",
        "index.lock",
        "is not a valid ref",
        "cannot lock ref",
        "skipping maintenance",
        "nothing to commit",
        "non-fast-forward",
        "fetch first",
        "Not possible to fast-forward",
        "divergent branches",
        "non-empty directory",
        "already exists",
        "already checked out",
        "used by worktree",
        "not fully merged",
        "would be overwritten",
        "unmerged files",
        "unresolved conflict",
        "couldn't find remote ref",
        "does not appear to be a git repository",
        "checkout failed",
        "pre-receive hook declined",
        "denied to",
        "does not have a commit checked out",
        "does not point to a commit",
        "failed to push some refs",
        "failed to sign",
        "gpg failed to sign the data",
        "unable to access",
        "Could not read from remote repository",
    ] {
        if let Some((before, after)) = detail.split_once(message) {
            let before = if before.is_empty() { "" } else { "[…] " };
            let after = if after.is_empty() { "" } else { " […]" };
            return format!("{severity}{before}{message}{after}");
        }
    }
    format!("{severity}[Git diagnostic redacted]")
}

pub(super) fn read(mut pipe: impl Read, mut emit: impl FnMut(Progress)) -> io::Result<String> {
    const MAX_LINE: usize = 8192;
    let mut result = String::new();
    let mut line = Vec::new();
    let mut full_line = true;
    let mut chunk = [0; 4096];
    let mut finish = |bytes: &[u8], full: bool| {
        if bytes.is_empty() {
            return;
        }
        let text = if full {
            std::str::from_utf8(bytes).unwrap_or("")
        } else {
            ""
        };
        if let Some(event) = progress(text) {
            emit(event);
        } else {
            let message = diagnostic(text);
            if !result.lines().any(|previous| previous == message) {
                if !result.is_empty() {
                    result.push('\n');
                }
                result.push_str(&message);
            }
        }
    };
    loop {
        let count = match pipe.read(&mut chunk) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if count == 0 {
            finish(&line, full_line);
            break;
        }
        for &byte in &chunk[..count] {
            match byte {
                b'\r' | b'\n' => {
                    finish(&line, full_line);
                    line.clear();
                    full_line = true;
                }
                _ if line.len() < MAX_LINE => line.push(byte),
                _ => full_line = false,
            }
        }
    }
    Ok(result)
}
