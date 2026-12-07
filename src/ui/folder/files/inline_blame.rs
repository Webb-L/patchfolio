use super::*;
use crate::{
    files::{MAX_EDITOR_BYTES, MAX_EDITOR_LINES},
    git::history::{BlameLine, blame_contents},
    ui::{LatestGitRead, author_avatar::AuthorAvatar, history::timestamp},
};
use gpui_kit::component::input::RopeExt;

#[derive(Default)]
pub(super) struct InlineBlame {
    read: LatestGitRead,
    lines: Vec<BlameLine>,
    row: Option<usize>,
}

impl FilesPage {
    pub(in crate::ui::folder) fn clear_inline_blame(&mut self, cx: &mut App) {
        self.inline_blame.read.cancel();
        self.inline_blame.lines.clear();
        if self.inline_blame.row.take().is_some() {
            self.editor().update(cx, |editor, cx| {
                editor.set_line_end_annotation(None, None, cx)
            });
        }
    }

    fn inline_blame_target(&self) -> Option<(&Worktree, PathBuf, &Arc<DocumentContent>)> {
        let doc = self.document.as_ref()?;
        if self.generation != doc.generation || doc.original().is_none() {
            return None;
        }
        let absolute = self.scope.as_ref()?.root().join(&doc.path);
        let tree = self
            .source
            .as_ref()?
            .worktrees
            .iter()
            .filter(|tree| absolute.starts_with(&tree.root_path))
            .max_by_key(|tree| tree.root_path.components().count())?;
        let relative = absolute.strip_prefix(&tree.root_path).ok()?;
        Some((tree, relative.to_owned(), &doc.content))
    }

    pub(super) fn sync_inline_blame(&mut self, cx: &mut App) {
        if self.inline_blame.lines.is_empty() {
            return;
        }
        let editor = self.editor().read(cx);
        let row = (!editor.is_composing()).then(|| editor.cursor_position().line as usize);
        if std::mem::replace(&mut self.inline_blame.row, row) == row {
            return;
        }
        let line = row.and_then(|row| self.inline_blame.lines.get(row).map(|line| (row, line)));
        let (annotation, avatar) = match line {
            None => (None, None),
            Some((row, line)) if line.commit_id.bytes().all(|b| b == b'0') => {
                (Some((row, message("files_blame_uncommitted"))), None)
            }
            Some((row, line)) => {
                let author: SharedString = line.author.clone().into();
                let text = format!("{author} · {}", timestamp(line.timestamp)).into();
                let avatar = AuthorAvatar::new(author, &line.author_email);
                let avatar: Rc<dyn Fn() -> AnyElement> =
                    Rc::new(move || avatar.clone().into_any_element());
                (Some((row, text)), Some(avatar))
            }
        };
        self.editor().update(cx, |editor, cx| {
            editor.set_line_end_annotation(annotation, avatar, cx)
        });
    }
}

impl FolderView {
    pub(in crate::ui::folder) fn refresh_inline_blame_after_git(
        &mut self,
        batch: &RefreshBatch,
        cx: &mut Context<Self>,
    ) {
        if !self.dashboard
            && self.entry == Entry::Files
            && self
                .files
                .inline_blame_target()
                .is_some_and(|(tree, _, _)| {
                    batch.repositories.contains(&tree.common_git_dir)
                        || batch.worktree_refs.contains(tree)
                })
        {
            self.refresh_inline_blame(false, cx);
        }
    }

    pub(super) fn refresh_inline_blame(&mut self, edited: bool, cx: &mut Context<Self>) {
        if self.dashboard || self.entry != Entry::Files {
            return;
        }
        if self.files.editor().read(cx).is_composing() {
            return;
        }
        self.files.clear_inline_blame(cx);
        let Some((tree, path, document)) = self.files.inline_blame_target() else {
            return;
        };
        let tree = tree.clone();
        let document = document.clone();
        let text = self.files.editor().read(cx).text();
        // The rope also counts the final caret-only row in newline-terminated text.
        if text.len() == 0
            || text.len() > MAX_EDITOR_BYTES
            || text.lines_len() > MAX_EDITOR_LINES + 1
        {
            return;
        }
        let text = text.clone();
        let request = self.files.inline_blame.read.start();
        let pending = request.clone();
        let executor = cx.background_executor().clone();
        let delay = edited.then(|| executor.timer(Duration::from_millis(250)));
        let task = executor.spawn(async move {
            if let Some(delay) = delay {
                delay.await;
            }
            if pending.load(Ordering::Acquire) {
                return Vec::new();
            }
            let contents = document.original().unwrap().encode(&text.to_string());
            blame_contents(&tree, &path, &contents, &pending).unwrap_or_default()
        });
        cx.spawn(async move |view, cx| {
            let lines = task.await;
            let _ = view.update(cx, |this, cx| {
                if this.files.inline_blame.read.finish(&request) {
                    this.files.inline_blame.lines = lines;
                    this.files.sync_inline_blame(cx);
                }
            });
        })
        .detach();
    }
}
