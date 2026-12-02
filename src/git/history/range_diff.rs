use super::{ObjectFormat, check_cancel, invalid, number, resolve_commit};
use crate::git::{GitError, Mode, execute, repository::Worktree, stream};
use std::{ffi::OsStr, io, process::Stdio, sync::atomic::AtomicBool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairStatus {
    Unchanged,
    Modified,
    OldOnly,
    NewOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesCommit {
    pub id: String,
    pub ordinal: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub old: Option<SeriesCommit>,
    pub new: Option<SeriesCommit>,
    pub status: PairStatus,
    pub subject: String,
}

#[derive(Debug)]
pub struct RangeDiff {
    tree: Worktree,
    format: ObjectFormat,
    endpoints: [String; 4],
    members: [Vec<String>; 2],
    omitted_merges: [usize; 2],
    pairs: Vec<Pair>,
}

impl RangeDiff {
    pub fn compare(
        tree: &Worktree,
        revisions: [&OsStr; 4],
        cancel: &AtomicBool,
    ) -> Result<Self, GitError> {
        let cwd = &tree.root_path;
        let mode = Mode::BackgroundRead(cancel);
        let format = ObjectFormat::read(cwd, mode)?;
        let mut endpoints = [const { String::new() }; 4];
        for (index, (fixed, revision)) in endpoints.iter_mut().zip(revisions).enumerate() {
            *fixed = resolve_commit(cwd, revision, mode).map_err(|error| match error {
                GitError::Cancelled => error,
                _ => io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("range endpoint {} ({revision:?}): {error}", index + 1),
                )
                .into(),
            })?;
        }
        if endpoints[0] == endpoints[1] {
            return Err(invalid("old range base and tip are the same commit").into());
        }
        if endpoints[2] == endpoints[3] {
            return Err(invalid("new range base and tip are the same commit").into());
        }
        let ranges = range_args(&endpoints);
        let mut members = [Vec::new(), Vec::new()];
        let mut omitted_merges = [0; 2];
        for (index, range) in ranges.iter().enumerate() {
            let args = [
                "rev-list",
                "--no-merges",
                "--date-order",
                "--reverse",
                range,
                "--",
            ];
            let bytes = execute(cwd, &args.map(OsStr::new), mode, |_| {})?.checked()?;
            members[index] = bytes
                .split_inclusive(|&byte| byte == b'\n')
                .map(|line| format.parse_oid_line(line))
                .collect::<Result<_, _>>()?;
            let args = ["rev-list", "--count", "--merges", range, "--"].map(OsStr::new);
            let count = execute(cwd, &args, mode, |_| {})?.checked()?;
            omitted_merges[index] = number(count.trim_ascii_end())?;
        }
        let args = command("--no-patch", &ranges);
        let bytes = execute(cwd, &args, mode, |_| {})?.checked()?;
        let pairs = parse_pairs(format, [&members[0], &members[1]], &bytes, cancel)?;
        Ok(Self {
            tree: tree.clone(),
            format,
            endpoints,
            members,
            omitted_merges,
            pairs,
        })
    }

    pub fn endpoints(&self) -> &[String; 4] {
        &self.endpoints
    }

    pub fn omitted_merges(&self) -> [usize; 2] {
        self.omitted_merges
    }

    pub fn pairs(&self) -> &[Pair] {
        &self.pairs
    }

    /// Re-run the native interdiff for the frozen ranges and retain only the requested pair.
    pub fn patch(&self, index: usize, cancel: &AtomicBool) -> Result<String, GitError> {
        if !self
            .pairs
            .get(index)
            .is_some_and(|pair| pair.status == PairStatus::Modified)
        {
            return Err(invalid("patch difference requires a modified pair").into());
        }
        let ranges = range_args(&self.endpoints);
        let args = command("--patch", &ranges);
        let mut patch = Vec::new();
        let mut row = 0;
        stream(
            &self.tree.root_path,
            &args,
            Stdio::null(),
            cancel,
            |reader| {
                let mut line = Vec::new();
                while reader.read_until(b'\n', &mut line)? != 0 {
                    check_cancel(cancel)?;
                    let header = pair_line(&line).and_then(|line| {
                        parse_pair(self.format, [&self.members[0], &self.members[1]], line)
                    });
                    match header {
                        Ok(pair) if self.pairs.get(row) == Some(&pair) => row += 1,
                        Ok(_) => return Err(invalid("Git range-diff pairing changed").into()),
                        Err(_)
                            if row > 0
                                && let Some(content) = line.strip_prefix(b"    ") =>
                        {
                            if row - 1 == index {
                                patch.extend_from_slice(content);
                            }
                        }
                        Err(error) => return Err(error.into()),
                    }
                    line.clear();
                }
                Ok(())
            },
        )?;
        if row != self.pairs.len() {
            return Err(invalid("incomplete Git range-diff pairing").into());
        }
        Ok(String::from_utf8_lossy(&patch).into_owned())
    }
}

fn range_args([old_base, old_tip, new_base, new_tip]: &[String; 4]) -> [String; 2] {
    [
        format!("{old_base}..{old_tip}"),
        format!("{new_base}..{new_tip}"),
    ]
}

fn command<'a>(patch: &'a str, ranges: &'a [String; 2]) -> [&'a OsStr; 12] {
    [
        "-c",
        "log.showSignature=false",
        "range-diff",
        patch,
        "--no-color",
        "--no-notes",
        "--no-abbrev",
        "--no-ext-diff",
        "--no-textconv",
        &ranges[0],
        &ranges[1],
        "--",
    ]
    .map(OsStr::new)
}

