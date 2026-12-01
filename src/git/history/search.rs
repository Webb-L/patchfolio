use super::{
    GitError, Mode, Worktree, check_cancel, check_path, execute, git_string, invalid, number, oid,
    peel_commit, stream,
};
use std::{ffi::OsStr, io, path::PathBuf, process::Stdio, sync::atomic::AtomicBool};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSearchResult {
    pub path: PathBuf,
    pub commit_id: String,
    blob_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PathPreview {
    Text(String),
    Binary,
    TooLarge,
}

/// Find committed files in the current worktree's HEAD, preserving Git's native path bytes.
pub fn search_paths(
    tree: &Worktree,
    query: &str,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<Vec<PathSearchResult>, GitError> {
    check_cancel(cancel)?;
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let cwd = &tree.root_path;
    let Some(commit_id) = peel_commit(cwd, "HEAD", cancel)? else {
        return Ok(Vec::new());
    };
    let args = [
        "--no-replace-objects",
        "ls-tree",
        "-r",
        "-z",
        "--full-tree",
        &commit_id,
    ]
    .map(OsStr::new);
    let mut matches = Vec::new();
    stream(cwd, &args, Stdio::null(), cancel, |reader| {
        let mut record = Vec::new();
        while reader.read_until(0, &mut record)? != 0 {
            check_cancel(cancel)?;
            if record.pop() != Some(0) {
                return Err(invalid("unterminated Git tree record").into());
            }
            let mut parts = record.splitn(2, |&byte| byte == b'\t');
            let header = parts.next().unwrap_or_default();
            let name = parts
                .next()
                .ok_or_else(|| invalid("missing Git tree path"))?;
            let mut header = header.split(|&byte| byte == b' ');
            let _mode = header.next();
            let kind = header.next();
            let id = header.next();
            if kind == Some(b"blob") {
                let path = PathBuf::from(git_string(name)?);
                check_path(&path)?;
                if path.to_string_lossy().to_lowercase().contains(&needle) {
                    matches.push(PathSearchResult {
                        path,
                        commit_id: commit_id.clone(),
                        blob_id: oid(id.ok_or_else(|| invalid("missing Git tree object"))?)?,
                    });
                    if matches.len() == limit {
                        // Let Git finish normally without allocating or matching the remaining records.
                        io::copy(reader, &mut io::sink())?;
                        break;
                    }
                }
            }
            record.clear();
        }
        Ok(())
    })?;
    Ok(matches)
}

/// Use the blob from the search snapshot even if HEAD or the working file has since changed.
pub fn preview_path(
    tree: &Worktree,
    result: &PathSearchResult,
    cancel: &AtomicBool,
) -> Result<PathPreview, GitError> {
    const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;
    let read = |kind| {
        let args = ["--no-replace-objects", "cat-file", kind, &result.blob_id].map(OsStr::new);
        execute(&tree.root_path, &args, Mode::BackgroundRead(cancel), |_| {})?.checked()
    };
    let size = read("-s")?;
    let size = size
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid("unterminated Git blob size"))?;
    if number::<u64>(size)? > MAX_PREVIEW_BYTES {
        return Ok(PathPreview::TooLarge);
    }
    let blob = read("blob")?;
    if blob.contains(&0) {
        return Ok(PathPreview::Binary);
    }
    Ok(match String::from_utf8(blob) {
        Ok(text) => PathPreview::Text(text),
        Err(_) => PathPreview::Binary,
    })
}
