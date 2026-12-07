use super::{GitError, Mode, RefreshQueue, Worktree, WriteError, WriteScope, execute, invalid};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const KEY: &str = "commit.template";
const MAX_TEMPLATE_BYTES: u64 = 1024 * 1024;

pub(crate) struct CommitTemplate {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
}

pub(crate) fn load(
    tree: &Worktree,
    cancel: &AtomicBool,
) -> Result<Option<CommitTemplate>, GitError> {
    let output = execute(
        &tree.root_path,
        &["config", "--null", "--type=path", "--get", KEY].map(AsRef::as_ref),
        Mode::BackgroundRead(cancel),
        |_| {},
    )?;
    if output.status.code() == Some(1) && output.diagnostic.is_empty() {
        return Ok(None);
    }
    let bytes = output.checked()?;
    let value = bytes
        .strip_suffix(b"\0")
        .ok_or_else(|| invalid("unterminated commit template path"))?;
    if value.is_empty() {
        return Ok(None);
    }
    let path = tree.root_path.join(super::git_string(value)?);
    let text = strip_comments(tree, &read_file(&path)?)?;
    Ok(Some(CommitTemplate { path, text }))
}

fn read_file(path: &Path) -> Result<String, GitError> {
    let read = || {
        if !fs::metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let mut text = String::new();
        File::open(path)?
            .take(MAX_TEMPLATE_BYTES + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > MAX_TEMPLATE_BYTES || text.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a text template of at most 1 MiB",
            ));
        }
        Ok(text
            .strip_prefix('\u{feff}')
            .unwrap_or(&text)
            .replace("\r\n", "\n"))
    };
    read().map_err(|error| {
        io::Error::new(error.kind(), format!("{}: {error}", path.display())).into()
    })
}

pub(crate) fn configure(
    tree: &Worktree,
    path: Option<&Path>,
    queue: &RefreshQueue,
) -> Result<(), WriteError> {
    tree.selection(())
        .write_locked(WriteScope::Shared, queue, |tree| {
            if let Some(path) = path {
                let path = tree.root_path.join(path);
                read_file(&path)?;
                execute(
                    &tree.root_path,
                    &[
                        "config".as_ref(),
                        "--worktree".as_ref(),
                        "--replace-all".as_ref(),
                        KEY.as_ref(),
                        path.as_os_str(),
                    ],
                    Mode::Write,
                    |_| {},
                )?
                .checked()?;
            } else {
                let result = execute(
                    &tree.root_path,
                    &["config", "--worktree", "--unset-all", KEY].map(AsRef::as_ref),
                    Mode::Write,
                    |_| {},
                )?;
                if result.status.code() != Some(5) || !result.diagnostic.is_empty() {
                    result.checked()?;
                }
            }
            Ok(())
        })
}

fn strip_comments(tree: &Worktree, text: &str) -> Result<String, GitError> {
    super::super::pipe_input(
        super::super::git_command(&tree.root_path, Mode::Write)?,
        &["stripspace".as_ref(), "--strip-comments".as_ref()],
        text.as_bytes(),
        |output| {
            let mut text = String::new();
            output.read_to_string(&mut text)?;
            Ok(text)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{changes::Changes, support::GitFixture};

    #[test]
    fn configures_the_selected_worktree_and_falls_back_after_clearing() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        let linked = fixture.add_worktree("linked");
        fixture.git(repo, ["config", "extensions.worktreeConfig", "true"]);
        fixture.git(repo, ["config", KEY, "commit guide.txt"]);
        for directory in [repo, &linked] {
            fs::write(
                directory.join("commit guide.txt"),
                b"Subject\r\n\r\n# Guidance\r\n",
            )
            .unwrap();
        }
        let tree = Worktree::discover(&linked).unwrap();
        let cancel = AtomicBool::default();
        let (queue, _) = RefreshQueue::channel();
        let inherited = load(&tree, &cancel).unwrap().unwrap();
        assert_eq!(inherited.path, tree.root_path.join("commit guide.txt"));
        assert_eq!(inherited.text, "Subject\n");

        let path = tree.root_path.join("linked template.txt");
        fs::write(&path, b"Linked draft\n").unwrap();
        configure(&tree, Some(&path), &queue).unwrap();
        assert_eq!(load(&tree, &cancel).unwrap().unwrap().path, path);
        assert_eq!(
            fixture.git(repo, ["config", "--local", "--get", KEY]),
            b"commit guide.txt\n"
        );
        fs::write(&path, b"bad\0encoding").unwrap();
        assert!(configure(&tree, Some(&path), &queue).is_err());
        configure(&tree, None, &queue).unwrap();
        assert_eq!(load(&tree, &cancel).unwrap().unwrap().path, inherited.path);
        assert_eq!(fs::read(&path).unwrap(), b"bad\0encoding");
    }

    #[test]
    fn strips_only_configured_template_comments_and_keeps_message_content() {
        let fixture = GitFixture::new();
        let repo = &fixture.repo;
        fixture.git(repo, ["config", "core.commentChar", ";"]);
        let tree = Worktree::discover(repo).unwrap();
        fixture.git(repo, ["config", KEY, "guide.txt"]);
        fs::write(repo.join("guide.txt"), "; Just comments\n").unwrap();
        let cancel = AtomicBool::default();
        assert!(load(&tree, &cancel).unwrap().unwrap().text.is_empty());
        fs::write(
            repo.join("guide.txt"),
            "修复输入框\n\n#123\n; Instructions\n",
        )
        .unwrap();
        let message = load(&tree, &cancel).unwrap().unwrap().text;
        fs::write(repo.join("file"), b"content\n").unwrap();
        fixture.git(repo, ["add", "--", "file"]);
        let changes = Changes::read(&tree, &AtomicBool::default()).unwrap();
        let (queue, _) = RefreshQueue::channel();
        changes.commit(&message, false, &queue).unwrap();
        assert_eq!(
            fixture.git(repo, ["log", "-1", "--format=%B"]),
            "修复输入框\n\n#123\n\n".as_bytes()
        );
    }
}
