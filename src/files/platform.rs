use cap_std::fs::{Dir, DirBuilder, File, Metadata, OpenOptions};
use std::ffi::{OsStr, OsString};
use std::io;

use super::path::{FileIdentity, protected_name, unsafe_path};

pub(super) struct Stage<'a> {
    parent: &'a Dir,
    name: OsString,
    identity: FileIdentity,
    dir: Option<Dir>,
}

impl<'a> Stage<'a> {
    pub fn new(parent: &'a Dir) -> io::Result<Self> {
        use cap_fs_ext::DirExt;
        let name = protected_name(parent)?;
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        #[cfg(not(unix))]
        builder.recursive(false);
        parent.create_dir_with(&name, &builder)?;
        let dir = parent.open_dir_nofollow(&name)?;
        require_plain_dir(&dir)?;
        let identity = FileIdentity::from(&dir.dir_metadata()?);
        Ok(Self {
            parent,
            name,
            identity,
            dir: Some(dir),
        })
    }

    pub(super) fn dir(&self) -> &Dir {
        self.dir.as_ref().expect("open staging directory")
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        // Windows capability directory handles prevent deletion while they are open.
        drop(self.dir.take());
        if self
            .parent
            .symlink_metadata(&self.name)
            .is_ok_and(|meta| meta.is_dir() && FileIdentity::from(&meta) == self.identity)
        {
            let _ = self.parent.remove_dir_all(&self.name);
        }
    }
}

pub(super) fn create_file(parent: &Dir, name: &OsStr) -> io::Result<File> {
    parent.open_with(name, OpenOptions::new().create_new(true).write(true))
}

pub(super) fn require_plain_file(file: &File) -> io::Result<()> {
    if !file.metadata()?.is_file() {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    if windows::is_reparse_handle(file)? {
        return Err(unsafe_path());
    }
    Ok(())
}

pub(super) fn require_plain_dir(dir: &Dir) -> io::Result<()> {
    if !dir.dir_metadata()?.is_dir() {
        return Err(unsafe_path());
    }
    #[cfg(windows)]
    if windows::is_reparse_handle(dir)? {
        return Err(unsafe_path());
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn is_reparse_point(_: &Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn is_hidden(_: &Metadata) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub(super) fn has_hidden_flag(dir: &Dir, name: &OsStr) -> bool {
    const UF_HIDDEN: u32 = 0x0000_8000;
    rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|metadata| metadata.st_flags & UF_HIDDEN != 0)
}

#[cfg(unix)]
pub(super) fn entry_names(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<OsString>>> {
    Ok(dir
        .entries()?
        .map(|entry| entry.map(|entry| entry.file_name())))
}

#[cfg(unix)]
pub(super) fn rename(
    from: &Dir,
    name: &OsStr,
    to: &Dir,
    target: &OsStr,
    replace: bool,
) -> io::Result<()> {
    if replace {
        from.rename(name, to, target)
    } else {
        rustix::fs::renameat_with(from, name, to, target, rustix::fs::RenameFlags::NOREPLACE)?;
        Ok(())
    }
}

#[cfg(windows)]
pub(super) use windows::{entry_names, is_hidden, is_reparse_point, rename};

#[cfg(windows)]
mod recycle;

#[cfg(windows)]
pub(super) use recycle::recycle;

#[cfg(windows)]
mod windows {
    use super::*;
    use cap_std::fs::MetadataExt;
    use std::mem::{offset_of, size_of};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::PathBuf;
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
        FileRenameInformation, NtOpenFile, NtSetInformationFile,
    };
    use windows_sys::Win32::Foundation::{
        NTSTATUS, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileAttributeTagInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    pub(crate) fn is_reparse_handle(file: &impl AsRawHandle) -> io::Result<bool> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: the live handle and the writable buffer match the requested info class.
        let result = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle().cast(),
                FileAttributeTagInfo,
                std::ptr::from_mut(&mut info).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }

    fn directory_path(dir: &Dir) -> io::Result<PathBuf> {
        let mut path = vec![0; 512];
        loop {
            // SAFETY: the directory handle is live and path is sized for the passed length.
            let written = unsafe {
                GetFinalPathNameByHandleW(
                    dir.as_raw_handle().cast(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    0,
                )
            } as usize;
            if written == 0 {
                return Err(io::Error::last_os_error());
            }
            if written < path.len() {
                path.truncate(written);
                break;
            }
            path.resize(written + 1, 0);
        }
        Ok(PathBuf::from(OsString::from_wide(&path)))
    }

    pub(crate) fn entry_names(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<OsString>>> {
        // cap-std strips the extended prefix and produces a relative path for UNC directories.
        Ok(std::fs::read_dir(directory_path(dir)?)?
            .map(|entry| entry.map(|entry| entry.file_name())))
    }

    pub(crate) fn is_reparse_point(metadata: &Metadata) -> bool {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    pub(crate) fn is_hidden(metadata: &Metadata) -> bool {
        metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
    }

    fn nt_error(status: NTSTATUS) -> io::Error {
        // SAFETY: converting an NTSTATUS does not dereference memory.
        io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
    }

    fn open_for_rename(parent: &Dir, name: &OsStr) -> io::Result<File> {
        // Capability directory handles deny delete sharing. Open the child with DELETE in one step.
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let length = u16::try_from(wide.len() * size_of::<u16>())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: wide.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle().cast(),
            ObjectName: &mut name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut handle = std::ptr::null_mut();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the parent, relative name and writable output buffers remain live for this call.
        let result = unsafe {
            NtOpenFile(
                &mut handle,
                DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                &attributes,
                &mut status,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            )
        };
        if result < 0 {
            return Err(nt_error(result));
        }
        // SAFETY: successful NtOpenFile returns a newly owned handle.
        Ok(File::from_std(unsafe {
            std::fs::File::from_raw_handle(handle.cast())
        }))
    }

    pub(crate) fn rename(
        from: &Dir,
        name: &OsStr,
        to: &Dir,
        target: &OsStr,
        replace: bool,
    ) -> io::Result<()> {
        let expected = FileIdentity::from(&from.symlink_metadata(name)?);
        let handle = open_for_rename(from, name)?;
        if is_reparse_handle(&handle)? {
            return Err(unsafe_path());
        }
        if FileIdentity::from(&handle.metadata()?) != expected {
            return Err(super::super::path::stale());
        }
        let name: Vec<u16> = target.encode_wide().collect();
        let name_bytes = name.len() * size_of::<u16>();
        let len = size_of::<FILE_RENAME_INFORMATION>()
            .max(offset_of!(FILE_RENAME_INFORMATION, FileName) + name_bytes);
        let mut storage = vec![0usize; len.div_ceil(size_of::<usize>())];
        let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the source handle is synchronous; both handles and the aligned buffer remain live.
        let result = unsafe {
            (*info).Anonymous.ReplaceIfExists = u8::from(replace);
            (*info).RootDirectory = to.as_raw_handle().cast();
            (*info).FileNameLength = name_bytes as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*info).FileName).cast(),
                name.len(),
            );
            // The Win32 wrapper requires a null RootDirectory; NT supports a directory handle.
            NtSetInformationFile(
                handle.as_raw_handle().cast(),
                &mut status,
                info.cast(),
                len as u32,
                FileRenameInformation,
            )
        };
        if result < 0 {
            return Err(nt_error(result));
        }
        Ok(())
    }
}
