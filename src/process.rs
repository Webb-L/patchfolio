use std::io;
use std::process::{Child, Command, ExitStatus};

pub(crate) struct Running {
    pub child: Child,
    group: Option<platform::Group>,
    reaped: bool,
}

impl Running {
    pub fn spawn(mut command: Command, cancellable: bool) -> io::Result<Self> {
        let group = cancellable
            .then(|| platform::Group::prepare(&mut command))
            .transpose()?;
        let mut process = Self {
            child: command.spawn()?,
            group: None,
            reaped: false,
        };
        if let Some(group) = group {
            group.attach(&process.child)?;
            process.group = Some(group);
        }
        Ok(process)
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    pub fn terminate(&mut self) -> io::Result<()> {
        let group_result = self.group.as_ref().map(|g| g.kill(&mut self.child));
        // A suspended child whose job assignment failed still needs individual cleanup.
        if !matches!(group_result, Some(Ok(()))) {
            self.child.kill()?;
        }
        self.wait()?;
        group_result.unwrap_or(Ok(()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.terminate();
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::process::CommandExt;

    pub struct Group;

    impl Group {
        pub fn prepare(command: &mut Command) -> io::Result<Self> {
            command.process_group(0);
            Ok(Self)
        }

        pub fn attach(&self, _: &Child) -> io::Result<()> {
            Ok(())
        }

        pub fn kill(&self, child: &mut Child) -> io::Result<()> {
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            // SAFETY: the unreaped child's PID identifies the group created by process_group(0).
            // SIGKILL is 9 on the supported Linux and macOS targets.
            if unsafe { kill(-(child.id() as i32), 9) } == -1 {
                let error = io::Error::last_os_error();
                #[cfg(target_os = "macos")]
                if error.kind() == io::ErrorKind::PermissionDenied && child.try_wait()?.is_some() {
                    // Darwin returns EPERM when the process group contains only a zombie.
                    // SAFETY: signal zero only checks whether the group still exists after reaping.
                    if unsafe { kill(-(child.id() as i32), 0) } == -1
                        && io::Error::last_os_error().raw_os_error() == Some(3)
                    {
                        return Ok(());
                    }
                }
                if error.raw_os_error() != Some(3) {
                    // ESRCH: group already exited.
                    return Err(error);
                }
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::ptr::{null, null_mut};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut std::ffi::c_void, name: *const u16) -> RawHandle;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
        fn ResumeThread(thread: RawHandle) -> u32;
    }

    pub struct Group(OwnedHandle);

    impl Group {
        pub fn prepare(command: &mut Command) -> io::Result<Self> {
            const CREATE_SUSPENDED: u32 = 4;
            command.creation_flags(CREATE_SUSPENDED);
            // SAFETY: null attributes and name request a new unnamed, non-inheritable job.
            let job = unsafe { CreateJobObjectW(null_mut(), null()) };
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the returned job handle has a single owner and closes with CloseHandle.
            Ok(Self(unsafe { OwnedHandle::from_raw_handle(job) }))
        }

        pub fn attach(&self, child: &Child) -> io::Result<()> {
            // SAFETY: both handles are live. The suspended child cannot start helpers before assignment.
            if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: this is the main thread of the same child started with CREATE_SUSPENDED.
            if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn kill(&self, _: &mut Child) -> io::Result<()> {
            // SAFETY: this private job owns only this read and its descendants.
            if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}