fn parse_pairs(
    format: ObjectFormat,
    members: [&[String]; 2],
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<Vec<Pair>, GitError> {
    let mut seen = members.map(|ids| vec![false; ids.len()]);
    let mut pairs = Vec::new();
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        check_cancel(cancel)?;
        let pair = parse_pair(format, members, pair_line(line)?)?;
        for (seen, commit) in seen.iter_mut().zip([&pair.old, &pair.new]) {
            if let Some(commit) = commit
                && std::mem::replace(&mut seen[commit.ordinal - 1], true)
            {
                return Err(invalid("duplicate commit in Git range-diff pairing").into());
            }
        }
        pairs.push(pair);
    }
    if seen.into_iter().flatten().any(|seen| !seen) {
        return Err(invalid("incomplete Git range-diff pairing").into());
    }
    Ok(pairs)
}

fn pair_line(line: &[u8]) -> io::Result<&[u8]> {
    line.strip_suffix(b"\n")
        .ok_or_else(|| invalid("unterminated Git range-diff row"))
}

fn parse_pair(format: ObjectFormat, members: [&[String]; 2], mut line: &[u8]) -> io::Result<Pair> {
    let old = parse_side(format, members[0], &mut line)?;
    let status = field(&mut line);
    let new = parse_side(format, members[1], &mut line)?;
    let status = match (status, old.is_some(), new.is_some()) {
        (b"=", true, true) => PairStatus::Unchanged,
        (b"!", true, true) => PairStatus::Modified,
        (b"<", true, false) => PairStatus::OldOnly,
        (b">", false, true) => PairStatus::NewOnly,
        _ => return Err(invalid("invalid Git range-diff pairing status")),
    };
    Ok(Pair {
        old,
        new,
        status,
        subject: String::from_utf8_lossy(line).into_owned(),
    })
}

fn field<'a>(line: &mut &'a [u8]) -> &'a [u8] {
    *line = line.trim_ascii_start();
    let mut parts = line.splitn(2, |&byte| byte == b' ');
    let value = parts.next().unwrap_or_default();
    *line = parts.next().unwrap_or_default();
    value
}

fn parse_side(
    format: ObjectFormat,
    members: &[String],
    line: &mut &[u8],
) -> io::Result<Option<SeriesCommit>> {
    let ordinal = field(line)
        .strip_suffix(b":")
        .ok_or_else(|| invalid("invalid Git range-diff ordinal"))?;
    let id = field(line);
    if ordinal == b"-" {
        let width = match format {
            ObjectFormat::Sha1 => 40,
            ObjectFormat::Sha256 => 64,
        };
        if id.len() == width && id.iter().all(|&byte| byte == b'-') {
            return Ok(None);
        }
        return Err(invalid("invalid missing Git range-diff commit"));
    }
    if !ordinal.iter().all(u8::is_ascii_digit) {
        return Err(invalid("invalid Git range-diff ordinal"));
    }
    let ordinal = number::<usize>(ordinal)?;
    let id = format.parse_oid(id)?;
    if ordinal.checked_sub(1).and_then(|i| members.get(i)) != Some(&id) {
        return Err(invalid(
            "Git range-diff commit does not match its range position",
        ));
    }
    Ok(Some(SeriesCommit { id, ordinal }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_range_diff_pairs() {
        let old = ["a".repeat(40), "b".repeat(40)];
        let new = ["c".repeat(40)];
        let [a, b] = &old;
        let [c] = &new;
        let dashes = "-".repeat(40);
        let modified = format!(" 1:  {a} !  1:  {c} New subject\n");
        let deleted = format!(" 2:  {b} <  -:  {dashes} Old subject\n");
        let check = |text: &str| {
            parse_pairs(
                ObjectFormat::Sha1,
                [&old, &new],
                text.as_bytes(),
                &AtomicBool::default(),
            )
        };
        assert!(check(&format!("{modified}{deleted}")).is_ok());
        for bad in [
            modified.clone(),
            format!("{modified}{modified}{deleted}"),
            format!("{modified}{}", deleted.trim_end()),
            format!("{modified}{}", deleted.replace(b, c)),
            format!("{modified}{}", deleted.replace(b, &b[..7])),
            format!("{modified}{}", deleted.replace("2:", "1:")),
            format!("{modified}{}", deleted.replace(" < ", " = ")),
            format!("{modified}{}", deleted.replace(&dashes, "-")),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
    }
}
