use gpui_kit::{AssetSource, Result, SharedString, assets};
use std::borrow::Cow;

assets::icon_assets!(
    WorkspaceIcons,
    [
        Bold,
        Clock,
        Code,
        Download,
        FilePlus,
        FileSearch,
        Files,
        FolderPlus,
        GitBranch,
        GitCommitHorizontal,
        Heading,
        Italic,
        LayoutDashboard,
        Link,
        Link2Off,
        List,
        ListChevronsDownUp,
        ListChevronsUpDown,
        ListFilter,
        ListTree,
        Save,
        Strikethrough,
        Tag,
        Terminal,
    ]
);
pub(super) struct AppIcons;

impl AssetSource for AppIcons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match WorkspaceIcons.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut icons = assets::Assets.list(path)?;
        icons.extend(WorkspaceIcons.list(path)?);
        Ok(icons)
    }
}
