use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    BHID_Transfer, FOLDERID_RecycleBinFolder, IShellItem, ITransferSource, KF_FLAG_DEFAULT,
    SHCreateItemFromParsingName, SHCreateItemInKnownFolder,
};
use windows::core::PCWSTR;

pub(in crate::files) fn recycle(path: &Path) -> io::Result<()> {
    if matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows Recycle Bin is unavailable for this network path",
        ));
    }
    let name: Vec<u16> = dunce::simplified(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: COM is initialized for this thread and all interfaces stay within the call.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(io::Error::other)?;
    // SAFETY: name is NUL-terminated and the shell interfaces stay live during recycling.
    let result = unsafe {
        (|| {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
            let parent = item.GetParent()?;
            let source: ITransferSource = parent.BindToHandler(None, &BHID_Transfer)?;
            let destination: IShellItem = SHCreateItemInKnownFolder(
                &FOLDERID_RecycleBinFolder,
                KF_FLAG_DEFAULT,
                PCWSTR::null(),
            )?;
            // Delete operations may permanently remove an item when recycling is unavailable.
            source.RecycleItem(&item, &destination, 0).map(drop)
        })()
    };
    // SAFETY: this balances the successful initialization after releasing the interfaces.
    unsafe { CoUninitialize() };
    result.map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_paths_are_refused_before_the_shell_operation() {
        for path in [r"\\catalog\share\item", r"\\?\UNC\catalog\share\item"] {
            assert_eq!(
                recycle(Path::new(path)).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
    }
}
