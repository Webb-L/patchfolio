use gpui_kit::{AssetSource, Result, SharedString, assets};
use std::borrow::Cow;

pub(super) const APP_ICON_PATH: &str = "patchfolio.png";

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
        KeyRound,
        LayoutDashboard,
        Link,
        Link2Off,
        List,
        ListChevronsDownUp,
        ListChevronsUpDown,
        ListFilter,
        ListTree,
        Lock,
        Play,
        Save,
        ShieldCheck,
        Strikethrough,
        Tag,
        Terminal,
        Upload,
    ]
);
pub(super) struct AppIcons;

impl AssetSource for AppIcons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON_PATH {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../../assets/patchfolio.png"
            ))));
        }
        match WorkspaceIcons.load(path)? {
            Some(svg) => Ok(Some(svg)),
            None => assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut icons = assets::Assets.list(path)?;
        icons.extend(WorkspaceIcons.list(path)?);
        if APP_ICON_PATH.starts_with(path) {
            icons.push(APP_ICON_PATH.into());
        }
        Ok(icons)
    }
}
